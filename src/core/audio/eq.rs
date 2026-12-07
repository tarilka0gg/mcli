use serde::{Deserialize, Serialize};

pub const BANDS: [u32; 5] = [60, 230, 910, 3_600, 14_000];
pub const BAND_LABELS: [&str; 5] = ["60 Hz", "230 Hz", "910 Hz", "3.6 kHz", "14 kHz"];
const MAX_GAIN: f32 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EqPreset {
    #[default]
    Flat,
    BassBoost,
    Vocal,
    Rock,
    Electronic,
    Acoustic,
    Custom,
}

impl EqPreset {
    const ALL: [Self; 7] = [
        Self::Flat,
        Self::BassBoost,
        Self::Vocal,
        Self::Rock,
        Self::Electronic,
        Self::Acoustic,
        Self::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Flat => "Flat",
            Self::BassBoost => "Bass Boost",
            Self::Vocal => "Vocal",
            Self::Rock => "Rock",
            Self::Electronic => "Electronic",
            Self::Acoustic => "Acoustic",
            Self::Custom => "Custom",
        }
    }

    pub fn cycle(self, step: i32) -> Self {
        let current = Self::ALL.iter().position(|&preset| preset == self).unwrap();
        Self::ALL[(current as i32 + step).rem_euclid(Self::ALL.len() as i32) as usize]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EqSettings {
    pub enabled: bool,
    pub preset: EqPreset,
    pub custom_gains: [f32; BANDS.len()],
}

impl EqSettings {
    pub fn gains(self) -> [f32; BANDS.len()] {
        match self.preset {
            EqPreset::Flat => [0.0; BANDS.len()],
            EqPreset::BassBoost => [8.0, 3.0, 0.0, 0.0, 0.0],
            EqPreset::Vocal => [-4.0, -2.0, 3.0, 4.0, 0.0],
            EqPreset::Rock => [5.0, 2.0, -2.0, 3.0, 4.0],
            EqPreset::Electronic => [6.0, 2.0, -2.0, 1.0, 5.0],
            EqPreset::Acoustic => [3.0, 1.0, 1.0, 2.0, 3.0],
            EqPreset::Custom => self.custom_gains.map(|gain| {
                if gain.is_finite() {
                    gain.clamp(-MAX_GAIN, MAX_GAIN)
                } else {
                    0.0
                }
            }),
        }
    }

    pub fn adjust(&mut self, band: usize, delta: f32) {
        self.custom_gains = self.gains();
        self.custom_gains[band] = (self.custom_gains[band] + delta).clamp(-MAX_GAIN, MAX_GAIN);
        self.preset = EqPreset::Custom;
    }

    pub(super) fn packed_gains(self) -> u64 {
        // Pack tenths of a dB so the audio thread can read all five bands atomically.
        if !self.enabled {
            return 0;
        }
        self.gains()
            .into_iter()
            .enumerate()
            .fold(0, |packed, (band, db)| {
                packed | (u64::from((db * 10.0).round() as i8 as u8) << (band * 8))
            })
    }
}

#[derive(Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    delay: [[f64; 2]; 2],
}

impl Biquad {
    fn peaking(sample_rate: u32, hz: u32, db: f64) -> Self {
        let omega = std::f64::consts::TAU * f64::from(hz) / f64::from(sample_rate);
        let alpha = omega.sin() / 2.0; // Q = 1
        let amplitude = 10.0_f64.powf(db / 40.0);
        let a0 = 1.0 + alpha / amplitude;
        let b1 = -2.0 * omega.cos() / a0;
        Self {
            b: [
                (1.0 + alpha * amplitude) / a0,
                b1,
                (1.0 - alpha * amplitude) / a0,
            ],
            a: [b1, (1.0 - alpha / amplitude) / a0],
            ..Self::default()
        }
    }

    fn apply(&mut self, frame: &mut [f64; 2]) {
        for (sample, [z1, z2]) in frame.iter_mut().zip(&mut self.delay) {
            let output = self.b[0] * *sample + *z1;
            *z1 = self.b[1] * *sample - self.a[0] * output + *z2;
            *z2 = self.b[2] * *sample - self.a[1] * output;
            *sample = output;
        }
    }
}

#[derive(Default)]
struct FilterBank([Option<Biquad>; BANDS.len()]);

impl FilterBank {
    fn new(sample_rate: u32, gains: u64) -> Self {
        Self(std::array::from_fn(|band| {
            let db = (gains >> (band * 8)) as i8;
            let hz = BANDS[band];
            (db != 0 && hz * 2 < sample_rate)
                .then(|| Biquad::peaking(sample_rate, hz, f64::from(db) / 10.0))
        }))
    }

    fn reset(&mut self) {
        for band in self.0.iter_mut().flatten() {
            band.delay = [[0.0; 2]; 2];
        }
    }

    fn apply(&mut self, samples: [f32; 2], gain: f32) -> [f32; 2] {
        if self.0.iter().all(Option::is_none) {
            return samples.map(|sample| (sample * gain).clamp(-1.0, 1.0));
        }
        let mut frame = samples.map(f64::from);
        for band in self.0.iter_mut().flatten() {
            band.apply(&mut frame);
        }

        // A shared soft knee preserves the stereo image when boosts exceed full scale.
        let peak = frame[0].abs().max(frame[1].abs()) * f64::from(gain);
        let mut gain = f64::from(gain);
        if peak > 0.9 {
            gain *= (0.9 + 0.1 * ((peak - 0.9) * 10.0).tanh()) / peak;
        }
        frame.map(|sample| (sample * gain) as f32)
    }
}

pub(super) struct OutputDsp {
    sample_rate: u32,
    gains: u64,
    stream: Option<(u64, u64)>,
    bank: FilterBank,
    previous_bank: FilterBank,
    fade_frames: u32,
    fade_remaining: u32,
    ramp_step: f32,
    gain: f32,
}

impl OutputDsp {
    pub(super) fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            gains: 0,
            stream: None,
            bank: FilterBank::default(),
            previous_bank: FilterBank::default(),
            fade_frames: (sample_rate / 166).max(1),
            fade_remaining: 0,
            ramp_step: 1.0 / (sample_rate as f32 * 0.008).max(1.0),
            gain: 0.0,
        }
    }

    pub(super) fn ramp_to(&mut self, target: f32) -> bool {
        self.gain += (target - self.gain).clamp(-self.ramp_step, self.ramp_step);
        self.gain <= 0.0001
    }

    pub(super) fn fade_in(&mut self) {
        self.gain = 0.0;
    }

    pub(super) fn process(
        &mut self,
        samples: (f32, f32),
        gains: u64,
        generation: u64,
        track_id: u64,
    ) -> (f32, f32) {
        let stream = Some((generation, track_id));
        if self.stream != stream {
            self.bank.reset();
            self.fade_remaining = 0;
        }
        if self.gains != gains {
            let next = FilterBank::new(self.sample_rate, gains);
            self.previous_bank = std::mem::replace(&mut self.bank, next);
            if self.stream == stream {
                self.fade_remaining = self.fade_frames;
            }
            self.gains = gains;
        }
        self.stream = stream;

        let input = [samples.0, samples.1];
        let [mut left, mut right] = self.bank.apply(input, self.gain);
        if self.fade_remaining > 0 {
            let old = self.previous_bank.apply(input, self.gain);
            let mix = self.fade_remaining as f32 / self.fade_frames as f32;
            left += mix * (old[0] - left);
            right += mix * (old[1] - right);
            self.fade_remaining -= 1;
        }
        (left, right)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dsp() -> OutputDsp {
        let mut dsp = OutputDsp::new(48_000);
        dsp.gain = 1.0;
        dsp
    }

    fn preset(preset: EqPreset) -> u64 {
        EqSettings {
            enabled: true,
            preset,
            ..EqSettings::default()
        }
        .packed_gains()
    }

    #[test]
    fn flat_output_is_unity() {
        assert_eq!(
            dsp().process((0.99, -0.5), preset(EqPreset::Flat), 1, 1),
            (0.99, -0.5)
        );
    }

    #[test]
    fn bass_boost_favors_60_hz_and_live_changes_leave_other_channel_quiet() {
        fn rms(hz: f32) -> f32 {
            let mut eq = dsp();
            let energy: f32 = (0..48_000)
                .map(|index| {
                    let sample = 0.1 * (std::f32::consts::TAU * hz * index as f32 / 48_000.0).sin();
                    let gains = if index < 12_000 {
                        0
                    } else {
                        preset(EqPreset::BassBoost)
                    };
                    let (left, right) = eq.process((sample, 0.0), gains, 1, 1);
                    assert_eq!(right, 0.0);
                    left * left
                })
                .skip(24_000)
                .sum();
            (energy / 24_000.0).sqrt()
        }
        assert!(rms(60.0) > 2.0 * rms(1_000.0));
    }

    #[test]
    fn seek_and_gapless_track_change_reset_filter_history() {
        let mut eq = dsp();
        let gains = preset(EqPreset::BassBoost);
        eq.process((1.0, 1.0), gains, 1, 1);
        assert_ne!(eq.process((0.0, 0.0), gains, 1, 1), (0.0, 0.0));
        assert_eq!(eq.process((0.0, 0.0), gains, 2, 1), (0.0, 0.0));
        eq.process((1.0, 1.0), gains, 2, 1);
        assert_eq!(eq.process((0.0, 0.0), gains, 2, 2), (0.0, 0.0));
    }

    #[test]
    fn low_sample_rates_stay_stable_and_limiter_keeps_stereo_balance() {
        let mut eq = OutputDsp::new(8_000);
        eq.gain = 1.0;
        for index in 0..8_000 {
            let sample = (std::f32::consts::TAU * 60.0 * index as f32 / 8_000.0).sin();
            let (left, right) = eq.process((sample, sample * 0.5), preset(EqPreset::Rock), 1, 1);
            assert!(left.abs() <= 1.0);
            assert_eq!(right, left * 0.5);
        }
    }
}
