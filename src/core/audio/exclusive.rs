use crate::core::audio::PcmBlock;
use crate::core::audio::eq::OutputDsp;
use crate::core::audio::shared::OutputSharedState;
use crate::core::types::{OutputFormatInfo, OutputMode};
use crossbeam_channel::{Receiver, bounded};
use ringbuf::traits::{Consumer, Producer};
use ringbuf::{HeapCons, HeapProd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat, initialize_mta};

struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        wasapi::deinitialize();
    }
}

pub struct ExclusiveOutput {
    stop_flag: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    info: OutputFormatInfo,
    errors: Receiver<String>,
}

impl ExclusiveOutput {
    pub fn open_by_name(
        name: Option<&str>,
        cons: HeapCons<PcmBlock>,
        analysis_prod: HeapProd<(f32, f32)>,
        shared: Arc<OutputSharedState>,
    ) -> Result<Self, String> {
        let target_name = name.map(|s| s.to_string());
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_bg = stop_flag.clone();
        let (init_tx, init_rx) = bounded::<Result<OutputFormatInfo, String>>(1);
        let (error_tx, errors) = bounded(1);

        let handle = std::thread::Builder::new()
            .name("wasapi-exclusive".into())
            .spawn(move || {
                if let Err(error) = initialize_mta().ok() {
                    let _ = init_tx.send(Err(format!("WASAPI COM: {error}")));
                    return;
                }
                let _com = ComApartment;

                let setup = (|| -> Result<_, String> {
                    let device = find_wasapi_device(target_name.as_deref())?;
                    let default_endpoint = if target_name.is_none() {
                        Some(
                            device
                                .get_id()
                                .map_err(|e| format!("WASAPI endpoint: {e}"))?,
                        )
                    } else {
                        None
                    };
                    let dev_name = device
                        .get_friendlyname()
                        .unwrap_or_else(|_| "WASAPI Exclusive".to_string());

                    let mut audio_client = device
                        .get_iaudioclient()
                        .map_err(|e| format!("WASAPI IAudioClient: {e}"))?;

                    let candidates = [
                        WaveFormat::new(32, 24, SampleType::Int, 48_000, 2, None),
                        WaveFormat::new(32, 32, SampleType::Float, 48_000, 2, None),
                        WaveFormat::new(16, 16, SampleType::Int, 48_000, 2, None),
                        WaveFormat::new(32, 24, SampleType::Int, 44_100, 2, None),
                        WaveFormat::new(16, 16, SampleType::Int, 44_100, 2, None),
                    ];

                    let mut chosen: Option<WaveFormat> = None;
                    for fmt in candidates {
                        if let Ok(supported) = audio_client.is_supported_exclusive_with_quirks(&fmt)
                        {
                            chosen = Some(supported);
                            break;
                        }
                    }
                    let wave_fmt = chosen.ok_or_else(|| {
                        "Device does not support WASAPI Exclusive (or is busy)".to_string()
                    })?;

                    let sample_rate = wave_fmt.get_samplespersec();
                    let channels = wave_fmt.get_nchannels();
                    let bits = wave_fmt.get_bitspersample();
                    let is_float = matches!(wave_fmt.get_subformat(), Ok(SampleType::Float));

                    let (def_time, min_time) = audio_client
                        .get_device_period()
                        .map_err(|e| format!("WASAPI period: {e}"))?;
                    let period = def_time.max(min_time);

                    let mode = StreamMode::EventsExclusive { period_hns: period };
                    audio_client
                        .initialize_client(&wave_fmt, Direction::Render, mode, None)
                        .map_err(|e| format!("Exclusive is busy or unavailable: {e}"))?;

                    let h_event = audio_client
                        .set_get_eventhandle()
                        .map_err(|e| format!("WASAPI event handle: {e}"))?;
                    let render_client = audio_client
                        .get_audiorenderclient()
                        .map_err(|e| format!("WASAPI render client: {e}"))?;
                    let buffer_frames = audio_client
                        .get_buffer_size()
                        .map_err(|e| format!("WASAPI buffer count: {e}"))?
                        as usize;

                    audio_client
                        .start_stream()
                        .map_err(|e| format!("WASAPI start_stream: {e}"))?;

                    let info = OutputFormatInfo {
                        device_name: dev_name,
                        sample_rate,
                        channels,
                        mode: OutputMode::Exclusive,
                    };

                    Ok((
                        info,
                        audio_client,
                        h_event,
                        render_client,
                        buffer_frames,
                        sample_rate,
                        channels,
                        bits,
                        is_float,
                        default_endpoint,
                    ))
                })();

                let (
                    info,
                    audio_client,
                    h_event,
                    render_client,
                    buffer_frames,
                    sample_rate,
                    channels,
                    bits,
                    is_float,
                    default_endpoint,
                ) = match setup {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };

                let _ = init_tx.send(Ok(info));

                let mut cons = cons;
                let mut analysis_prod = analysis_prod;
                let mut current_block: Option<PcmBlock> = None;
                let mut block_idx = 0usize;
                let mut dsp = OutputDsp::new(sample_rate);
                let frame_bytes = (bits as usize / 8) * channels as usize;
                let mut raw_buf = vec![0u8; buffer_frames * frame_bytes];
                let mut last_default_check = Instant::now();
                let mut last_render = Instant::now();

                while !stop_bg.load(Ordering::Relaxed) {
                    if let Some(endpoint) = &default_endpoint
                        && last_default_check.elapsed() >= Duration::from_secs(1)
                    {
                        last_default_check = Instant::now();
                        match find_wasapi_device(None)
                            .and_then(|device| device.get_id().map_err(|e| e.to_string()))
                        {
                            Ok(current) if current == *endpoint => {}
                            Ok(_) => {
                                let _ = error_tx.try_send("System audio output changed".into());
                                break;
                            }
                            Err(error) => {
                                let _ = error_tx.try_send(error);
                                break;
                            }
                        }
                    }
                    if let Err(error) = h_event.wait_for_event(100) {
                        if matches!(error, wasapi::WasapiError::EventTimeout)
                            && last_render.elapsed() < Duration::from_secs(1)
                        {
                            continue;
                        }
                        let _ = error_tx.try_send(format!("WASAPI Exclusive: {error}"));
                        break;
                    }
                    if stop_bg.load(Ordering::Relaxed) {
                        break;
                    }
                    raw_buf.fill(0);
                    for f in 0..buffer_frames {
                        let (l, r) = pull_stereo_frame(
                            &mut cons,
                            &mut analysis_prod,
                            &shared,
                            &mut current_block,
                            &mut block_idx,
                            &mut dsp,
                        );
                        let off = f * frame_bytes;
                        if is_float && bits == 32 {
                            raw_buf[off..off + 4].copy_from_slice(&l.to_le_bytes());
                            if channels >= 2 {
                                raw_buf[off + 4..off + 8].copy_from_slice(&r.to_le_bytes());
                            }
                        } else if bits == 32 {
                            let li =
                                ((l * 8_388_607.0).clamp(-8_388_608.0, 8_388_607.0) as i32) << 8;
                            let ri =
                                ((r * 8_388_607.0).clamp(-8_388_608.0, 8_388_607.0) as i32) << 8;
                            raw_buf[off..off + 4].copy_from_slice(&li.to_le_bytes());
                            if channels >= 2 {
                                raw_buf[off + 4..off + 8].copy_from_slice(&ri.to_le_bytes());
                            }
                        } else if bits == 16 {
                            let li = (l * i16::MAX as f32).clamp(i16::MIN as f32, i16::MAX as f32)
                                as i16;
                            let ri = (r * i16::MAX as f32).clamp(i16::MIN as f32, i16::MAX as f32)
                                as i16;
                            raw_buf[off..off + 2].copy_from_slice(&li.to_le_bytes());
                            if channels >= 2 {
                                raw_buf[off + 2..off + 4].copy_from_slice(&ri.to_le_bytes());
                            }
                        }
                    }
                    if let Err(error) = render_client.write_to_device(&raw_buf, None) {
                        let _ = error_tx.try_send(format!("WASAPI Exclusive: {error}"));
                        break;
                    }
                    last_render = Instant::now();
                }

                let _ = audio_client.stop_stream();
            })
            .map_err(|e| format!("Could not start WASAPI Exclusive stream: {e}"))?;

        match init_rx.recv() {
            Ok(Ok(info)) => Ok(Self {
                stop_flag,
                handle: Some(handle),
                info,
                errors,
            }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                let _ = handle.join();
                Err("WASAPI Exclusive stream ended unexpectedly".to_string())
            }
        }
    }

    pub fn info(&self) -> &OutputFormatInfo {
        &self.info
    }

    pub(super) fn take_failure(&self) -> Option<String> {
        self.errors.try_recv().ok()
    }
}

impl Drop for ExclusiveOutput {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn find_wasapi_device(name: Option<&str>) -> Result<wasapi::Device, String> {
    let enumerator = DeviceEnumerator::new().map_err(|e| format!("WASAPI enumerator: {e}"))?;
    if let Some(target) = name {
        let collection = enumerator
            .get_device_collection(Direction::Render)
            .map_err(|error| format!("WASAPI: {error}"))?;
        let count = collection
            .get_nbr_devices()
            .map_err(|error| format!("WASAPI: {error}"))?;
        return (0..count)
            .filter_map(|index| collection.get_device_at_index(index).ok())
            .find(|dev| dev.get_friendlyname().ok().as_deref() == Some(target))
            .ok_or_else(|| format!("Audio device '{target}' not found"));
    }
    enumerator
        .get_default_device(Direction::Render)
        .map_err(|e| format!("WASAPI default device: {e}"))
}

#[inline]
fn pull_stereo_frame(
    cons: &mut HeapCons<PcmBlock>,
    analysis_prod: &mut HeapProd<(f32, f32)>,
    shared: &OutputSharedState,
    current_block: &mut Option<PcmBlock>,
    block_idx: &mut usize,
    dsp: &mut OutputDsp,
) -> (f32, f32) {
    let active_gen = shared.active_generation.load(Ordering::Acquire);
    let paused = shared.paused.load(Ordering::Acquire);
    let target_gain = if paused { 0.0 } else { shared.target_gain() };

    if dsp.ramp_to(target_gain) && paused {
        return (0.0, 0.0);
    }

    loop {
        if let Some(b) = current_block.as_ref() {
            if b.generation != active_gen || *block_idx >= b.valid_frames {
                *current_block = None;
                *block_idx = 0;
            } else {
                break;
            }
        }
        match cons.try_pop() {
            Some(b) => {
                if b.generation != active_gen || !shared.accept_block(&b) {
                    continue;
                }
                if b.is_track_end {
                    shared
                        .ended_generation
                        .store(b.generation, Ordering::Release);
                    return (0.0, 0.0);
                }
                shared.current_track_id.store(b.track_id, Ordering::Relaxed);
                shared.position_ms.store(b.start_ms, Ordering::Relaxed);
                *current_block = Some(b);
                *block_idx = 0;
                break;
            }
            None => {
                if !paused {
                    shared.underruns.fetch_add(1, Ordering::Relaxed);
                }
                return (0.0, 0.0);
            }
        }
    }

    if let Some(b) = current_block.as_ref() {
        let idx = *block_idx * 2;
        let (l, r) = (b.samples[idx], b.samples[idx + 1]);
        *block_idx += 1;
        let _ = analysis_prod.try_push((l, r));
        dsp.process(
            (l, r),
            shared.eq_gains.load(Ordering::Relaxed),
            b.generation,
            b.track_id,
        )
    } else {
        (0.0, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::audio::BLOCK_FRAMES;
    use crate::core::fft::{AudioAnalyzer, FFT_SIZE};
    use ringbuf::{HeapRb, traits::Split};

    #[test]
    fn exclusive_output_taps_pcm_before_gain() {
        let (mut output, mut cons) = HeapRb::new(FFT_SIZE / BLOCK_FRAMES).split();
        let (mut analysis, reader) = HeapRb::new(FFT_SIZE).split();
        let shared = OutputSharedState::new(0.1);
        shared.paused.store(false, Ordering::Release);
        for start in (0..FFT_SIZE).step_by(BLOCK_FRAMES) {
            let mut block = PcmBlock {
                valid_frames: BLOCK_FRAMES,
                ..PcmBlock::default()
            };
            for (index, stereo) in block.samples.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let phase = (start + index) as f32 * std::f32::consts::TAU / 48.0;
                let sample = 0.02 * phase.sin();
                stereo.copy_from_slice(&[sample, sample]);
            }
            assert!(output.try_push(block).is_ok());
        }
        let (mut block, mut index) = (None, 0);
        let mut dsp = OutputDsp::new(48_000);
        let mut loudest: f32 = 0.0;
        for _ in 0..FFT_SIZE {
            let (left, _) = pull_stereo_frame(
                &mut cons,
                &mut analysis,
                &shared,
                &mut block,
                &mut index,
                &mut dsp,
            );
            loudest = loudest.max(left.abs());
        }
        assert!(loudest > 0.0 && loudest < 0.001);
        let mut analyzer = AudioAnalyzer::new(reader, 48_000);
        assert!(
            analyzer
                .update(0.05, true)
                .bands
                .iter()
                .any(|level| *level > 0.1)
        );
    }
}
