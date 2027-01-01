use crate::core::audio::{BLOCK_FRAMES, MAX_CHANNELS, PcmBlock};
use crate::core::spotify::helper::{SongReader, StreamError};
use crate::core::stream::http_source::{HttpAudioError, HttpOpenOptions, RangeMediaSource};
use crate::core::types::{Playable, SourceCapabilities, TrackId, TrackSource};
use audioadapter_buffers::direct::SequentialSliceOfVecs;
use rubato::{Fft, FixedSync, Resampler};
use std::collections::VecDeque;
use std::fs::File;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::common::Tier;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Time;
use symphonia_opus::OpusDecoder;

#[cfg(test)]
mod flac_tests;

#[derive(Debug)]
pub enum DecodeError {
    Http(HttpAudioError),
    Format(String),
    /// The whole service: the next song would fail in the same way.
    Refused(String),
    Other(String),
}

impl From<StreamError> for DecodeError {
    fn from(error: StreamError) -> Self {
        match error {
            StreamError::Interrupted => Self::Http(HttpAudioError::Cancelled),
            StreamError::Stopped(message) => Self::Refused(message),
            StreamError::Unavailable => Self::Format(error.to_string()),
        }
    }
}

impl DecodeError {
    fn from_symphonia(error: SymError, describe: impl FnOnce(SymError) -> String) -> Self {
        if let SymError::IoError(io) = &error
            && let Some(error) = HttpAudioError::from_io(io)
        {
            return Self::Http(error);
        }
        if let SymError::IoError(io) = &error
            && let Some(error) = StreamError::from_io(io)
        {
            return error.into();
        }
        Self::Format(describe(error))
    }
}

impl From<String> for DecodeError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(error) => error.fmt(f),
            Self::Format(message) | Self::Refused(message) | Self::Other(message) => {
                f.write_str(message)
            }
        }
    }
}

pub enum DecodeStep {
    Block(PcmBlock),
    Eof,
    Error(DecodeError),
}

pub struct TrackDecoder {
    track_id: TrackId,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    sym_track_id: u32,
    src_rate: u32,
    out_rate: u32,
    out_channels: usize,
    duration_ms: Option<u64>,
    seekable: bool,
    native_flac: bool,
    /// Opened again for some seeks: a file, or an address that has parts.
    source: Option<TrackSource>,
    skip_input_frames: usize,

    // Scratch buffer for interleaved f32 samples from decoded packets
    decode_scratch: Vec<f32>,
    // Interleaved f32 buffer in source sample rate (already downmixed/upmixed to out_channels)
    src_queue: VecDeque<f32>,
    // Interleaved f32 buffer in output sample rate ready to emit in BLOCK_FRAMES chunks
    out_queue: VecDeque<f32>,

    resampler: Option<Fft<f32>>,
    resampler_in_chunk: usize,
    /// Output frames still to drop: the resampler's delay, after a start or seek
    resampler_skip: usize,
    /// Real input frames fed and output frames kept since then (for the end)
    resampled_in: u64,
    resampled_out: u64,
    resampler_in_buf: Vec<Vec<f32>>,
    resampler_out_buf: Vec<Vec<f32>>,

    emitted_out_frames: u64,
    base_ms: u64,
    eof_reached: bool,
}

fn build_codec_registry() -> CodecRegistry {
    let mut reg = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut reg);
    reg.register_audio_decoder_at_tier::<OpusDecoder>(Tier::Fallback);
    reg
}

fn probe_audio(
    hint: &Hint,
    source: Box<dyn MediaSource>,
) -> Result<Box<dyn FormatReader>, SymError> {
    symphonia::default::get_probe().probe(
        hint,
        MediaSourceStream::new(source, Default::default()),
        FormatOptions::default(),
        MetadataOptions::default(),
    )
}

/// A file or a stream, whether it can be seeked in, and its name's ending.
fn open_source(
    source: &TrackSource,
    options: Option<&HttpOpenOptions>,
) -> Result<(Box<dyn MediaSource>, bool, String), DecodeError> {
    match source {
        TrackSource::Local(path) => {
            let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("AUDIO");
            Ok((Box::new(file), true, ext.to_owned()))
        }
        TrackSource::HttpVod { url, ext, headers, .. } => {
            let source = RangeMediaSource::open(url.clone(), headers.clone(), options);
            let source = source.map_err(|error| {
                DecodeError::Http(HttpAudioError::from_io(&error).unwrap_or(HttpAudioError::Network))
            })?;
            let seekable = source.is_seekable();
            Ok((Box::new(source), seekable, ext.clone()))
        }
        TrackSource::Spotify { .. } => Err(DecodeError::Other("Not a file or stream".into())),
    }
}

impl TrackDecoder {
    pub fn open(
        playable: &Playable,
        out_rate: u32,
        out_channels: u16,
    ) -> Result<Self, DecodeError> {
        Self::open_with_options(playable, out_rate, out_channels, None)
    }

    pub fn open_with_options(
        playable: &Playable,
        out_rate: u32,
        out_channels: u16,
        stream_open: Option<&HttpOpenOptions>,
    ) -> Result<Self, DecodeError> {
        let mut hint = Hint::new();
        if let TrackSource::Spotify { uri, stream, .. } = &playable.source {
            let reader = SongReader::open(uri, stream)?;
            return Self::with_format(playable, Box::new(reader), true, out_rate, out_channels);
        }
        let (media_src, seekable, ext) = open_source(&playable.source, stream_open)?;
        if !ext.is_empty() {
            hint.with_extension(&ext);
        }
        let codec_fallback = ext.to_ascii_uppercase();

        let format = probe_audio(&hint, media_src)
            .map_err(|error| DecodeError::from_symphonia(error, |e| {
                if !seekable && matches!(codec_fallback.as_str(), "M4A" | "MP4") {
                    format!("This file ({codec_fallback}) needs seeking. The server does not support HTTP Range: {e}")
                } else {
                    format!("Unsupported format: {e}")
                }
            }))?;
        Self::with_format(playable, format, seekable, out_rate, out_channels)
    }

    fn with_format(
        playable: &Playable,
        format: Box<dyn FormatReader>,
        seekable: bool,
        out_rate: u32,
        out_channels: u16,
    ) -> Result<Self, DecodeError> {
        let track = format
            .default_track(TrackType::Audio)
            .or_else(|| {
                format
                    .tracks()
                    .iter()
                    .find(|t| t.codec_params.as_ref().and_then(|p| p.audio()).is_some())
            })
            .ok_or_else(|| DecodeError::Format("Audio track not found".into()))?;

        let sym_track_id = track.id;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| DecodeError::Format("No codec audio parameters".into()))?
            .clone();

        let src_rate = params.sample_rate.unwrap_or(44_100);
        // A broken header can claim any rate; the resampler sizes its
        // buffers by it (gigabytes for a damaged WAV), and 0 divides by zero.
        if !(1_000..=768_000).contains(&src_rate) {
            return Err(DecodeError::Format(format!(
                "Broken file: impossible sample rate {src_rate} Hz"
            )));
        }
        let duration_ms = track
            .num_frames
            .map(|n| (n as u128 * 1000 / src_rate as u128) as u64)
            .or(playable.duration_ms);

        let registry = build_codec_registry();
        let decoder = registry
            .make_audio_decoder(&params, &AudioDecoderOptions::default())
            .map_err(|e| DecodeError::Format(format!("Could not create decoder: {e}")))?;

        let out_ch = (out_channels as usize).clamp(1, MAX_CHANNELS);

        let (resampler, resampler_in_chunk, resampler_in_buf, resampler_out_buf) = if src_rate
            != out_rate
        {
            // A fixed ratio: the FFT resampler, a few times cheaper than an
            // interpolated sinc for every output sample (which only a
            // changing ratio needs), and as clean.
            let r = Fft::<f32>::new(src_rate as usize, out_rate as usize, 1024, 1, out_ch, FixedSync::Input)
                .map_err(|e| format!("Resampler creation error: {e}"))?;
            let chunk = r.input_frames_next();
            let in_b = vec![vec![0.0f32; chunk]; out_ch];
            let out_frames_max = r.output_frames_max();
            let out_b = vec![vec![0.0f32; out_frames_max]; out_ch];
            (Some(r), chunk, in_b, out_b)
        } else {
            (None, 0, Vec::new(), Vec::new())
        };

        let native_flac = format.format_info().short_name == "flac";
        let source = match &playable.source {
            TrackSource::Spotify { .. } => None,
            source => Some(source.clone()).filter(|_| seekable),
        };
        Ok(Self {
            track_id: playable.track_id,
            format,
            decoder,
            sym_track_id,
            src_rate,
            out_rate,
            out_channels: out_ch,
            duration_ms,
            seekable,
            native_flac,
            source,
            skip_input_frames: 0,
            decode_scratch: Vec::with_capacity(8192),
            src_queue: VecDeque::with_capacity(8192),
            out_queue: VecDeque::with_capacity(8192),
            resampler_skip: resampler.as_ref().map_or(0, |r| r.output_delay()),
            resampler,
            resampler_in_chunk,
            resampled_in: 0,
            resampled_out: 0,
            resampler_in_buf,
            resampler_out_buf,
            emitted_out_frames: 0,
            base_ms: 0,
            eof_reached: false,
        })
    }

    pub fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities {
            seekable: self.seekable,
            duration_ms: self.duration_ms,
        }
    }

    pub fn seek_ms(&mut self, target_ms: u64) -> Result<u64, DecodeError> {
        let clamped_ms = match self.duration_ms {
            Some(dur) => target_ms.min(dur.saturating_sub(if self.native_flac { 1 } else { 50 })),
            None => target_ms,
        };
        let secs = (clamped_ms / 1000) as i64;
        let nanos = ((clamped_ms % 1000) * 1_000_000) as u32;
        let target_time = Time::try_new(secs, nanos)
            .ok_or_else(|| "Invalid seek position".to_string())?;
        // Symphonia 0.6.1 can retain the previous FLAC frame header when a seek
        // lands on a frame boundary, and its MP4 reader cannot seek once it
        // has read the last packet (the last half second of an m4a, as heard).
        // Those start over with a fresh parser.
        let mut fresh_format = if let Some(source) = &self.source
            && (self.native_flac || self.eof_reached)
        {
            let (file, _, ext) = open_source(source, None)?;
            let mut hint = Hint::new();
            if !ext.is_empty() {
                hint.with_extension(&ext);
            }
            let format = probe_audio(&hint, file);
            Some(format.map_err(|error| DecodeError::from_symphonia(error, |e| format!("Seek error: {e}")))?)
        } else {
            None
        };
        let seeked = fresh_format
            .as_mut()
            .unwrap_or(&mut self.format)
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time: target_time,
                    track_id: Some(self.sym_track_id),
                },
            )
            .map_err(|e| DecodeError::from_symphonia(e, |e| format!("Seek error: {e}")))?;
        if let Some(format) = fresh_format {
            self.format = format;
        }

        self.decoder.reset();
        self.src_queue.clear();
        self.out_queue.clear();
        if let Some(r) = self.resampler.as_mut() {
            r.reset();
            self.resampler_skip = r.output_delay();
        }
        self.resampled_in = 0;
        self.resampled_out = 0;
        self.eof_reached = false;
        self.emitted_out_frames = 0;
        self.base_ms = clamped_ms;
        if self.native_flac {
            // Native FLAC seeks to the start of the packet that covers the requested sample.
            let actual = seeked.actual_ts.get();
            let required = seeked.required_ts.get();
            self.skip_input_frames = required.saturating_sub(actual).max(0) as usize;
            if actual > required {
                self.base_ms = (actual as u128 * 1000 / self.src_rate as u128) as u64;
            }
        }
        Ok(self.base_ms)
    }

    pub fn next_block(&mut self, generation: u64) -> DecodeStep {
        let needed_samples = BLOCK_FRAMES * self.out_channels;

        while self.out_queue.len() < needed_samples && !self.eof_reached {
            match self.decode_one_packet() {
                Ok(true) => {}
                Ok(false) => {
                    self.eof_reached = true;
                    self.flush_resampler();
                    break;
                }
                Err(e) => return DecodeStep::Error(e),
            }
            self.pump_resampler();
        }

        if self.out_queue.is_empty() {
            return DecodeStep::Eof;
        }

        let take_samples = self.out_queue.len().min(needed_samples);
        let valid_frames = take_samples / self.out_channels;
        if valid_frames == 0 {
            return DecodeStep::Eof;
        }

        let start_ms =
            self.base_ms + (self.emitted_out_frames as u128 * 1000 / self.out_rate as u128) as u64;
        self.emitted_out_frames += valid_frames as u64;

        let mut block = PcmBlock {
            generation,
            track_id: self.track_id,
            start_ms,
            valid_frames,
            is_track_end: false,
            transition: None,
            samples: [0.0; BLOCK_FRAMES * MAX_CHANNELS],
        };

        for i in 0..(valid_frames * self.out_channels) {
            block.samples[i] = self.out_queue.pop_front().unwrap_or(0.0);
        }

        DecodeStep::Block(block)
    }

    fn decode_one_packet(&mut self) -> Result<bool, DecodeError> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(false),
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(false);
                }
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => {
                    return Err(DecodeError::from_symphonia(e, |e| {
                        format!("Packet read error: {e}")
                    }));
                }
            };

            if packet.track_id != self.sym_track_id {
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymError::DecodeError(_)) => continue,
                Err(e) => return Err(DecodeError::Format(format!("Decode error: {e}"))),
            };

            let spec = decoded.spec();
            let in_ch = spec.channels().count();
            let frames = decoded.frames();
            if frames == 0 || in_ch == 0 {
                continue;
            }

            let total = frames * in_ch;
            if self.decode_scratch.len() < total {
                self.decode_scratch.resize(total, 0.0);
            }
            decoded.copy_to_slice_interleaved(&mut self.decode_scratch[..total]);

            let target = if self.resampler.is_some() {
                &mut self.src_queue
            } else {
                &mut self.out_queue
            };

            let skip = self.skip_input_frames.min(frames);
            self.skip_input_frames -= skip;
            for f in skip..frames {
                let base = f * in_ch;
                if self.out_channels == 2 {
                    match in_ch {
                        1 => {
                            let s = self.decode_scratch[base];
                            target.push_back(s);
                            target.push_back(s);
                        }
                        2 => {
                            target.push_back(self.decode_scratch[base]);
                            target.push_back(self.decode_scratch[base + 1]);
                        }
                        _ => {
                            target.push_back(self.decode_scratch[base]);
                            target.push_back(self.decode_scratch[base + 1]);
                        }
                    }
                } else {
                    let mut sum = 0.0f32;
                    for c in 0..in_ch {
                        sum += self.decode_scratch[base + c];
                    }
                    target.push_back(sum / in_ch as f32);
                }
            }

            return Ok(true);
        }
    }

    fn pump_resampler(&mut self) {
        let chunk = self.resampler_in_chunk;
        let ch = self.out_channels;
        while self.resampler.is_some() && self.src_queue.len() >= chunk * ch {
            for f in 0..chunk {
                for c in 0..ch {
                    self.resampler_in_buf[c][f] = self.src_queue.pop_front().unwrap_or(0.0);
                }
            }
            self.resampled_in += chunk as u64;
            self.resample_chunk(usize::MAX);
        }
    }

    /// Runs the input buffer through the resampler and queues what comes
    /// out, past the delay, up to `limit` frames.
    fn resample_chunk(&mut self, limit: usize) {
        let Some(resampler) = self.resampler.as_mut() else {
            return;
        };
        let (ch, chunk) = (self.out_channels, self.resampler_in_chunk);
        let max = resampler.output_frames_max();
        let (Ok(in_adapter), Ok(mut out_adapter)) = (
            SequentialSliceOfVecs::new(&self.resampler_in_buf, ch, chunk),
            SequentialSliceOfVecs::new_mut(&mut self.resampler_out_buf, ch, max),
        ) else {
            return;
        };
        let Ok((_, out_frames)) = resampler.process_into_buffer(&in_adapter, &mut out_adapter, None)
        else {
            return;
        };
        let skip = self.resampler_skip.min(out_frames);
        self.resampler_skip -= skip;
        let keep = (out_frames - skip).min(limit);
        for f in skip..skip + keep {
            for c in 0..ch {
                self.out_queue.push_back(self.resampler_out_buf[c][f]);
            }
        }
        self.resampled_out += keep as u64;
    }

    /// At the end: the last input frames, then silence until all of the
    /// real input has come out of the resampler's delay.
    fn flush_resampler(&mut self) {
        if self.resampler.is_none() {
            return;
        }
        let ch = self.out_channels;
        let rem = (self.src_queue.len() / ch).min(self.resampler_in_chunk);
        for c in 0..ch {
            self.resampler_in_buf[c].fill(0.0);
        }
        for f in 0..rem {
            for c in 0..ch {
                self.resampler_in_buf[c][f] = self.src_queue.pop_front().unwrap_or(0.0);
            }
        }
        self.src_queue.clear();
        self.resampled_in += rem as u64;
        let want = (self.resampled_in as u128 * self.out_rate as u128).div_ceil(self.src_rate as u128) as u64;
        for round in 0..16 {
            if self.resampled_out >= want {
                break;
            }
            if round == 1 {
                for c in 0..ch {
                    self.resampler_in_buf[c].fill(0.0);
                }
            }
            self.resample_chunk((want - self.resampled_out) as usize);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::library::{inspect_file, is_supported_audio};
    use std::collections::HashMap;

    #[test]
    fn decode_and_seek_real_library_tracks() {
        let Some(root) = std::env::var_os("MUSIC_CLI_TEST_LIBRARY") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        assert!(root.is_dir(), "Missing test library at {}", root.display());
        let cache = HashMap::new();
        let mut tested = 0usize;
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if is_supported_audio(&path) {
                    let meta = inspect_file(&path, &cache).expect("inspect_file should succeed");
                    let playable = Playable::from(&meta);
                    // Test with 48 kHz output (exercises resampler on 44.1 / 96 kHz tracks too)
                    let mut dec = TrackDecoder::open(&playable, 48_000, 2)
                        .expect("TrackDecoder::open should succeed");
                    let mut frames = 0usize;
                    for _ in 0..8 {
                        match dec.next_block(1) {
                            DecodeStep::Block(b) => frames += b.valid_frames,
                            DecodeStep::Eof => break,
                            DecodeStep::Error(e) => {
                                panic!("Decode error on {}: {e}", path.display())
                            }
                        }
                    }
                    assert!(
                        frames > 0,
                        "Expected decoded PCM frames for {}",
                        path.display()
                    );
                    let actual = dec.seek_ms(10_000).expect("seek_ms should succeed");
                    assert!(actual <= meta.duration_ms.unwrap_or(u64::MAX));
                    match dec.next_block(2) {
                        DecodeStep::Block(b) => assert!(b.valid_frames > 0),
                        DecodeStep::Eof => {}
                        DecodeStep::Error(e) => panic!("Post-seek decode error: {e}"),
                    }
                    tested += 1;
                    if tested >= 3 {
                        return;
                    }
                }
            }
        }
        assert!(tested > 0, "No supported tracks in MUSIC_CLI_TEST_LIBRARY");
    }

    /// 44.1 kHz in, 48 kHz out: 0.5 s of silence, then a 1 kHz tone to 1.0 s.
    /// The tone starts where it should (no delay from the resampler), the end
    /// is all there, and the tone itself is clean.
    #[test]
    fn resampling_keeps_time_and_tone() {
        let (rate, frames) = (44_100u32, 44_100usize);
        let size = (frames * 4) as u32;
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + size).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * 4).to_le_bytes());
        wav.extend(4u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(size.to_le_bytes());
        let tone = |t: f64| if t < 0.5 { 0.0 } else { (2.0 * std::f64::consts::PI * 1000.0 * (t - 0.5)).sin() * 0.5 };
        for f in 0..frames {
            let v = (tone(f as f64 / f64::from(rate)) * 32767.0).round() as i16;
            wav.extend(v.to_le_bytes());
            wav.extend(v.to_le_bytes());
        }
        let path = std::env::temp_dir().join(format!("music-cli-resample-{}.wav", std::process::id()));
        std::fs::write(&path, wav).unwrap();
        let playable = Playable { track_id: 1, source: TrackSource::Local(path.clone()), duration_ms: Some(1000) };
        let mut decoder = TrackDecoder::open(&playable, 48_000, 2).unwrap();
        let mut out = Vec::new();
        loop {
            match decoder.next_block(1) {
                DecodeStep::Block(b) => out.extend_from_slice(&b.samples[..b.valid_frames * 2]),
                DecodeStep::Eof => break,
                DecodeStep::Error(e) => panic!("{e}"),
            }
        }
        let _ = std::fs::remove_file(&path);
        let left: Vec<f64> = out.iter().step_by(2).map(|&s| f64::from(s)).collect();
        assert!((left.len() as i64 - 48_000).abs() <= 2, "{} frames out", left.len());
        let start = left.iter().position(|s| s.abs() > 0.05).unwrap();
        assert!((start as i64 - 24_001).abs() <= 3, "tone starts at frame {start}");
        // steady part, away from both edges: against the ideal tone
        // the steady part, away from both edges, against the ideal tone at
        // the best alignment within a sample (the FFT resampler's filter
        // centre falls between output samples: ~0.5 of one, 11 us)
        let fit = |d: f64| {
            let (mut err, mut sig) = (0.0, 0.0);
            for (i, &s) in left.iter().enumerate().take(47_000).skip(26_000) {
                let want = tone((i as f64 + d) / 48_000.0);
                err += (s - want).powi(2);
                sig += want * want;
            }
            10.0 * (sig / err).log10()
        };
        let snr = (-64..=64).map(|k| fit(f64::from(k) / 64.0)).fold(f64::MIN, f64::max);
        assert!(snr > 60.0, "tone vs ideal: {snr:.1} dB");
        // the last of the tone is not cut off
        let tail = left[47_500..47_990].iter().fold(0.0f64, |m, s| m.max(s.abs()));
        assert!(tail > 0.4, "end of the tone missing: peak {tail}");
    }
}

#[cfg(test)]
#[test]
fn a_broken_sample_rate_is_refused_before_anything_is_sized_by_it() {
    let dir = std::env::temp_dir().join(format!("mc-rate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for rate in [0u32, 999, 2_080_418_884, u32::MAX] {
        let mut wav = b"RIFF\x2c\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        wav.extend(rate.to_le_bytes());
        wav.extend(16_000u32.to_le_bytes());
        wav.extend(b"\x02\0\x10\0data\x08\0\0\0\0\0\0\0\0\0\0\0");
        let path = dir.join(format!("{rate}.wav"));
        std::fs::write(&path, wav).unwrap();
        let playable = Playable {
            track_id: 1,
            source: TrackSource::Local(path),
            duration_ms: None,
        };
        assert!(TrackDecoder::open(&playable, 48_000, 2).is_err(), "{rate}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Seeking back from the last moments of an m4a (the decoder has read the
/// whole file by then, the listener is half a second behind).
#[cfg(test)]
#[test]
fn an_m4a_read_to_its_end_can_still_seek() {
    let dir = std::env::temp_dir().join(format!("mc-m4a-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tone.m4a");
    let made = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=duration=2", "-c:a", "aac"])
        .arg(&path)
        .status()
        .is_ok_and(|status| status.success());
    if !made {
        eprintln!("ffmpeg missing, skipping");
        return;
    }
    let playable = Playable {
        track_id: 1,
        source: TrackSource::Local(path),
        duration_ms: None,
    };
    let mut decoder = TrackDecoder::open(&playable, 48_000, 2).unwrap();
    while matches!(decoder.next_block(1), DecodeStep::Block(_)) {}
    assert_eq!(decoder.seek_ms(1000).unwrap(), 1000);
    let mut frames = 0;
    loop {
        match decoder.next_block(1) {
            DecodeStep::Block(block) => frames += block.valid_frames,
            DecodeStep::Eof => break,
            DecodeStep::Error(error) => panic!("{error}"),
        }
    }
    assert!((45_000..52_000).contains(&frames), "{frames}");
    std::fs::remove_dir_all(&dir).unwrap();
}
