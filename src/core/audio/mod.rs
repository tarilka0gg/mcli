pub mod decode;
#[cfg(windows)]
pub mod exclusive;
pub mod shared;

use crate::core::queue::QueueTransition;
use crate::core::stream::http_source::HttpAudioError;
pub mod eq;
use crate::core::types::{
    AnalysisConsumer, AudioCommand, AudioEvent, OutputFormatInfo, OutputMode, Playable,
    PlaybackSnapshot, TrackId, TrackSource, TransportState,
};
use crossbeam_channel::{Receiver, Sender, bounded};
use decode::{DecodeStep, TrackDecoder};
#[cfg(windows)]
use exclusive::ExclusiveOutput;
use ringbuf::HeapRb;
use ringbuf::traits::{Observer, Producer, Split};
use shared::{OutputSharedState, SharedOutput, TransitionStatus};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const BLOCK_FRAMES: usize = 256;
pub const MAX_CHANNELS: usize = 2;

#[derive(Clone)]
pub struct PcmBlock {
    pub generation: u64,
    pub track_id: TrackId,
    pub start_ms: u64,
    pub valid_frames: usize,
    pub is_track_end: bool,
    pub transition: Option<QueueTransition>,
    pub samples: [f32; BLOCK_FRAMES * MAX_CHANNELS],
}

impl Default for PcmBlock {
    fn default() -> Self {
        Self {
            generation: 0,
            track_id: 0,
            start_ms: 0,
            valid_frames: 0,
            is_track_end: false,
            transition: None,
            samples: [0.0; BLOCK_FRAMES * MAX_CHANNELS],
        }
    }
}

enum ActiveOutput {
    Shared(SharedOutput),
    #[cfg(windows)]
    Exclusive(ExclusiveOutput),
    #[cfg(test)]
    Simulated(OutputFormatInfo, Option<Receiver<String>>),
}

impl ActiveOutput {
    fn info(&self) -> &OutputFormatInfo {
        match self {
            Self::Shared(s) => s.info(),
            #[cfg(windows)]
            Self::Exclusive(e) => e.info(),
            #[cfg(test)]
            Self::Simulated(info, _) => info,
        }
    }

    fn set_running(&self, running: bool) {
        match self {
            Self::Shared(output) => output.set_running(running),
            #[cfg(windows)]
            Self::Exclusive(_) => {}
            #[cfg(test)]
            Self::Simulated(..) => {}
        }
    }

    /// Exclusive and simulated outputs are never stopped.
    fn is_running(&self) -> bool {
        match self {
            Self::Shared(output) => output.is_running(),
            #[cfg(windows)]
            Self::Exclusive(_) => true,
            #[cfg(test)]
            Self::Simulated(..) => true,
        }
    }

    fn take_failure(&self) -> Option<String> {
        match self {
            Self::Shared(output) => output.take_failure(),
            #[cfg(windows)]
            Self::Exclusive(output) => output.take_failure(),
            #[cfg(test)]
            Self::Simulated(_, errors) => errors.as_ref()?.try_recv().ok(),
        }
    }
}

pub struct AudioEngine {
    pub cmd_tx: Sender<AudioCommand>,
    pub evt_rx: Receiver<AudioEvent>,
    shared_state: Arc<OutputSharedState>,
    snapshot_meta: Arc<std::sync::Mutex<SnapshotMeta>>,
    _control_thread: Option<JoinHandle<()>>,
}

#[derive(Default, Clone)]
struct SnapshotMeta {
    duration_ms: Option<u64>,
    output_format: Option<OutputFormatInfo>,
    seekable: bool,
    state: TransportState,
}

impl AudioEngine {
    pub fn start(
        initial_volume: f32,
        initial_device: Option<String>,
        initial_mode: OutputMode,
    ) -> Result<(Self, AnalysisConsumer, u32), String> {
        let (cmd_tx, cmd_rx) = bounded::<AudioCommand>(64);
        let (evt_tx, evt_rx) = bounded::<AudioEvent>(128);

        let shared_state = Arc::new(OutputSharedState::new(initial_volume));
        let snapshot_meta = Arc::new(std::sync::Mutex::new(SnapshotMeta::default()));
        let mut fallback_msg = None;

        let mut try_output = |device: Option<&str>| {
            open_output(device, initial_mode, &shared_state).or_else(|error| {
                if initial_mode == OutputMode::Shared {
                    return Err(error);
                }
                let opened = open_output(device, OutputMode::Shared, &shared_state)?;
                fallback_msg = Some(format!("Exclusive unavailable ({error}) → Shared"));
                Ok(opened)
            })
        };
        let opened = match try_output(initial_device.as_deref()) {
            Ok(opened) => opened,
            Err(error) if initial_device.is_some() => {
                let opened = try_output(None)?;
                fallback_msg = Some(format!("{error} · system output selected"));
                opened
            }
            Err(error) => return Err(error),
        };
        let OpenedOutput {
            output,
            pcm: prod,
            analysis: analysis_cons,
        } = opened;
        let out_info = output.info().clone();
        let out_rate = out_info.sample_rate;
        if let Ok(mut m) = snapshot_meta.lock() {
            m.output_format = Some(out_info);
        }
        if let Some(message) = fallback_msg {
            let _ = evt_tx.send(AudioEvent::Error { message });
        }

        let shared_clone = shared_state.clone();
        let meta_clone = snapshot_meta.clone();

        let handle = std::thread::Builder::new()
            .name("audio-control".into())
            .spawn(move || {
                run_control_loop(
                    cmd_rx,
                    evt_tx,
                    prod,
                    output,
                    shared_clone,
                    meta_clone,
                    open_output,
                );
            })
            .map_err(|e| format!("Could not start the audio stream: {e}"))?;

        Ok((
            Self {
                cmd_tx,
                evt_rx,
                shared_state,
                snapshot_meta,
                _control_thread: Some(handle),
            },
            analysis_cons,
            out_rate,
        ))
    }

    #[cfg(test)]
    pub(crate) fn for_test(volume: f32) -> (Self, Receiver<AudioCommand>, Sender<AudioEvent>) {
        let (cmd_tx, commands) = bounded(64);
        let (events, evt_rx) = bounded(128);
        let engine = Self {
            cmd_tx,
            evt_rx,
            shared_state: Arc::new(OutputSharedState::new(volume)),
            snapshot_meta: Arc::new(std::sync::Mutex::new(SnapshotMeta::default())),
            _control_thread: None,
        };
        (engine, commands, events)
    }

    #[cfg(test)]
    pub(crate) fn for_stream_test() -> (Self, impl FnMut() -> Option<PcmBlock>) {
        use ringbuf::traits::Consumer;
        let (cmd_tx, cmd_rx) = bounded(64);
        let (evt_tx, evt_rx) = bounded(128);
        let shared_state = Arc::new(OutputSharedState::new(1.0));
        let snapshot_meta = Arc::new(std::sync::Mutex::new(SnapshotMeta::default()));
        let (pcm, mut output) = HeapRb::<PcmBlock>::new(16).split();
        let format = OutputFormatInfo {
            device_name: "Test".into(),
            sample_rate: 48_000,
            channels: 1,
            mode: OutputMode::Shared,
        };
        let shared = shared_state.clone();
        let meta = snapshot_meta.clone();
        let thread = std::thread::spawn(move || {
            run_control_loop(
                cmd_rx,
                evt_tx,
                pcm,
                ActiveOutput::Simulated(format, None),
                shared,
                meta,
                |_, _, _| Err("Test output".into()),
            );
        });
        let shared = shared_state.clone();
        let pull = move || {
            if shared.paused.load(Ordering::Acquire) {
                return None;
            }
            let generation = shared.active_generation.load(Ordering::Acquire);
            while let Some(block) = output.try_pop() {
                if block.generation != generation || !shared.accept_block(&block) {
                    continue;
                }
                if block.is_track_end {
                    shared
                        .ended_generation
                        .store(block.generation, Ordering::Release);
                } else {
                    shared
                        .current_track_id
                        .store(block.track_id, Ordering::Relaxed);
                    shared.position_ms.store(block.start_ms, Ordering::Release);
                }
                return Some(block);
            }
            None
        };
        (
            Self {
                cmd_tx,
                evt_rx,
                shared_state,
                snapshot_meta,
                _control_thread: Some(thread),
            },
            pull,
        )
    }

    #[cfg(test)]
    pub(crate) fn set_test_state(&self, state: TransportState) {
        self.snapshot_meta.lock().unwrap().state = state;
    }

    pub fn set_queue_revision(&self, revision: u64) {
        self.shared_state.set_queue_revision(revision);
    }

    pub fn transition_consumed(&self, token: u64) -> bool {
        self.shared_state.transition_consumed(token)
    }

    #[cfg(test)]
    pub(crate) fn transition_armed(&self, token: u64) -> bool {
        matches!(
            self.shared_state.transition_status(token),
            TransitionStatus::Waiting
        )
    }

    pub fn snapshot(&self) -> PlaybackSnapshot {
        let meta = self
            .snapshot_meta
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default();
        let track_raw = self.shared_state.current_track_id.load(Ordering::Relaxed);
        PlaybackSnapshot {
            track_id: if track_raw == 0 {
                None
            } else {
                Some(track_raw)
            },
            position_ms: self.shared_state.position_ms.load(Ordering::Relaxed),
            duration_ms: meta.duration_ms,
            state: meta.state,
            output_format: meta.output_format,
            seekable: meta.seekable,
        }
    }

    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(AudioCommand::Shutdown);
        if let Some(h) = self._control_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct OpenedOutput {
    output: ActiveOutput,
    pcm: ringbuf::HeapProd<PcmBlock>,
    analysis: AnalysisConsumer,
}

fn open_output(
    device_name: Option<&str>,
    mode: OutputMode,
    shared: &Arc<OutputSharedState>,
) -> Result<OpenedOutput, String> {
    allocate_output(|consumer, analysis_producer| match mode {
        #[cfg(windows)]
        OutputMode::Exclusive => Ok(ActiveOutput::Exclusive(ExclusiveOutput::open_by_name(
            device_name,
            consumer,
            analysis_producer,
            shared.clone(),
        )?)),
        _ => Ok(ActiveOutput::Shared(SharedOutput::open_by_name(
            device_name,
            consumer,
            analysis_producer,
            shared.clone(),
        )?)),
    })
}

fn allocate_output(
    open: impl FnOnce(
        ringbuf::HeapCons<PcmBlock>,
        ringbuf::HeapProd<(f32, f32)>,
    ) -> Result<ActiveOutput, String>,
) -> Result<OpenedOutput, String> {
    let (pcm, consumer) = HeapRb::<PcmBlock>::new(96).split();
    let (analysis_producer, analysis) = HeapRb::<(f32, f32)>::new(16384).split();
    let output = open(consumer, analysis_producer)?;
    Ok(OpenedOutput {
        output,
        pcm,
        analysis,
    })
}

fn reconnect_track(
    playable: &Playable,
    format: &OutputFormatInfo,
    position: u64,
) -> Result<(TrackDecoder, u64), decode::DecodeError> {
    let mut decoder = TrackDecoder::open(playable, format.sample_rate, format.channels)?;
    let position = if position > 0 && decoder.capabilities().seekable {
        decoder.seek_ms(position)?
    } else {
        0
    };
    Ok((decoder, position))
}

fn run_control_loop(
    cmd_rx: Receiver<AudioCommand>,
    evt_tx: Sender<AudioEvent>,
    mut prod: ringbuf::HeapProd<PcmBlock>,
    initial_output: ActiveOutput,
    shared: Arc<OutputSharedState>,
    meta: Arc<std::sync::Mutex<SnapshotMeta>>,
    open_output: impl Fn(
        Option<&str>,
        OutputMode,
        &Arc<OutputSharedState>,
    ) -> Result<OpenedOutput, String>,
) {
    let mut out_info = initial_output.info().clone();
    let mut output = Some(initial_output);
    let mut current: Option<TrackDecoder> = None;
    let mut current_playable: Option<Playable> = None;
    let mut primed: Option<(QueueTransition, Playable, TrackDecoder)> = None;
    let mut pending_transition: Option<(QueueTransition, Playable, TrackDecoder)> = None;
    let mut active_request_id = 0;
    let mut generation: u64 = 1;
    let mut playing = false;
    let mut active_track_id: Option<TrackId> = None;
    let mut last_reported_ended_gen: u64 = 0;
    let mut end_queued = false;
    let mut last_recovery: Option<Instant> = None;
    // The device stream is stopped after a short silence so an idle or paused
    // player causes no wakeups; it restarts as soon as audio is wanted again.
    let mut silent_since: Option<Instant> = None;

    let set_state = |state: TransportState, meta: &Arc<std::sync::Mutex<SnapshotMeta>>| {
        if let Ok(mut m) = meta.lock() {
            m.state = state;
        }
    };

    loop {
        let mut pending_seek: Option<(u64, u64)> = None;
        let mut pending_vol: Option<f32> = None;
        let mut should_exit = false;

        // no device is as quiet as a stopped one
        let mut output_stopped = output.is_none();
        if let Some(active) = output.as_ref() {
            if !shared.paused.load(Ordering::Acquire) {
                silent_since = None;
                if !active.is_running() {
                    active.set_running(true);
                }
            } else if active.is_running() {
                // Let the pause fade-out finish before stopping the device.
                let since = *silent_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(300) {
                    active.set_running(false);
                }
            }
            output_stopped = !active.is_running();
        }

        // The output ring holds ~0.5 s; commands wake the loop immediately anyway.
        // While a track plays on with the ring full, the device takes it in
        // periods (85 ms at 4096 frames): sleep until ~200 ms of it is left
        // (at most 100 ms) instead of looking every 10 ms, 9 times in 10 for
        // nothing. Near a track's end (end_queued) the end is still noticed
        // within 10 ms.
        let poll_timeout = if current.is_some() && playing && !end_queued {
            let buffered_ms = prod.occupied_len() as u64 * BLOCK_FRAMES as u64 * 1000
                / u64::from(out_info.sample_rate.max(1));
            Duration::from_millis(buffered_ms.saturating_sub(200).clamp(10, 100))
        } else if current.is_some() && playing {
            Duration::from_millis(10)
        } else if output_stopped {
            Duration::from_secs(1)
        } else {
            Duration::from_millis(15)
        };

        let first_cmd = if pending_transition.is_some() && !shared.paused.load(Ordering::Acquire) {
            cmd_rx.recv_timeout(Duration::from_millis(1)).ok()
        } else if current.is_some() && playing && !end_queued && prod.vacant_len() > 4 {
            cmd_rx.try_recv().ok()
        } else {
            cmd_rx.recv_timeout(poll_timeout).ok()
        };

        let mut cmds = Vec::new();
        if let Some(c) = first_cmd {
            cmds.push(c);
            while let Ok(next) = cmd_rx.try_recv() {
                cmds.push(next);
            }
        }

        if let Some((transition, _, _)) = &pending_transition {
            match shared.transition_status(transition.token) {
                TransitionStatus::Consumed => {
                    let (transition, playable, decoder) = pending_transition.take().unwrap();
                    let capabilities = decoder.capabilities();
                    active_track_id = Some(playable.track_id);
                    current_playable = Some(playable);
                    current = Some(decoder);
                    if let Ok(mut m) = meta.lock() {
                        m.duration_ms = capabilities.duration_ms;
                        m.seekable = capabilities.seekable;
                    }
                    let _ = evt_tx.send(AudioEvent::TrackChanged {
                        transition,
                        track_id: active_track_id.unwrap(),
                    });
                }
                TransitionStatus::Cancelled => pending_transition = None,
                TransitionStatus::Waiting => {}
            }
        }

        // A manual switch takes priority over an error from the output it replaces.
        if !cmds
            .iter()
            .any(|cmd| matches!(cmd, AudioCommand::SetDevice { .. }))
            && let Some(reason) = output.as_ref().and_then(ActiveOutput::take_failure)
        {
            cmds.push(AudioCommand::RecoverOutput(reason));
        }

        // Play pressed with no device left: try the system output again
        // (a headset that has reconnected), unless a device was picked.
        if output.is_none()
            && cmds.iter().any(|cmd| {
                matches!(
                    cmd,
                    AudioCommand::SetPaused(false) | AudioCommand::Open { autoplay: true, .. }
                )
            })
            && !cmds.iter().any(|cmd| {
                matches!(
                    cmd,
                    AudioCommand::SetDevice { .. } | AudioCommand::RecoverOutput(_)
                )
            })
        {
            last_recovery = None;
            cmds.insert(0, AudioCommand::RecoverOutput("Audio output is back".into()));
        }

        for cmd in cmds {
            match cmd {
                AudioCommand::Shutdown => {
                    shared.paused.store(true, Ordering::Release);
                    should_exit = true;
                    break;
                }
                AudioCommand::SetVolume(v) => {
                    pending_vol = Some(v.clamp(0.0, 1.0));
                }
                AudioCommand::SetEqualizer(settings) => {
                    shared
                        .eq_gains
                        .store(settings.packed_gains(), Ordering::Relaxed);
                }
                AudioCommand::Seek {
                    target_ms,
                    request_id,
                } => {
                    pending_seek = Some((target_ms, request_id));
                }
                AudioCommand::SetPaused(p) => {
                    if output.is_none() {
                        continue;
                    }
                    playing = !p;
                    shared.paused.store(p, Ordering::Release);
                    if current.is_some() {
                        set_state(
                            if p {
                                TransportState::Paused
                            } else {
                                TransportState::Playing
                            },
                            &meta,
                        );
                    }
                }
                command @ (AudioCommand::SetDevice { .. } | AudioCommand::RecoverOutput(_)) => {
                    let (request_id, device_name, mode, reason) = match command {
                        AudioCommand::SetDevice {
                            request_id,
                            device_name,
                            mode,
                        } => (Some(request_id), device_name, mode, None),
                        AudioCommand::RecoverOutput(reason) => {
                            (None, None, out_info.mode, Some(reason))
                        }
                        _ => unreachable!(),
                    };
                    let was_paused = shared.paused.swap(true, Ordering::AcqRel);
                    let mut released = false;
                    let mut opened = if reason.is_some() {
                        drop(output.take());
                        released = true;
                        if last_recovery.is_some_and(|last| last.elapsed() < Duration::from_secs(2))
                        {
                            Err("The audio output disconnected again".into())
                        } else {
                            last_recovery = Some(Instant::now());
                            open_output(None, mode, &shared).or_else(|error| {
                                if mode == OutputMode::Shared {
                                    Err(error)
                                } else {
                                    open_output(None, OutputMode::Shared, &shared)
                                }
                            })
                        }
                    } else {
                        open_output(device_name.as_deref(), mode, &shared)
                    };
                    let mut resume_ms = shared.position_ms.load(Ordering::Acquire);

                    // Exclusive WASAPI can require the current client to release the endpoint.
                    // Try opening alongside it first, so an unavailable endpoint usually leaves
                    // the old stream and its buffered PCM intact.
                    if cfg!(windows)
                        && opened.is_err()
                        && output.is_some()
                        && (mode == OutputMode::Exclusive || out_info.mode == OutputMode::Exclusive)
                        && device_name
                            .as_ref()
                            .is_none_or(|name| *name == out_info.device_name)
                    {
                        drop(output.take());
                        resume_ms = shared.position_ms.load(Ordering::Acquire);
                        opened = open_output(device_name.as_deref(), mode, &shared);
                        released = true;
                    }

                    let playing_track = current_playable.as_ref().filter(|_| {
                        shared.ended_generation.load(Ordering::Acquire) != generation
                            && (current.is_some() || playing)
                    });
                    let switched = opened.and_then(|opened| {
                        let resumed = playing_track
                            .map(|playable| {
                                reconnect_track(
                                    playable,
                                    opened.output.info(),
                                    resume_ms,
                                )
                            })
                            .transpose();
                        match resumed {
                            Ok(resumed) => Ok((opened, resumed, None)),
                            Err(error) if reason.is_some() => Ok((opened, None, Some(error))),
                            Err(error) => Err(format!("Could not restore the track: {error}")),
                        }
                    });

                    match switched {
                        Ok((opened, resumed, source_error)) => {
                            // Drop the old callback before changing its generation or position.
                            out_info = opened.output.info().clone();
                            drop(output.replace(opened.output));
                            prod = opened.pcm;
                            let ended = shared.ended_generation.load(Ordering::Acquire)
                                == generation
                                && last_reported_ended_gen != generation;
                            generation += 1;
                            if ended {
                                shared.ended_generation.store(generation, Ordering::Release);
                            }
                            shared
                                .active_generation
                                .store(generation, Ordering::Release);
                            primed = None;
                            pending_transition = None;
                            end_queued = ended;
                            let mut restarted_vod = false;
                            if let Some((decoder, position)) = resumed {
                                let caps = decoder.capabilities();
                                restarted_vod = resume_ms > 0
                                    && !caps.seekable
                                    && playing_track.is_some_and(|p| {
                                        matches!(p.source, TrackSource::HttpVod { .. })
                                    });
                                if let Ok(mut m) = meta.lock() {
                                    m.seekable = caps.seekable;
                                    m.duration_ms = caps.duration_ms;
                                }
                                current = Some(decoder);
                                shared.position_ms.store(position, Ordering::Release);
                            }
                            if let Ok(mut m) = meta.lock() {
                                m.output_format = Some(out_info.clone());
                            }
                            shared
                                .paused
                                .store(was_paused || source_error.is_some(), Ordering::Release);
                            if let Some(request_id) = request_id {
                                last_recovery = None;
                                let _ = evt_tx.send(AudioEvent::DeviceConfirmed {
                                    request_id,
                                    format: out_info.clone(),
                                    analysis: opened.analysis,
                                });
                            } else if let Some(reason) = reason {
                                let _ = evt_tx.send(AudioEvent::OutputRecovered {
                                    format: out_info.clone(),
                                    analysis: opened.analysis,
                                    reason,
                                });
                            }
                            if let Some(error) = source_error {
                                report_source_error(
                                    &evt_tx,
                                    error,
                                    active_request_id,
                                    active_track_id.unwrap_or(0),
                                );
                                current = None;
                                playing = false;
                                set_state(TransportState::Stopped, &meta);
                            }
                            if restarted_vod {
                                let _ = evt_tx.send(AudioEvent::Error {
                                    message: "The stream cannot seek and plays from the start"
                                        .into(),
                                });
                            }
                        }
                        Err(mut message) => {
                            let mut analysis = None;
                            if released && reason.is_none() {
                                match open_output(
                                    Some(&out_info.device_name),
                                    out_info.mode,
                                    &shared,
                                ) {
                                    Ok(restored) => {
                                        out_info = restored.output.info().clone();
                                        prod = restored.pcm;
                                        output = Some(restored.output);
                                        analysis = Some(restored.analysis);
                                        end_queued = false;
                                        primed = None;
                                        pending_transition = None;
                                        generation += 1;
                                        shared
                                            .active_generation
                                            .store(generation, Ordering::Release);
                                        if let Some(decoder) = current.as_mut()
                                            && decoder.capabilities().seekable
                                        {
                                            match decoder.seek_ms(resume_ms) {
                                                Ok(position) => shared
                                                    .position_ms
                                                    .store(position, Ordering::Release),
                                                Err(error) => message.push_str(&format!(
                                                    " · track position: {error}"
                                                )),
                                            }
                                        }
                                    }
                                    Err(error) => {
                                        message.push_str(&format!(
                                            " · previous output unavailable: {error}"
                                        ));
                                    }
                                }
                            }
                            let active = output.as_ref().map(|output| output.info().clone());
                            if let Ok(mut m) = meta.lock() {
                                m.output_format = active.clone();
                            }
                            shared
                                .paused
                                .store(was_paused || active.is_none(), Ordering::Release);
                            if active.is_none() {
                                playing = false;
                                primed = None;
                                pending_transition = None;
                                end_queued = false;
                                if current.is_some() {
                                    set_state(TransportState::Paused, &meta);
                                }
                            }
                            if let Some(request_id) = request_id {
                                let _ = evt_tx.send(AudioEvent::DeviceFailed {
                                    request_id,
                                    active,
                                    analysis,
                                    message,
                                });
                            } else if let Some(reason) = reason {
                                let _ = evt_tx.send(AudioEvent::OutputUnavailable(format!(
                                    "{reason} · {message}"
                                )));
                            }
                        }
                    }
                }
                AudioCommand::Stop => {
                    generation += 1;
                    shared
                        .active_generation
                        .store(generation, Ordering::Release);
                    shared.paused.store(true, Ordering::Release);
                    shared.current_track_id.store(0, Ordering::Release);
                    shared.position_ms.store(0, Ordering::Release);
                    current = None;
                    current_playable = None;
                    primed = None;
                    pending_transition = None;
                    end_queued = false;
                    active_track_id = None;
                    playing = false;
                    if let Ok(mut m) = meta.lock() {
                        m.duration_ms = None;
                        m.seekable = false;
                    }
                    set_state(TransportState::Stopped, &meta);
                }
                AudioCommand::PrimeNext {
                    playable,
                    transition,
                } => {
                    primed = None;
                    if let (Some(p), Some(transition)) = (playable, transition)
                        && transition.queue_revision == shared.current_queue_revision()
                        && matches!(p.source, crate::core::types::TrackSource::Local(_))
                        && let Ok(dec) =
                            TrackDecoder::open(&p, out_info.sample_rate, out_info.channels)
                    {
                        primed = Some((transition, p, dec));
                    }
                }
                AudioCommand::Open {
                    playable,
                    autoplay,
                    resume_ms,
                    request_id,
                    stream_open,
                } => {
                    pending_seek = None;
                    active_request_id = request_id;
                    pending_transition = None;
                    end_queued = false;
                    generation += 1;
                    shared
                        .active_generation
                        .store(generation, Ordering::Release);
                    shared.paused.store(true, Ordering::Release);
                    primed = None;
                    set_state(TransportState::Buffering, &meta);

                    let opened = TrackDecoder::open_with_options(
                        &playable,
                        out_info.sample_rate,
                        out_info.channels,
                        stream_open.as_ref(),
                    )
                    .and_then(|mut decoder| {
                        let position = if let Some(target) = resume_ms
                            && decoder.capabilities().seekable
                        {
                            decoder.seek_ms(target)?
                        } else {
                            0
                        };
                        for _ in 0..16 {
                            if output.is_none() || prod.vacant_len() == 0 {
                                break;
                            }
                            match decoder.next_block(generation) {
                                DecodeStep::Block(block) => {
                                    let _ = prod.try_push(block);
                                }
                                DecodeStep::Eof => break,
                                DecodeStep::Error(error) => return Err(error),
                            }
                        }
                        Ok((decoder, position))
                    });
                    match opened {
                        Ok((dec, position)) => {
                            let caps = dec.capabilities();
                            active_track_id = Some(playable.track_id);
                            current_playable = Some(playable.clone());
                            shared
                                .current_track_id
                                .store(playable.track_id, Ordering::Release);
                            shared.position_ms.store(position, Ordering::Release);
                            if let Ok(mut m) = meta.lock() {
                                m.duration_ms = caps.duration_ms;
                                m.seekable = caps.seekable;
                            }
                            current = Some(dec);

                            playing = autoplay && output.is_some();
                            shared.paused.store(!playing, Ordering::Release);
                            let _ = evt_tx.send(AudioEvent::Opened { request_id });
                            set_state(
                                if playing {
                                    TransportState::Playing
                                } else {
                                    TransportState::Paused
                                },
                                &meta,
                            );
                        }
                        Err(e) => {
                            current = None;
                            current_playable = None;
                            active_track_id = None;
                            playing = false;
                            set_state(TransportState::Stopped, &meta);
                            report_source_error(
                                &evt_tx,
                                e,
                                request_id,
                                playable.track_id,
                            );
                        }
                    }
                }
            }
        }

        if should_exit {
            break;
        }

        if let Some(v) = pending_vol {
            shared.set_volume(v);
        }

        if let Some((target_ms, request_id)) = pending_seek
            && let Some(dec) = current.as_mut()
        {
            pending_transition = None;
            primed = None;
            end_queued = false;
            generation += 1;
            shared
                .active_generation
                .store(generation, Ordering::Release);
            match dec.seek_ms(target_ms) {
                Ok(actual_ms) => {
                    shared.position_ms.store(actual_ms, Ordering::Release);
                    let _ = evt_tx.send(AudioEvent::SeekCompleted {
                        request_id,
                        actual_ms,
                    });
                }
                Err(e) => {
                    let source_failed = matches!(
                        &e,
                        decode::DecodeError::Http(_) | decode::DecodeError::Refused(_)
                    );
                    report_source_error(
                        &evt_tx,
                        e,
                        active_request_id,
                        active_track_id.unwrap_or(0),
                    );
                    if source_failed {
                        current = None;
                        playing = false;
                        shared.paused.store(true, Ordering::Release);
                        set_state(TransportState::Stopped, &meta);
                    }
                }
            }
        }

        let ended_gen = shared.ended_generation.load(Ordering::Acquire);
        if ended_gen == generation && ended_gen != last_reported_ended_gen {
            last_reported_ended_gen = ended_gen;
            current = None;
            end_queued = false;
            if let Some(tid) = active_track_id {
                playing = false;
                shared.paused.store(true, Ordering::Release);
                set_state(TransportState::Stopped, &meta);
                let _ = evt_tx.send(AudioEvent::Ended {
                    track_id: tid,
                    request_id: active_request_id,
                });
            }
        }

        if output.is_some() && current.is_some() && pending_transition.is_none() && !end_queued {
            let mut pushed = 0;
            while prod.vacant_len() > 0 && pushed < 8 {
                let step = match current.as_mut() {
                    Some(d) => d.next_block(generation),
                    None => break,
                };
                match step {
                    DecodeStep::Block(b) => {
                        if prod.try_push(b).is_err() {
                            break;
                        }
                        pushed += 1;
                    }
                    DecodeStep::Eof => {
                        if let Some((transition, playable, mut decoder)) = primed.take()
                            && let DecodeStep::Block(mut block) = decoder.next_block(generation)
                            && shared.arm_transition(transition)
                        {
                            block.transition = Some(transition);
                            let _ = prod.try_push(block);
                            pending_transition = Some((transition, playable, decoder));
                        } else {
                            let eof_block = PcmBlock {
                                generation,
                                track_id: active_track_id.unwrap_or(0),
                                is_track_end: true,
                                ..PcmBlock::default()
                            };
                            let _ = prod.try_push(eof_block);
                            end_queued = true;
                        }
                        break;
                    }
                    DecodeStep::Error(e) => {
                        playing = false;
                        shared.paused.store(true, Ordering::Release);
                        set_state(TransportState::Stopped, &meta);
                        report_source_error(
                            &evt_tx,
                            e,
                            active_request_id,
                            active_track_id.unwrap_or(0),
                        );
                        current = None;
                        break;
                    }
                }
            }
        }
    }
}

fn report_source_error(
    events: &Sender<AudioEvent>,
    error: decode::DecodeError,
    request_id: u64,
    track_id: TrackId,
) {
    if !matches!(error, decode::DecodeError::Http(HttpAudioError::Cancelled)) {
        let _ = events.send(AudioEvent::SourceFailed {
            error,
            request_id,
            track_id,
        });
    }
}

#[cfg(test)]
mod tests {
    fn wait_for_state(meta: &std::sync::Mutex<SnapshotMeta>, state: TransportState) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while meta.lock().unwrap().state != state {
            assert!(Instant::now() < deadline, "state never became {state:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    use super::*;
    use crate::core::fft::{AudioAnalyzer, FFT_SIZE};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    fn simulated_output(
        device: Option<&str>,
        mode: OutputMode,
        _shared: &Arc<OutputSharedState>,
    ) -> Result<OpenedOutput, String> {
        let (device_name, sample_rate) = match device {
            Some("USB DAC") => ("USB DAC", 96_000),
            None => ("Default", 48_000),
            _ => return Err("no such device".into()),
        };
        allocate_output(|_, mut producer| {
            for i in 0..FFT_SIZE {
                let t = i as f32 / sample_rate as f32;
                let sample = (std::f32::consts::TAU * 1300.0 * t).sin() * 0.6;
                producer.try_push((sample, sample)).unwrap();
            }
            Ok(ActiveOutput::Simulated(
                OutputFormatInfo {
                    device_name: device_name.into(),
                    sample_rate,
                    channels: 2,
                    mode,
                },
                None,
            ))
        })
    }

    fn strongest_band(analysis: &mut AudioAnalyzer) -> usize {
        let frame = analysis.update(0.1, true);
        assert!(frame.energy > 0.01);
        frame
            .bands
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .unwrap()
            .0
    }

    #[test]
    fn control_loop_reports_actual_output_and_hands_off_its_analysis_ring() {
        let (cmd_tx, cmd_rx) = bounded(8);
        let (evt_tx, evt_rx) = bounded(8);
        let shared = Arc::new(OutputSharedState::new(0.8));
        let meta = Arc::new(std::sync::Mutex::new(SnapshotMeta::default()));
        let initial = simulated_output(None, OutputMode::Shared, &shared).unwrap();
        let initial_band = strongest_band(&mut AudioAnalyzer::new(initial.analysis, 48_000));

        let worker = std::thread::spawn(move || {
            run_control_loop(
                cmd_rx,
                evt_tx,
                initial.pcm,
                initial.output,
                shared,
                meta,
                simulated_output,
            );
        });
        cmd_tx
            .send(AudioCommand::SetDevice {
                request_id: 17,
                device_name: Some("USB DAC".into()),
                mode: OutputMode::Exclusive,
            })
            .unwrap();
        let AudioEvent::DeviceConfirmed {
            request_id,
            format,
            analysis,
        } = evt_rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected confirmation");
        };
        assert_eq!(request_id, 17);
        assert_eq!(format.device_name, "USB DAC");
        assert_eq!(format.mode, OutputMode::Exclusive);
        assert_eq!(format.sample_rate, 96_000);
        let new_band = strongest_band(&mut AudioAnalyzer::new(analysis, format.sample_rate));
        assert!(
            initial_band.abs_diff(new_band) <= 1,
            "{initial_band} vs {new_band}"
        );

        cmd_tx
            .send(AudioCommand::SetDevice {
                request_id: 18,
                device_name: Some("missing".into()),
                mode: OutputMode::Shared,
            })
            .unwrap();
        let AudioEvent::DeviceFailed {
            request_id,
            active: Some(active),
            analysis: None,
            message,
        } = evt_rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected failure with the unchanged active output");
        };
        assert_eq!(request_id, 18);
        assert_eq!(active.device_name, format.device_name);
        assert_eq!(active.mode, format.mode);
        assert_eq!(active.sample_rate, format.sample_rate);
        assert!(message.contains("no such device"));

        cmd_tx.send(AudioCommand::Shutdown).unwrap();
        worker.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn exclusive_failure_on_current_endpoint_restores_previous_output_and_fft() {
        let (cmd_tx, cmd_rx) = bounded(8);
        let (evt_tx, evt_rx) = bounded(8);
        let shared = Arc::new(OutputSharedState::new(0.8));
        let meta = Arc::new(std::sync::Mutex::new(SnapshotMeta::default()));
        let initial = simulated_output(None, OutputMode::Shared, &shared).unwrap();
        let initial_format = initial.output.info().clone();
        let worker = std::thread::spawn(move || {
            run_control_loop(
                cmd_rx,
                evt_tx,
                initial.pcm,
                initial.output,
                shared,
                meta,
                |device, mode, shared| {
                    assert_eq!(device, Some("Default"));
                    if mode == OutputMode::Exclusive {
                        Err("Exclusive unavailable".into())
                    } else {
                        simulated_output(None, mode, shared)
                    }
                },
            );
        });
        cmd_tx
            .send(AudioCommand::SetDevice {
                request_id: 31,
                device_name: Some("Default".into()),
                mode: OutputMode::Exclusive,
            })
            .unwrap();
        let AudioEvent::DeviceFailed {
            request_id,
            active: Some(active),
            analysis: Some(analysis),
            message,
        } = evt_rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected confirmation of the restored stream in the failure event")
        };
        assert_eq!(request_id, 31);
        assert_eq!(active.device_name, initial_format.device_name);
        assert_eq!(active.mode, initial_format.mode);
        assert_eq!(active.sample_rate, initial_format.sample_rate);
        assert!(message.contains("Exclusive unavailable"));
        strongest_band(&mut AudioAnalyzer::new(analysis, active.sample_rate));
        cmd_tx.send(AudioCommand::Shutdown).unwrap();
        worker.join().unwrap();
    }

    fn wave_fixture() -> Vec<u8> {
        let samples = 48_000 * 2;
        let size = (samples * 2) as u32;
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + size).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes()); // Linear PCM
        wav.extend(1u16.to_le_bytes()); // Mono
        wav.extend(48_000u32.to_le_bytes());
        wav.extend(96_000u32.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(size.to_le_bytes());
        for index in 0..samples {
            let value: i16 = if index < samples / 2 { -12_000 } else { 12_000 };
            wav.extend(value.to_le_bytes());
        }
        wav
    }

    #[test]
    fn output_loss_recovers_on_the_default_or_pauses_for_manual_selection() {
        let path = std::env::temp_dir().join(format!("music-cli-dac-{}.wav", std::process::id()));
        std::fs::write(&path, wave_fixture()).unwrap();

        for (autoplay, default_available) in [(true, true), (false, true), (true, false)] {
            let (cmd_tx, cmd_rx) = bounded(8);
            let (evt_tx, evt_rx) = bounded(16);
            let (failure_tx, failure_rx) = bounded(1);
            let shared = Arc::new(OutputSharedState::new(1.0));
            let meta = Arc::new(std::sync::Mutex::new(SnapshotMeta::default()));
            let mut initial =
                simulated_output(Some("USB DAC"), OutputMode::Shared, &shared).unwrap();
            let ActiveOutput::Simulated(_, errors) = &mut initial.output else {
                unreachable!()
            };
            *errors = Some(failure_rx);
            let worker = std::thread::spawn({
                let shared = shared.clone();
                let meta = meta.clone();
                move || {
                    run_control_loop(
                        cmd_rx,
                        evt_tx,
                        initial.pcm,
                        initial.output,
                        shared,
                        meta,
                        |device, mode, shared| {
                            if device.is_none() && !default_available {
                                return Err("no system output".into());
                            }
                            simulated_output(device, mode, shared)
                        },
                    );
                }
            });
            let playing_state = if autoplay {
                TransportState::Playing
            } else {
                TransportState::Paused
            };
            let wait = |predicate: fn(&AudioEvent) -> bool| {
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    let event = evt_rx.recv_deadline(deadline).unwrap();
                    if predicate(&event) {
                        break event;
                    }
                }
            };
            cmd_tx
                .send(AudioCommand::Open {
                    playable: Playable {
                        track_id: 7,
                        source: TrackSource::Local(path.clone()),
                        duration_ms: Some(2000),
                    },
                    autoplay,
                    resume_ms: Some(1200),
                    request_id: 9,
                    stream_open: None,
                })
                .unwrap();
            assert!(matches!(
                evt_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                AudioEvent::Opened { .. }
            ));
            wait_for_state(&meta, playing_state);
            let generation = shared.active_generation.load(Ordering::Acquire);
            failure_tx.send("DAC disconnected".into()).unwrap();

            if default_available {
                let AudioEvent::OutputRecovered {
                    format,
                    analysis,
                    reason,
                } = wait(|event| matches!(event, AudioEvent::OutputRecovered { .. }))
                else {
                    unreachable!()
                };
                assert_eq!(format.device_name, "Default");
                assert_eq!(reason, "DAC disconnected");
                strongest_band(&mut AudioAnalyzer::new(analysis, format.sample_rate));
                assert_eq!(meta.lock().unwrap().state, playing_state);
                assert_eq!(shared.paused.load(Ordering::Acquire), !autoplay);
            } else {
                let AudioEvent::OutputUnavailable(reason) =
                    wait(|event| matches!(event, AudioEvent::OutputUnavailable(_)))
                else {
                    unreachable!()
                };
                assert!(reason.contains("no system output"));
                assert!(meta.lock().unwrap().output_format.is_none());
                assert_eq!(meta.lock().unwrap().state, TransportState::Paused);
                assert!(shared.paused.load(Ordering::Acquire));
                cmd_tx.send(AudioCommand::SetPaused(false)).unwrap();
                cmd_tx
                    .send(AudioCommand::SetDevice {
                        request_id: 10,
                        device_name: Some("USB DAC".into()),
                        mode: OutputMode::Shared,
                    })
                    .unwrap();
                wait(|event| matches!(event, AudioEvent::DeviceConfirmed { request_id: 10, .. }));
                assert_eq!(meta.lock().unwrap().state, TransportState::Paused);
                assert!(shared.paused.load(Ordering::Acquire));
                cmd_tx.send(AudioCommand::SetPaused(false)).unwrap();
                wait_for_state(&meta, TransportState::Playing);
            }
            assert_eq!(shared.position_ms.load(Ordering::Acquire), 1200);
            assert_eq!(shared.current_track_id.load(Ordering::Acquire), 7);
            assert!(shared.active_generation.load(Ordering::Acquire) > generation);
            cmd_tx.send(AudioCommand::Shutdown).unwrap();
            worker.join().unwrap();
        }

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn play_brings_a_lost_output_back_once_a_device_is_there_again() {
        let path = std::env::temp_dir().join(format!("music-cli-back-{}.wav", std::process::id()));
        std::fs::write(&path, wave_fixture()).unwrap();
        let (cmd_tx, cmd_rx) = bounded(8);
        let (evt_tx, evt_rx) = bounded(16);
        let (failure_tx, failure_rx) = bounded(1);
        let shared = Arc::new(OutputSharedState::new(0.0));
        let meta = Arc::new(std::sync::Mutex::new(SnapshotMeta::default()));
        let present = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut initial = simulated_output(None, OutputMode::Shared, &shared).unwrap();
        let ActiveOutput::Simulated(_, errors) = &mut initial.output else {
            unreachable!()
        };
        *errors = Some(failure_rx);
        let worker = std::thread::spawn({
            let (shared, meta, present) = (shared.clone(), meta.clone(), present.clone());
            move || {
                run_control_loop(
                    cmd_rx,
                    evt_tx,
                    initial.pcm,
                    initial.output,
                    shared,
                    meta,
                    move |device, mode, shared| {
                        if !present.load(Ordering::Acquire) {
                            return Err("no system output".into());
                        }
                        simulated_output(device, mode, shared)
                    },
                );
            }
        });
        cmd_tx
            .send(AudioCommand::Open {
                playable: Playable {
                    track_id: 7,
                    source: TrackSource::Local(path.clone()),
                    duration_ms: None,
                },
                autoplay: true,
                resume_ms: Some(1200),
                request_id: 9,
                stream_open: None,
            })
            .unwrap();
        wait_for_state(&meta, TransportState::Playing);
        failure_tx.send("headset gone".into()).unwrap();
        wait_for_state(&meta, TransportState::Paused);
        present.store(true, Ordering::Release);
        cmd_tx.send(AudioCommand::SetPaused(false)).unwrap();
        wait_for_state(&meta, TransportState::Playing);
        assert_eq!(shared.position_ms.load(Ordering::Acquire), 1200);
        assert!(
            evt_rx
                .try_iter()
                .any(|event| matches!(event, AudioEvent::OutputRecovered { .. }))
        );
        cmd_tx.send(AudioCommand::Shutdown).unwrap();
        worker.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_spotify_song_plays_through_the_engine_and_never_holds_it_up() {
        use crate::core::spotify::helper::Stream;
        use crate::core::spotify::tests::{fake_helper, song};
        let (cmd_tx, cmd_rx) = bounded(8);
        let (evt_tx, evt_rx) = bounded(16);
        let shared = Arc::new(OutputSharedState::new(0.0));
        let meta = Arc::new(std::sync::Mutex::new(SnapshotMeta::default()));
        let initial = simulated_output(None, OutputMode::Shared, &shared).unwrap();
        let worker = std::thread::spawn({
            let (shared, meta) = (shared.clone(), meta.clone());
            move || {
                let (pcm, output) = (initial.pcm, initial.output);
                run_control_loop(cmd_rx, evt_tx, pcm, output, shared, meta, simulated_output);
            }
        });
        let (link, _told) = fake_helper();
        let open = |name: &str, request_id| {
            link.interrupt();
            let playable = Playable::from(&song(name).to_meta(Stream::new(link.clone())));
            cmd_tx
                .send(AudioCommand::Open {
                    playable,
                    autoplay: true,
                    resume_ms: None,
                    request_id,
                    stream_open: None,
                })
                .unwrap();
        };
        let event = || evt_rx.recv_timeout(Duration::from_secs(5)).expect("an event");
        open("one", 1);
        assert!(matches!(event(), AudioEvent::Opened { request_id: 1 }));
        wait_for_state(&meta, TransportState::Playing);
        assert_eq!(meta.lock().unwrap().duration_ms, Some(3000));
        cmd_tx.send(AudioCommand::Seek { target_ms: 1500, request_id: 2 }).unwrap();
        assert!(matches!(event(), AudioEvent::SeekCompleted { request_id: 2, actual_ms: 1500 }));

        // a song that never starts gives way to the next one at once
        open("silent", 3);
        std::thread::sleep(Duration::from_millis(100));
        let since = Instant::now();
        open("two", 4);
        assert!(matches!(event(), AudioEvent::Opened { request_id: 4 }));
        assert!(since.elapsed() < Duration::from_secs(1), "{:?}", since.elapsed());

        open("refused", 5);
        assert!(matches!(
            event(),
            AudioEvent::SourceFailed { error: decode::DecodeError::Refused(_), request_id: 5, .. }
        ));
        // quitting does not wait for a song either
        open("silent", 6);
        std::thread::sleep(Duration::from_millis(100));
        link.interrupt();
        cmd_tx.send(AudioCommand::Shutdown).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn reconnect_seeks_range_vod_and_restarts_vod_without_range() {
        for seekable in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/fixture.wav", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    request.push_str(&line);
                }
                assert!(request.to_ascii_lowercase().contains("range: bytes=0-"));
                let body = wave_fixture();
                let status = if seekable {
                    "206 Partial Content"
                } else {
                    "200 OK"
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                )
                .unwrap();
                if seekable {
                    write!(
                        stream,
                        "Content-Range: bytes 0-{}/{}\r\n",
                        body.len() - 1,
                        body.len()
                    )
                    .unwrap();
                }
                stream.write_all(b"\r\n").unwrap();
                stream.write_all(&body).unwrap();
            });
            let playable = Playable {
                track_id: 1,
                source: TrackSource::HttpVod {
                    url,
                    ext: "wav".into(),
                    headers: Vec::new(),
                    cover_url: None,
                },
                duration_ms: Some(2000),
            };
            let format = OutputFormatInfo {
                device_name: "New output".into(),
                sample_rate: 48_000,
                channels: 1,
                mode: OutputMode::Shared,
            };
            let (mut decoder, position) = reconnect_track(&playable, &format, 1500).unwrap();
            assert_eq!(decoder.capabilities().seekable, seekable);
            assert_eq!(position, if seekable { 1500 } else { 0 });
            let DecodeStep::Block(block) = decoder.next_block(2) else {
                panic!("expected PCM after reconnect");
            };
            assert_eq!(block.start_ms, position);
            assert_eq!(block.samples[0].is_sign_positive(), seekable);
            server.join().unwrap();
        }
    }
}
