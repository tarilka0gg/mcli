use super::{CallbackState, OutputDsp, OutputSharedState, PcmBlock};
use crate::core::audio::BLOCK_FRAMES;
use crate::core::types::{OutputFormatInfo, OutputMode};
use crossbeam_channel::{Receiver, bounded};
use ringbuf::{HeapCons, HeapProd};
use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

const DEVICE_NAME: &str = "PulseAudio";
const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 2;

pub fn list_output_devices() -> Vec<String> {
    vec![DEVICE_NAME.into()]
}

pub struct SharedOutput {
    child: Child,
    writer: Option<JoinHandle<()>>,
    info: OutputFormatInfo,
    errors: Receiver<String>,
}

impl SharedOutput {
    pub fn open_by_name(
        name: Option<&str>,
        cons: HeapCons<PcmBlock>,
        analysis_prod: HeapProd<(f32, f32)>,
        shared: Arc<OutputSharedState>,
    ) -> Result<Self, String> {
        if let Some(name) = name.filter(|name| *name != DEVICE_NAME) {
            return Err(format!("Audio device '{name}' not found"));
        }

        let child = Command::new("pacat")
            .args([
                "--playback",
                "--raw",
                "--format=float32le",
                "--latency-msec=80",
            ])
            .arg(format!("--rate={SAMPLE_RATE}"))
            .arg(format!("--channels={CHANNELS}"))
            .args(["--client-name=music-cli", "--stream-name=music-cli"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| {
                format!("Could not start pacat: {error}. Install the pulseaudio package.")
            })?;
        let (error_tx, errors) = bounded(1);
        let mut output = Self {
            child,
            writer: None,
            info: OutputFormatInfo {
                device_name: DEVICE_NAME.into(),
                sample_rate: SAMPLE_RATE,
                channels: CHANNELS,
                mode: OutputMode::Shared,
            },
            errors,
        };
        let mut stdin = output
            .child
            .stdin
            .take()
            .ok_or("Could not open pacat stdin")?;
        let mut callback = CallbackState {
            cons,
            analysis_prod,
            shared,
            channels: usize::from(CHANNELS),
            in_channels: usize::from(CHANNELS),
            current_block: None,
            block_frame_idx: 0,
            dsp: OutputDsp::new(SAMPLE_RATE),
            was_starved: false,
        };
        output.writer = Some(
            thread::Builder::new()
                .name("pulse-output".into())
                .spawn(move || {
                    let mut samples = [0.0; BLOCK_FRAMES * CHANNELS as usize];
                    let mut bytes = [0; size_of::<f32>() * BLOCK_FRAMES * CHANNELS as usize];
                    loop {
                        callback.fill_f32(&mut samples);
                        for (slot, sample) in bytes.chunks_exact_mut(size_of::<f32>()).zip(samples)
                        {
                            slot.copy_from_slice(&sample.to_le_bytes());
                        }
                        if let Err(error) = stdin.write_all(&bytes) {
                            let _ = error_tx.try_send(format!(
                                "PulseAudio stream interrupted: {error}. Check pulseaudio --start."
                            ));
                            break;
                        }
                    }
                })
                .map_err(|error| format!("Could not start audio stream: {error}"))?,
        );
        Ok(output)
    }

    pub fn info(&self) -> &OutputFormatInfo {
        &self.info
    }

    pub(in crate::core::audio) fn take_failure(&self) -> Option<String> {
        self.errors.try_recv().ok()
    }

    /// The pacat pipe has no pause; it is always running.
    pub(in crate::core::audio) fn set_running(&self, _running: bool) {}

    pub(in crate::core::audio) fn is_running(&self) -> bool {
        true
    }
}

impl Drop for SharedOutput {
    fn drop(&mut self) {
        // Closing the child releases a writer blocked by a stalled sound server.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}
