//! Spectrum bars that move like cava's: bars that jump up and fall under
//! gravity, a memory that smooths them, and a sensitivity that follows the
//! loudness so that the highest bars just reach the top. The filters are the
//! ones of cavacore with its default settings.

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

/// Low notes need a long window to be told apart, high ones a short window to
/// keep up with the music.
const LONG: usize = 8192;
const SHORT: usize = 2048;
const CROSSOVER_HZ: f32 = 250.0;
const LOW_HZ: f32 = 50.0;
const HIGH_HZ: f32 = 10_000.0;
const NOISE_REDUCTION: f32 = 0.77;
/// Measured against cava itself on several songs (`bars_like_cava`).
const TILT: f32 = 0.31;
const SILENCE: f32 = 1e-5;

struct Window {
    fft: Arc<dyn Fft<f32>>,
    hann: Vec<f32>,
    norm: f32,
    buf: Vec<Complex<f32>>,
}

impl Window {
    fn new(planner: &mut FftPlanner<f32>, size: usize) -> Self {
        let step = std::f32::consts::TAU / size as f32;
        let hann: Vec<f32> = (0..size)
            .map(|i| 0.5 * (1.0 - (i as f32 * step).cos()))
            .collect();
        Self {
            fft: planner.plan_fft_forward(size),
            norm: 2.0 / hann.iter().sum::<f32>(),
            hann,
            buf: vec![Complex::default(); size],
        }
    }

    /// Both channels in one transform: left is the real part, right the imaginary.
    fn run(&mut self, ring: &[(f32, f32)], end: usize, scratch: &mut Vec<Complex<f32>>) {
        let start = end + ring.len() - self.buf.len();
        for (i, (value, weight)) in self.buf.iter_mut().zip(&self.hann).enumerate() {
            let (left, right) = ring[(start + i) % ring.len()];
            *value = Complex::new(left * weight, right * weight);
        }
        scratch.resize(self.fft.get_inplace_scratch_len(), Complex::default());
        self.fft.process_with_scratch(&mut self.buf, scratch);
    }

    /// Loudness of the bins `lo..hi` in the left and right channel.
    fn band(&self, (lo, hi): (usize, usize)) -> (f32, f32) {
        let size = self.buf.len();
        let (mut left, mut right) = (0.0, 0.0);
        for bin in lo..hi {
            let (a, b) = (self.buf[bin], self.buf[size - bin].conj());
            left += (a + b).norm_sqr();
            right += (a - b).norm_sqr();
        }
        (
            left.sqrt() * 0.5 * self.norm,
            right.sqrt() * 0.5 * self.norm,
        )
    }
}

#[derive(Clone, Copy)]
struct Band {
    long: bool,
    bins: (usize, usize),
    /// Music gets quieter towards the high notes; this evens it out.
    weight: f32,
}

#[derive(Clone, Copy, Default)]
struct Bar {
    shown: f32,
    last: f32,
    peak: f32,
    fall: f32,
    memory: f32,
}

pub struct Bars {
    rate: f32,
    ring: Vec<(f32, f32)>,
    at: usize,
    long: Window,
    short: Window,
    scratch: Vec<Complex<f32>>,
    /// For one channel, from low to high.
    bands: Vec<Band>,
    /// As shown: left channel from high to low, then right from low to high.
    bars: Vec<Bar>,
    sensitivity: f32,
    /// Until something first reaches the top, the sensitivity rises quickly.
    settling: bool,
    wanted: usize,
}

impl Bars {
    pub fn new(rate: f32) -> Self {
        let mut planner = FftPlanner::new();
        Self {
            rate,
            ring: vec![(0.0, 0.0); LONG],
            at: 0,
            long: Window::new(&mut planner, LONG),
            short: Window::new(&mut planner, SHORT),
            scratch: Vec::new(),
            bands: Vec::new(),
            bars: Vec::new(),
            sensitivity: 1.0,
            settling: true,
            wanted: 0,
        }
    }

    pub fn push(&mut self, sample: (f32, f32)) {
        self.ring[self.at] = sample;
        self.at = (self.at + 1) % LONG;
    }

    pub fn silence(&mut self) {
        self.ring.fill((0.0, 0.0));
    }

    /// Asks for `count` bars in the next update; without this none are worked out.
    pub fn want(&mut self, count: usize) {
        self.wanted = count;
    }

    /// The height of a bar, 0 to 1.
    pub fn level(&self, bar: usize) -> f32 {
        self.bars.get(bar).map_or(0.0, |bar| bar.shown)
    }

    #[cfg(test)]
    pub fn show(&mut self, levels: &[f32]) {
        self.bars = levels
            .iter()
            .map(|&shown| Bar { shown, ..Bar::default() })
            .collect();
    }

    fn arrange(&mut self, count: usize) {
        let side = count.div_ceil(2);
        let high = HIGH_HZ.min(self.rate * 0.45);
        let edge = |i: usize| LOW_HZ * (high / LOW_HZ).powf(i as f32 / side as f32);
        self.bands.clear();
        let mut previous = (true, 0);
        for i in 0..side {
            let (from, to) = (edge(i), edge(i + 1));
            let long = to <= CROSSOVER_HZ;
            let size = if long { LONG } else { SHORT };
            let bin = |hz: f32| (hz * size as f32 / self.rate).round() as usize;
            // Two bars never show the same bin.
            let lowest = if previous.0 == long { previous.1 } else { 1 };
            let lo = bin(from).max(lowest).clamp(1, size / 2 - 1);
            let hi = bin(to).clamp(lo + 1, size / 2);
            previous = (long, hi);
            self.bands.push(Band {
                long,
                bins: (lo, hi),
                weight: (from * to).sqrt().powf(TILT),
            });
        }
        self.bars = vec![Bar::default(); count];
    }

    pub fn update(&mut self, dt: f32) {
        let count = std::mem::take(&mut self.wanted);
        if count == 0 || dt <= 0.0 {
            return;
        }
        if self.bars.len() != count {
            self.arrange(count);
        }
        self.long.run(&self.ring, self.at, &mut self.scratch);
        self.short.run(&self.ring, self.at, &mut self.scratch);

        // cavacore counts in frames of 1/60 s.
        let frames = (dt * 60.0).clamp(0.25, 6.0);
        let gravity = (frames.powf(2.5) * 1.54 / NOISE_REDUCTION).max(1.0);
        let keep = NOISE_REDUCTION / frames.powf(0.1);
        let left = count / 2;
        let (mut loud, mut over) = (false, false);
        for (i, band) in self.bands.iter().enumerate() {
            let window = if band.long { &self.long } else { &self.short };
            let (l, r) = window.band(band.bins);
            loud |= l.max(r) > SILENCE;
            let places = [(left.checked_sub(i + 1), l), (Some(left + i), r)];
            for (place, level) in places {
                let Some(bar) = place.and_then(|place| self.bars.get_mut(place)) else {
                    continue;
                };
                let mut level = level * band.weight * self.sensitivity;
                if level < bar.last {
                    level = (bar.peak * (1.0 - bar.fall * bar.fall * gravity)).max(0.0);
                    bar.fall += 0.028;
                } else {
                    bar.peak = level;
                    bar.fall = 0.0;
                }
                bar.last = level;
                bar.memory = bar.memory * keep + level;
                if bar.memory > 1.0 {
                    over = true;
                    bar.memory = 1.0;
                }
                bar.shown = bar.memory;
            }
        }
        if over {
            self.sensitivity *= 0.98_f32.powf(frames);
            self.settling = false;
        } else if loud {
            self.sensitivity *= 1.002_f32.powf(frames);
            if self.settling {
                self.sensitivity *= 1.1_f32.powf(frames);
            }
        }
        self.sensitivity = self.sensitivity.clamp(1e-3, 1e4);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 48_000.0;

    fn play(bars: &mut Bars, seconds: f32, mut at: impl FnMut(f32) -> (f32, f32)) {
        let per_frame = 1600;
        for frame in 0..(seconds * 30.0) as usize {
            for i in 0..per_frame {
                bars.push(at((frame * per_frame + i) as f32 / RATE));
            }
            bars.want(40);
            bars.update(1.0 / 30.0);
        }
    }

    fn highest(bars: &Bars, range: std::ops::Range<usize>) -> usize {
        range
            .max_by(|a, b| bars.level(*a).total_cmp(&bars.level(*b)))
            .unwrap()
    }

    fn tone(hz: f32, t: f32) -> f32 {
        (std::f32::consts::TAU * hz * t).sin()
    }

    #[test]
    fn channels_are_mirrored_with_the_bass_in_the_middle() {
        let mut bars = Bars::new(RATE);
        play(&mut bars, 2.0, |t| (tone(60.0, t) * 0.3, tone(5000.0, t) * 0.03));
        assert!((18..20).contains(&highest(&bars, 0..20)), "left bass is inside");
        assert!((34..40).contains(&highest(&bars, 20..40)), "right treble is outside");
        assert!(bars.level(5) < 0.05 && bars.level(21) < 0.05, "channels stay apart");
    }

    #[test]
    fn quiet_and_loud_music_both_reach_the_top_and_then_fall() {
        for volume in [0.01, 0.9] {
            let mut bars = Bars::new(RATE);
            play(&mut bars, 4.0, |t| {
                let beat = if (t * 2.0).fract() < 0.3 { 1.0 } else { 0.1 };
                let sample = tone(80.0, t) * beat * volume;
                (sample, sample)
            });
            let mut top: f32 = 0.0;
            for _ in 0..15 {
                play(&mut bars, 0.04, |t| (tone(80.0, t) * volume, tone(80.0, t) * volume));
                top = top.max(bars.level(highest(&bars, 0..40)));
            }
            assert!(top > 0.7, "volume {volume}: {top}");
            assert!((0..40).all(|bar| (0.0..=1.0).contains(&bars.level(bar))));
            bars.silence();
            play(&mut bars, 1.5, |_| (0.0, 0.0));
            assert!((0..40).all(|bar| bars.level(bar) < 0.02), "volume {volume}");
        }
    }

    /// Beside the real cava, fed the same sound (s16le stereo, 48 kHz):
    /// prints each frame's bars like its raw output.
    /// `MCLI_PCM=song.pcm cargo test bars_like_cava -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bars_like_cava() {
        let sound = std::fs::read(std::env::var("MCLI_PCM").unwrap()).unwrap();
        let mut bars = Bars::new(RATE);
        for block in sound.chunks_exact(1600 * 4) {
            for frame in block.chunks_exact(4) {
                let value = |i| f32::from(i16::from_le_bytes([frame[i], frame[i + 1]])) / 32768.0;
                bars.push((value(0), value(2)));
            }
            bars.want(40);
            bars.update(1.0 / 30.0);
            let row: Vec<_> = (0..40).map(|bar| format!("{:.0}", bars.level(bar) * 1000.0)).collect();
            println!("BARS {}", row.join(";"));
        }
    }

    #[test]
    fn any_width_works_and_nothing_is_done_unasked() {
        let mut bars = Bars::new(44_100.0);
        for i in 0..LONG {
            let sample = tone(440.0, i as f32 / 44_100.0);
            bars.push((sample, sample));
        }
        for count in [1, 2, 3, 17, 80, 255] {
            bars.want(count);
            bars.update(0.033);
            assert_eq!(bars.bars.len(), count);
        }
        let before = bars.level(100);
        bars.silence();
        bars.update(0.033);
        assert_eq!(bars.level(100), before);
    }
}
