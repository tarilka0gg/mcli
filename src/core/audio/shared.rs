use crate::core::AtomicU64;
use crate::core::audio::PcmBlock;
use crate::core::audio::eq::OutputDsp;
use crate::core::queue::QueueTransition;
#[cfg(not(target_os = "android"))]
use crate::core::types::OutputFormatInfo;
#[cfg(not(target_os = "android"))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(not(target_os = "android"))]
use cpal::{Device, ErrorKind, SampleFormat, Stream, StreamConfig};
#[cfg(not(target_os = "android"))]
use crossbeam_channel::{Receiver, bounded};
use ringbuf::traits::{Consumer, Producer};
use ringbuf::{HeapCons, HeapProd};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[cfg(target_os = "android")]
mod termux;
#[cfg(target_os = "android")]
pub use termux::{SharedOutput, list_output_devices};

const CONSUMED: u64 = 1 << 63;

pub(super) enum TransitionStatus {
    Waiting,
    Consumed,
    Cancelled,
}

pub struct OutputSharedState {
    queue_revision: AtomicU64,
    transition_gate: AtomicU64,
    pub active_generation: AtomicU64,
    pub ended_generation: AtomicU64,
    pub current_track_id: AtomicU64,
    pub position_ms: AtomicU64,
    pub paused: AtomicBool,
    pub(super) eq_gains: AtomicU64,
    volume_bits: AtomicU32,
}

impl OutputSharedState {
    pub fn new(initial_volume: f32) -> Self {
        Self {
            queue_revision: AtomicU64::new(0),
            transition_gate: AtomicU64::new(0),
            active_generation: AtomicU64::new(0),
            ended_generation: AtomicU64::new(0),
            current_track_id: AtomicU64::new(0),
            position_ms: AtomicU64::new(0),
            paused: AtomicBool::new(true),
            eq_gains: AtomicU64::new(0),
            volume_bits: AtomicU32::new(initial_volume.clamp(0.0, 1.0).to_bits()),
        }
    }

    pub fn set_queue_revision(&self, revision: u64) {
        self.queue_revision.store(revision, Ordering::Release);
        let gate = self.transition_gate.load(Ordering::Acquire);
        if gate & CONSUMED == 0 {
            let _ =
                self.transition_gate
                    .compare_exchange(gate, 0, Ordering::AcqRel, Ordering::Acquire);
        }
    }

    pub fn current_queue_revision(&self) -> u64 {
        self.queue_revision.load(Ordering::Acquire)
    }

    pub fn arm_transition(&self, transition: QueueTransition) -> bool {
        if self.current_queue_revision() != transition.queue_revision {
            return false;
        }
        self.transition_gate
            .store(transition.token, Ordering::Release);
        if self.current_queue_revision() != transition.queue_revision {
            let _ = self.transition_gate.compare_exchange(
                transition.token,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            return false;
        }
        true
    }

    pub(super) fn transition_status(&self, token: u64) -> TransitionStatus {
        let gate = self.transition_gate.load(Ordering::Acquire);
        if gate == token | CONSUMED {
            TransitionStatus::Consumed
        } else if gate == token {
            TransitionStatus::Waiting
        } else {
            TransitionStatus::Cancelled
        }
    }

    pub fn transition_consumed(&self, token: u64) -> bool {
        self.transition_gate.load(Ordering::Acquire) == token | CONSUMED
    }

    /// `passed`: the last handover that was gone through. The blocks behind
    /// it belong to the song that plays now, whatever comes after it.
    pub(super) fn accept_block(&self, block: &PcmBlock, passed: &mut u64) -> bool {
        let Some(transition) = block.transition else {
            return true;
        };
        if *passed == transition.token {
            return true;
        }
        let accepted = self.current_queue_revision() == transition.queue_revision
            && self
                .transition_gate
                .compare_exchange(
                    transition.token,
                    transition.token | CONSUMED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok();
        if accepted {
            *passed = transition.token;
        }
        accepted
    }

    pub fn set_volume(&self, v: f32) {
        self.volume_bits
            .store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn volume_linear_ui(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    /// Logarithmic gain curve for natural loudness control (unity at 1.0).
    #[inline]
    pub fn target_gain(&self) -> f32 {
        let v = self.volume_linear_ui();
        if v <= 0.001 {
            0.0
        } else if v >= 0.999 {
            1.0
        } else {
            // -50 dB..0 dB curve
            let db = (v - 1.0) * 50.0;
            10.0f32.powf(db / 20.0)
        }
    }
}

#[cfg(not(target_os = "android"))]
pub fn list_output_devices() -> Vec<String> {
    let host = cpal::default_host();
    let Ok(devs) = host.output_devices() else {
        return Vec::new();
    };
    devs.filter_map(|d| d.description().ok().map(|desc| desc.name().to_string()))
        .collect()
}

#[cfg(not(target_os = "android"))]
pub struct SharedOutput {
    stream: Stream,
    running: std::cell::Cell<bool>,
    info: OutputFormatInfo,
    errors: Receiver<cpal::Error>,
}

#[cfg(not(target_os = "android"))]
impl SharedOutput {
    pub fn open_by_name(
        name: Option<&str>,
        cons: HeapCons<PcmBlock>,
        analysis_prod: HeapProd<(f32, f32)>,
        shared: Arc<OutputSharedState>,
    ) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = if let Some(target) = name {
            host.output_devices().ok().and_then(|mut iter| {
                iter.find(|d| {
                    d.description()
                        .map(|desc| desc.name() == target)
                        .unwrap_or(false)
                })
            })
        } else {
            host.default_output_device()
        }
        .ok_or_else(|| match name {
            Some(target) => format!("Audio device '{target}' not found"),
            None => "System audio output not found".to_string(),
        })?;

        Self::open_device(device, cons, analysis_prod, shared)
    }

    pub fn open_device(
        device: Device,
        cons: HeapCons<PcmBlock>,
        analysis_prod: HeapProd<(f32, f32)>,
        shared: Arc<OutputSharedState>,
    ) -> Result<Self, String> {
        let dev_name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "Default Output".to_string());
        let default_cfg = device
            .default_output_config()
            .map_err(|e| format!("Could not get audio config: {e}"))?;

        let sample_format = default_cfg.sample_format();
        let buffer_size = output_buffer_size(default_cfg.buffer_size());
        let mut config: StreamConfig = default_cfg.into();
        config.buffer_size = buffer_size;
        let channels = config.channels.min(2);
        let sample_rate = config.sample_rate;

        let info = OutputFormatInfo {
            device_name: dev_name,
            sample_rate,
            channels,
        };

        let engine_cb = CallbackState {
            cons,
            analysis_prod,
            shared,
            channels: config.channels as usize,
            in_channels: channels as usize,
            current_block: None,
            block_frame_idx: 0,
            dsp: OutputDsp::new(sample_rate),
            was_starved: false,
            passed: 0,
        };

        let (error_tx, errors) = bounded(1);
        // handed to whichever stream comes to life
        let engine_cb = Arc::new(Mutex::new(Some(engine_cb)));
        let build = |config: StreamConfig| {
            let error_tx = error_tx.clone();
            let err_fn = move |error: cpal::Error| {
                if requires_reopen(error.kind()) {
                    let _ = error_tx.try_send(error);
                }
            };
            Ok(match sample_format {
                SampleFormat::F32 => {
                    let mut cb = FirstCall::new(&engine_cb);
                    device.build_output_stream(config, move |data: &mut [f32], _| cb.get(|cb| cb.fill_f32(data)), err_fn, None)
                }
                SampleFormat::F64 => {
                    let mut cb = FirstCall::new(&engine_cb);
                    device.build_output_stream(config, move |data: &mut [f64], _| cb.get(|cb| cb.fill_f64(data)), err_fn, None)
                }
                SampleFormat::I32 => {
                    let mut cb = FirstCall::new(&engine_cb);
                    device.build_output_stream(config, move |data: &mut [i32], _| cb.get(|cb| cb.fill_i32(data)), err_fn, None)
                }
                SampleFormat::I16 => {
                    let mut cb = FirstCall::new(&engine_cb);
                    device.build_output_stream(config, move |data: &mut [i16], _| cb.get(|cb| cb.fill_i16(data)), err_fn, None)
                }
                SampleFormat::U16 => {
                    let mut cb = FirstCall::new(&engine_cb);
                    device.build_output_stream(config, move |data: &mut [u16], _| cb.get(|cb| cb.fill_u16(data)), err_fn, None)
                }
                other => return Err(format!("Unsupported output format: {other:?}")),
            })
        };
        let mut stream = build(config.clone())?;
        if stream.is_err() && !matches!(config.buffer_size, cpal::BufferSize::Default) {
            // a device may refuse a size it said it had: then its own
            config.buffer_size = cpal::BufferSize::Default;
            stream = build(config)?;
        }
        let stream = stream.map_err(|e| format!("Failed to open {sample_format:?} stream: {e}"))?;

        stream
            .play()
            .map_err(|e| format!("Could not start output stream: {e}"))?;

        Ok(Self {
            stream,
            running: std::cell::Cell::new(true),
            info,
            errors,
        })
    }

    pub fn info(&self) -> &OutputFormatInfo {
        &self.info
    }

    pub(super) fn take_failure(&self) -> Option<String> {
        self.errors.try_recv().ok().map(|error| error.to_string())
    }

    /// Starts or stops the device stream. A stopped stream costs no wakeups.
    pub(super) fn set_running(&self, running: bool) {
        let done = if running {
            self.stream.play()
        } else {
            self.stream.pause()
        };
        if done.is_ok() {
            self.running.set(running);
        }
    }

    pub(super) fn is_running(&self) -> bool {
        self.running.get()
    }
}

/// The state of the sound callback, taken over by the stream that is played.
#[cfg(not(target_os = "android"))]
struct FirstCall {
    from: Arc<Mutex<Option<CallbackState>>>,
    state: Option<CallbackState>,
}

#[cfg(not(target_os = "android"))]
impl FirstCall {
    fn new(from: &Arc<Mutex<Option<CallbackState>>>) -> Self {
        Self { from: from.clone(), state: None }
    }

    #[inline]
    fn get(&mut self, run: impl FnOnce(&mut CallbackState)) {
        if self.state.is_none() {
            // (once, and nobody else holds it)
            self.state = self.from.try_lock().ok().and_then(|mut from| from.take());
        }
        if let Some(state) = &mut self.state {
            run(state);
        }
    }
}

#[cfg(not(target_os = "android"))]
fn requires_reopen(kind: ErrorKind) -> bool {
    !matches!(
        kind,
        ErrorKind::DeviceChanged | ErrorKind::Xrun | ErrorKind::RealtimeDenied
    )
}

#[cfg(all(test, not(target_os = "android")))]
#[test]
fn advisory_stream_errors_do_not_reopen_the_output() {
    for kind in [
        ErrorKind::DeviceChanged,
        ErrorKind::Xrun,
        ErrorKind::RealtimeDenied,
    ] {
        assert!(!requires_reopen(kind));
    }
    for kind in [
        ErrorKind::DeviceNotAvailable,
        ErrorKind::StreamInvalidated,
        ErrorKind::HostUnavailable,
    ] {
        assert!(requires_reopen(kind));
    }
}

struct CallbackState {
    cons: HeapCons<PcmBlock>,
    analysis_prod: HeapProd<(f32, f32)>,
    shared: Arc<OutputSharedState>,
    channels: usize,
    in_channels: usize,
    current_block: Option<PcmBlock>,
    block_frame_idx: usize,
    dsp: OutputDsp,
    was_starved: bool,
    passed: u64,
}

impl CallbackState {
    #[inline]
    fn next_stereo_frame(&mut self) -> (f32, f32) {
        let active_gen = self.shared.active_generation.load(Ordering::Acquire);
        let paused = self.shared.paused.load(Ordering::Acquire);
        let target_gain = if paused {
            0.0
        } else {
            self.shared.target_gain()
        };

        if self.dsp.ramp_to(target_gain) && paused {
            return (0.0, 0.0);
        }

        // Discard stale generation blocks
        loop {
            if let Some(ref b) = self.current_block {
                if b.generation != active_gen || self.block_frame_idx >= b.valid_frames {
                    self.current_block = None;
                    self.block_frame_idx = 0;
                } else {
                    break;
                }
            }

            match self.cons.try_pop() {
                Some(b) => {
                    if b.generation != active_gen || !self.shared.accept_block(&b, &mut self.passed) {
                        continue;
                    }
                    if b.is_track_end {
                        self.shared
                            .ended_generation
                            .store(b.generation, Ordering::Release);
                        return (0.0, 0.0);
                    }
                    self.shared
                        .current_track_id
                        .store(b.track_id, Ordering::Relaxed);
                    self.shared.position_ms.store(b.start_ms, Ordering::Relaxed);
                    self.current_block = Some(b);
                    self.block_frame_idx = 0;
                    if self.was_starved {
                        self.dsp.fade_in();
                        self.was_starved = false;
                    }
                    break;
                }
                None => {
                    if !paused {
                        self.was_starved = true;
                    }
                    return (0.0, 0.0);
                }
            }
        }

        if let Some(ref b) = self.current_block {
            let idx = self.block_frame_idx * self.in_channels;
            let (l, r) = if self.in_channels == 2 {
                (b.samples[idx], b.samples[idx + 1])
            } else {
                let m = b.samples[idx];
                (m, m)
            };
            self.block_frame_idx += 1;
            let _ = self.analysis_prod.try_push((l, r));
            self.dsp.process(
                (l, r),
                self.shared.eq_gains.load(Ordering::Relaxed),
                b.generation,
                b.track_id,
            )
        } else {
            (0.0, 0.0)
        }
    }

    fn fill_f32(&mut self, data: &mut [f32]) {
        let ch = self.channels.max(1);
        for frame in data.chunks_mut(ch) {
            let (l, r) = self.next_stereo_frame();
            if ch >= 2 {
                frame[0] = l;
                frame[1] = r;
                for s in frame.iter_mut().skip(2) {
                    *s = 0.0;
                }
            } else {
                frame[0] = (l + r) * 0.5;
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    fn fill_f64(&mut self, data: &mut [f64]) {
        let ch = self.channels.max(1);
        for frame in data.chunks_mut(ch) {
            let (l, r) = self.next_stereo_frame();
            if ch >= 2 {
                frame[0] = l as f64;
                frame[1] = r as f64;
                for s in frame.iter_mut().skip(2) {
                    *s = 0.0;
                }
            } else {
                frame[0] = ((l + r) * 0.5) as f64;
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    fn fill_i32(&mut self, data: &mut [i32]) {
        let ch = self.channels.max(1);
        let scale = i32::MAX as f64;
        for frame in data.chunks_mut(ch) {
            let (l, r) = self.next_stereo_frame();
            let li = (l as f64 * scale).clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            let ri = (r as f64 * scale).clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            if ch >= 2 {
                frame[0] = li;
                frame[1] = ri;
                for s in frame.iter_mut().skip(2) {
                    *s = 0;
                }
            } else {
                frame[0] =
                    (((l + r) as f64 * 0.5) * scale).clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    fn fill_i16(&mut self, data: &mut [i16]) {
        let ch = self.channels.max(1);
        for frame in data.chunks_mut(ch) {
            let (l, r) = self.next_stereo_frame();
            let li = (l * i16::MAX as f32) as i16;
            let ri = (r * i16::MAX as f32) as i16;
            if ch >= 2 {
                frame[0] = li;
                frame[1] = ri;
                for s in frame.iter_mut().skip(2) {
                    *s = 0;
                }
            } else {
                frame[0] = (((l + r) * 0.5) * i16::MAX as f32) as i16;
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    fn fill_u16(&mut self, data: &mut [u16]) {
        let ch = self.channels.max(1);
        for frame in data.chunks_mut(ch) {
            let (l, r) = self.next_stereo_frame();
            let lu = ((l * 0.5 + 0.5) * u16::MAX as f32) as u16;
            let ru = ((r * 0.5 + 0.5) * u16::MAX as f32) as u16;
            if ch >= 2 {
                frame[0] = lu;
                frame[1] = ru;
                for s in frame.iter_mut().skip(2) {
                    *s = u16::MAX / 2;
                }
            } else {
                frame[0] = ((((l + r) * 0.25) + 0.5) * u16::MAX as f32) as u16;
            }
        }
    }
}

/// Frames per device period on Linux. The ALSA default through PipeWire keeps
/// only ~20 ms queued, which goes silent for most of every cycle when the
/// graph runs a large quantum (power-saving setups force 8192 = 170 ms).
/// Two periods of 4096 cover one 8192 cycle. `MUSIC_AUDIO_PERIOD` overrides.
#[cfg(target_os = "linux")]
const LINUX_PERIOD_FRAMES: u32 = 4096;

#[cfg(target_os = "linux")]
fn output_buffer_size(supported: &cpal::SupportedBufferSize) -> cpal::BufferSize {
    let wanted = std::env::var("MUSIC_AUDIO_PERIOD")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(LINUX_PERIOD_FRAMES);
    if wanted == 0 {
        return cpal::BufferSize::Default;
    }
    match supported {
        cpal::SupportedBufferSize::Range { min, max } => {
            cpal::BufferSize::Fixed(wanted.clamp(*min, *max))
        }
        cpal::SupportedBufferSize::Unknown => cpal::BufferSize::Fixed(wanted),
    }
}

#[cfg(not(target_os = "linux"))]
fn output_buffer_size(_supported: &cpal::SupportedBufferSize) -> cpal::BufferSize {
    cpal::BufferSize::Default
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::config::AppConfig;
    use crate::core::audio::BLOCK_FRAMES;
    use crate::core::fft::{AudioAnalyzer, FFT_SIZE};
    use crate::core::types::{CoverMode, VisualizerMode};
    use ratatui::{Terminal, backend::TestBackend};
    use ringbuf::{HeapRb, traits::Split};

    #[test]
    fn a_handover_called_off_takes_all_of_its_blocks_with_it() {
        let shared = OutputSharedState::new(0.0);
        let mut queue = crate::core::queue::QueueState::default();
        queue.replace(vec![(2, crate::core::queue::QueueSource::Local)], 0);
        let block = |token| PcmBlock { transition: queue.transition(0, token), ..PcmBlock::default() };
        shared.set_queue_revision(queue.revision);
        let (first, second) = (block(5), block(6));
        let mut passed = 0;
        assert!(shared.arm_transition(first.transition.unwrap()));
        shared.set_queue_revision(queue.revision + 1);
        assert!(!shared.accept_block(&first, &mut passed));
        assert!(!shared.accept_block(&first, &mut passed), "nor the ones behind it");

        shared.set_queue_revision(queue.revision);
        assert!(shared.arm_transition(second.transition.unwrap()));
        assert!(shared.accept_block(&second, &mut passed));
        // the song that plays is not cut by what happens to the queue now
        shared.set_queue_revision(queue.revision + 1);
        assert!(shared.accept_block(&second, &mut passed));
        assert!(!shared.accept_block(&first, &mut passed));
    }

    #[test]
    fn ten_percent_volume_still_drives_both_visualizers() {
        let (mut output, cons) = HeapRb::new(FFT_SIZE / BLOCK_FRAMES).split();
        let (analysis_prod, analysis_cons) = HeapRb::new(FFT_SIZE).split();
        let shared = Arc::new(OutputSharedState::new(0.1));
        shared.paused.store(false, Ordering::Release);
        let mut callback = CallbackState {
            cons,
            analysis_prod,
            shared,
            channels: 2,
            in_channels: 2,
            current_block: None,
            block_frame_idx: 0,
            dsp: OutputDsp::new(48_000),
            was_starved: false,
            passed: 0,
        };
        for start in (0..FFT_SIZE).step_by(BLOCK_FRAMES) {
            let mut block = PcmBlock {
                valid_frames: BLOCK_FRAMES,
                ..PcmBlock::default()
            };
            for (index, stereo) in block.samples.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let phase = (start + index) as f32 * std::f32::consts::TAU / 48_000.0;
                let sample = 0.014
                    * ((phase * 210.0).sin() + (phase * 1170.0).sin() + (phase * 5070.0).sin());
                stereo.copy_from_slice(&[sample, -sample]);
            }
            assert!(output.try_push(block).is_ok());
        }
        let mut loudest: f32 = 0.0;
        for _ in 0..FFT_SIZE {
            loudest = loudest.max(callback.next_stereo_frame().0.abs());
        }
        assert!(loudest > 0.0 && loudest < 0.001);
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.analyzer = AudioAnalyzer::new(analysis_cons, 48_000);
        let level = app
            .analyzer
            .update(0.05, true)
            .bands
            .into_iter()
            .fold(0.0, f32::max);
        assert!(level > 0.1, "FFT band: {level}");
        let mut terminal = Terminal::new(TestBackend::new(60, 28)).unwrap();
        app.config.cover_mode = CoverMode::StaticGlow;
        for mode in [VisualizerMode::Perimeter, VisualizerMode::Bars] {
            app.config.visualizer_mode = mode;
            terminal
                .draw(|frame| crate::ui::cover_pane::draw(frame, &mut app, frame.area()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let cover = crate::ui::cover_pane::layout_for(&app, buffer.area).cover;
            assert!(
                buffer.content().iter().enumerate().any(|(index, cell)| {
                    let (x, y) = buffer.pos_of(index);
                    !cover.contains((x, y).into()) && cell.symbol() != " "
                }),
                "{mode:?} was blank"
            );
        }
        let decayed = app
            .analyzer
            .update(0.5, true)
            .bands
            .into_iter()
            .fold(0.0, f32::max);
        assert!(decayed < 0.01, "stale FFT: {decayed}");
    }
}
