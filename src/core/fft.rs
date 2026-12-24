use super::bars::Bars;
use ringbuf::HeapCons;
use ringbuf::traits::Consumer;
use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use std::collections::VecDeque;
use std::f32::consts::PI;
use std::sync::Arc;

pub const FFT_SIZE: usize = 2048;
pub const NUM_BANDS: usize = 32;
pub const WAVE_POINTS: usize = 128;

#[derive(Debug, Clone)]
pub struct AnalysisFrame {
    pub bands: [f32; NUM_BANDS],
    pub bass: f32,
    pub energy: f32,
    pub wave: [(f32, f32); WAVE_POINTS], // (min, max) per column for Braille rendering
}

impl Default for AnalysisFrame {
    fn default() -> Self {
        Self {
            bands: [0.0; NUM_BANDS],
            bass: 0.0,
            energy: 0.0,
            wave: [(0.0, 0.0); WAVE_POINTS],
        }
    }
}

pub struct AudioAnalyzer {
    cons: HeapCons<(f32, f32)>,
    /// Sound that arrived but is not shown yet. The output takes it in blocks
    /// of up to 85 ms; showing it as it comes would move the bars in jerks.
    waiting: VecDeque<(f32, f32)>,
    /// The largest block lately.
    block: usize,
    /// Seconds since sound last arrived.
    starved: f32,
    pub bars: Bars,
    sample_rate: f32,
    ring_l: [f32; FFT_SIZE],
    ring_r: [f32; FFT_SIZE],
    write_pos: usize,
    hann: [f32; FFT_SIZE],
    norm: f32,
    fft: Arc<dyn rustfft::Fft<f32>>,
    buf_l: Vec<Complex<f32>>,
    buf_r: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    band_ranges: [(usize, usize); NUM_BANDS],
    frame: AnalysisFrame,
    bass_avg: f32,
}

impl AudioAnalyzer {
    pub fn new(cons: HeapCons<(f32, f32)>, sample_rate: u32) -> Self {
        let sr = (sample_rate.max(8000)) as f32;
        let mut hann = [0.0f32; FFT_SIZE];
        for (i, w) in hann.iter_mut().enumerate() {
            *w = 0.5 * (1.0 - (2.0 * PI * i as f32 / (FFT_SIZE - 1) as f32).cos());
        }

        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_SIZE);
        let scratch_len = fft.get_inplace_scratch_len();

        let band_ranges = compute_log_bands(sr, FFT_SIZE);

        Self {
            cons,
            waiting: VecDeque::new(),
            block: 0,
            starved: 0.0,
            bars: Bars::new(sr),
            sample_rate: sr,
            ring_l: [0.0; FFT_SIZE],
            ring_r: [0.0; FFT_SIZE],
            write_pos: 0,
            norm: 2.0 / hann.iter().sum::<f32>(),
            hann,
            fft,
            buf_l: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            buf_r: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            scratch: vec![Complex::new(0.0, 0.0); scratch_len],
            band_ranges,
            frame: AnalysisFrame::default(),
            bass_avg: 0.05,
        }
    }

    pub fn update(&mut self, dt_secs: f32, active: bool) -> &AnalysisFrame {
        let before = self.waiting.len();
        self.waiting.extend(self.cons.pop_iter());
        let received = self.waiting.len() - before;
        self.block = received.max(self.block - self.block / 64);
        self.starved = if received == 0 {
            self.starved + dt_secs
        } else {
            0.0
        };
        if !active {
            self.waiting.clear();
        }
        // As much as was heard meanwhile; after a hiccup, catch up.
        let mut due = (dt_secs * self.sample_rate).round() as usize;
        due = due.max(self.waiting.len().saturating_sub(due + 2 * self.block));
        for (left, right) in self.waiting.drain(..due.min(self.waiting.len())) {
            self.ring_l[self.write_pos] = left;
            self.ring_r[self.write_pos] = right;
            self.write_pos = (self.write_pos + 1) % FFT_SIZE;
            self.bars.push((left, right));
        }

        let silent = !active || self.starved > 0.2;
        if silent {
            self.bars.silence();
        }
        self.bars.update(dt_secs);
        if silent {
            self.ring_l.fill(0.0);
            self.ring_r.fill(0.0);
            let decay = (-dt_secs * 10.0).exp();
            for i in 0..NUM_BANDS {
                self.frame.bands[i] *= decay;
            }
            self.frame.bass *= decay;
            self.frame.energy *= decay;
            for w in &mut self.frame.wave {
                w.0 *= decay;
                w.1 *= decay;
            }
            return &self.frame;
        }

        // Fill windowed FFT buffers (L and R separately so out-of-phase stereo doesn't cancel)
        for i in 0..FFT_SIZE {
            let idx = (self.write_pos + i) % FFT_SIZE;
            let w = self.hann[i];
            self.buf_l[i] = Complex::new(self.ring_l[idx] * w, 0.0);
            self.buf_r[i] = Complex::new(self.ring_r[idx] * w, 0.0);
        }

        self.fft
            .process_with_scratch(&mut self.buf_l, &mut self.scratch);
        self.fft
            .process_with_scratch(&mut self.buf_r, &mut self.scratch);

        let norm = self.norm;
        let attack = 1.0 - (-dt_secs / 0.025).exp();
        let release = 1.0 - (-dt_secs / 0.16).exp();

        let mut total_energy = 0.0f32;
        for b in 0..NUM_BANDS {
            let (lo, hi) = self.band_ranges[b];
            let mut sum_pow = 0.0f32;
            let count = (hi - lo).max(1) as f32;
            for k in lo..hi {
                let pl = self.buf_l[k].norm_sqr();
                let pr = self.buf_r[k].norm_sqr();
                sum_pow += (pl + pr) * 0.5;
            }
            let mag = (sum_pow / count).sqrt() * norm;
            // Perceptual dB scaling (-60 dB .. -4 dB) with a mild high-frequency tilt.
            let tilt = 1.0 + (b as f32 / NUM_BANDS as f32) * 1.4;
            let db = 20.0 * (mag * tilt + 1e-6).log10();
            let level = ((db + 60.0) / 56.0).clamp(0.0, 1.0);

            let prev = self.frame.bands[b];
            let alpha = if level > prev { attack } else { release };
            let next = prev + (level - prev) * alpha;
            self.frame.bands[b] = next;
            total_energy += next;
        }
        self.frame.energy = total_energy / NUM_BANDS as f32;

        // Bass detector (45..150 Hz) with adaptive floor for reactive glow
        let bin_hz = self.sample_rate / FFT_SIZE as f32;
        let bass_lo = ((45.0 / bin_hz).floor() as usize).max(1);
        let bass_hi = ((150.0 / bin_hz).ceil() as usize).clamp(bass_lo + 1, FFT_SIZE / 2);
        let mut bass_pow = 0.0f32;
        for k in bass_lo..bass_hi {
            bass_pow += (self.buf_l[k].norm_sqr() + self.buf_r[k].norm_sqr()) * 0.5;
        }
        let bass_mag = (bass_pow / (bass_hi - bass_lo) as f32).sqrt() * norm;
        let bass_db = 20.0 * (bass_mag + 1e-6).log10();
        let raw_bass = ((bass_db + 48.0) / 40.0).clamp(0.0, 1.0);

        self.bass_avg += (raw_bass - self.bass_avg) * (1.0 - (-dt_secs * 1.5).exp());
        let boosted = ((raw_bass - self.bass_avg * 0.35) * 1.35).clamp(0.0, 1.0);
        let bass_alpha = if boosted > self.frame.bass {
            1.0 - (-dt_secs / 0.025).exp()
        } else {
            1.0 - (-dt_secs / 0.21).exp()
        };
        self.frame.bass += (boosted - self.frame.bass) * bass_alpha;

        // Oscilloscope min/max columns over latest 1024 samples
        let wave_span = 1024usize;
        let step = wave_span / WAVE_POINTS;
        let start = (self.write_pos + FFT_SIZE - wave_span) % FFT_SIZE;
        for c in 0..WAVE_POINTS {
            let mut mn = 1.0f32;
            let mut mx = -1.0f32;
            for s in 0..step {
                let idx = (start + c * step + s) % FFT_SIZE;
                let v = (self.ring_l[idx] + self.ring_r[idx]) * 0.5;
                if v < mn {
                    mn = v;
                }
                if v > mx {
                    mx = v;
                }
            }
            self.frame.wave[c] = (mn.clamp(-1.0, 1.0), mx.clamp(-1.0, 1.0));
        }

        &self.frame
    }

    #[cfg(test)]
    pub(crate) fn frame_mut(&mut self) -> &mut AnalysisFrame {
        &mut self.frame
    }

    pub fn frame(&self) -> &AnalysisFrame {
        &self.frame
    }
}

fn compute_log_bands(sample_rate: f32, fft_size: usize) -> [(usize, usize); NUM_BANDS] {
    let min_hz = 28.0f32;
    let max_hz = (sample_rate * 0.45).min(16_000.0);
    let bin_hz = sample_rate / fft_size as f32;
    let max_bin = fft_size / 2;

    let mut ranges = [(1usize, 2usize); NUM_BANDS];
    let log_min = min_hz.ln();
    let log_max = max_hz.ln();

    let mut prev_hi = 1usize;
    for b in 0..NUM_BANDS {
        let t0 = b as f32 / NUM_BANDS as f32;
        let t1 = (b + 1) as f32 / NUM_BANDS as f32;
        let f0 = (log_min + (log_max - log_min) * t0).exp();
        let f1 = (log_min + (log_max - log_min) * t1).exp();
        let lo = ((f0 / bin_hz).floor() as usize)
            .max(prev_hi)
            .min(max_bin - 1);
        let hi = ((f1 / bin_hz).ceil() as usize).max(lo + 1).min(max_bin);
        ranges[b] = (lo, hi);
        prev_hi = lo.max(1);
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;
    use ringbuf::HeapRb;
    use ringbuf::traits::{Producer, Split};

    #[test]
    fn sound_in_large_blocks_moves_the_bands_evenly() {
        let (mut sound, cons) = HeapRb::<(f32, f32)>::new(16384).split();
        let mut analyzer = AudioAnalyzer::new(cons, 48_000);
        let (mut sent, mut heard) = (0, 0);
        let mut levels = Vec::new();
        for _ in 0..90 {
            heard += 1600;
            while sent < heard {
                for i in sent..sent + 4096 {
                    let s = (2.0 * PI * 1000.0 * i as f32 / 48_000.0).sin() * 0.5;
                    sound.try_push((s, s)).unwrap();
                }
                sent += 4096;
            }
            analyzer.bars.want(20);
            let frame = analyzer.update(1.0 / 30.0, true);
            levels.push(frame.bands.iter().copied().fold(0.0, f32::max));
        }
        let steady = &levels[30..];
        let low = steady.iter().copied().fold(1.0, f32::min);
        let high = steady.iter().copied().fold(0.0, f32::max);
        assert!(low > 0.5 && high - low < 0.02, "{low} to {high}");
        assert!(analyzer.waiting.len() <= 2 * 4096, "it does not lag behind");
    }

    #[test]
    fn fft_detects_60hz_bass_and_1khz_band() {
        let rb = HeapRb::<(f32, f32)>::new(8192);
        let (mut prod, cons) = rb.split();
        let sr = 48_000u32;
        let mut analyzer = AudioAnalyzer::new(cons, sr);

        // Feed 60 Hz sine wave -> bass must rise strongly
        for i in 0..FFT_SIZE {
            let s = (2.0 * PI * 60.0 * i as f32 / sr as f32).sin() * 0.8;
            let _ = prod.try_push((s, s));
        }
        let f60 = analyzer.update(0.05, true).clone();
        assert!(
            f60.bass > 0.35,
            "Expected strong 60 Hz bass, got {}",
            f60.bass
        );

        // Feed 1 kHz sine wave -> mid band should peak higher than top band
        for i in 0..FFT_SIZE {
            let s = (2.0 * PI * 1000.0 * i as f32 / sr as f32).sin() * 0.8;
            let _ = prod.try_push((s, s));
        }
        let f1k = analyzer.update(0.05, true).clone();
        let peak_band = f1k
            .bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(idx, _)| idx)
            .unwrap();
        assert!(
            (14..=22).contains(&peak_band),
            "Expected 1 kHz peak in mid bands (14..=22), got band {peak_band}"
        );
    }
}
