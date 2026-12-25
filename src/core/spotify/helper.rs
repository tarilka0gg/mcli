//! The helper program that plays Spotify songs (`spotify-helper/`), seen from
//! mcli: a source of sound for the decoder, like a file.

// The helper's own file; its other parts are only used there.
#[path = "../../../spotify-helper/src/protocol.rs"]
#[allow(dead_code)]
pub(crate) mod protocol;

use protocol::{Command, Event, FRAME_BYTES, RATE, Reason};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use symphonia::core::audio::layouts::CHANNEL_LAYOUT_STEREO;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::codecs::audio::well_known::CODEC_ID_PCM_F32LE;
use symphonia::core::errors::{Error as SymError, Result as SymResult};
use symphonia::core::formats::{
    FORMAT_ID_NULL, FormatInfo, FormatReader, MediaInfo, SeekMode, SeekTo, SeekedTo, Track,
};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{Metadata, MetadataLog};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration as Ticks, Timestamp};

pub const PROGRAM: &str = if cfg!(windows) {
    "mcli-spotify.exe"
} else {
    "mcli-spotify"
};
/// Sound held here, on top of what the helper has downloaded: 2 seconds.
const HELD_BYTES: usize = 2 * RATE as usize * FRAME_BYTES;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(35);
/// Longer than the helper's own pauses when Spotify says "too many".
const OPEN_TIMEOUT: Duration = Duration::from_secs(45);
const SOUND_TIMEOUT: Duration = Duration::from_secs(20);

pub struct Login {
    pub token: String,
    pub client_id: String,
    pub device_id: String,
}

/// Why there is no sound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamError {
    /// Only this song; another one may play.
    Unavailable,
    /// The account, the helper or the network: the next song would fail too.
    Stopped(String),
    /// Another song was asked for meanwhile.
    Interrupted,
}

impl std::fmt::Display for StreamError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => {
                out.write_str("Spotify: this song cannot be played in your country")
            }
            Self::Stopped(message) => out.write_str(message),
            Self::Interrupted => out.write_str("Interrupted"),
        }
    }
}

impl std::error::Error for StreamError {}

impl StreamError {
    pub fn from_io(error: &io::Error) -> Option<Self> {
        error.get_ref()?.downcast_ref::<Self>().cloned()
    }
}

impl From<StreamError> for SymError {
    fn from(error: StreamError) -> Self {
        Self::IoError(io::Error::other(error))
    }
}

#[derive(Default)]
struct State {
    ready: bool,
    /// Why the helper is gone.
    closed: Option<String>,
    /// The song or position asked for last; anything else is dropped.
    epoch: u32,
    waiting: VecDeque<Event>,
    held: usize,
    /// Counts the songs asked for. A reader for an earlier one stops waiting.
    ticket: u64,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Takes in what the helper sends; waits while enough is held.
    fn take(&self, event: Event) {
        let mut state = self.lock();
        let (epoch, size) = match &event {
            Event::Ready => {
                state.ready = true;
                self.changed.notify_all();
                return;
            }
            Event::Fatal(message) => {
                state.closed = Some(message.clone());
                self.changed.notify_all();
                return;
            }
            Event::Audio { epoch, pcm } => (*epoch, pcm.len()),
            Event::Started { epoch, .. } | Event::Ended { epoch } | Event::Failed { epoch, .. } => {
                (*epoch, 0)
            }
        };
        while state.epoch == epoch && size > 0 && state.held >= HELD_BYTES && state.closed.is_none()
        {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        if state.epoch == epoch {
            state.held += size;
            state.waiting.push_back(event);
            self.changed.notify_all();
        }
    }
}

/// A running helper. Dropping the last handle ends it.
pub struct Link {
    shared: Arc<Shared>,
    commands: crossbeam_channel::Sender<Command>,
    child: Mutex<Option<Child>>,
}

impl Link {
    pub fn start(login: Login, log: &Path) -> Result<Arc<Self>, String> {
        let log = File::create(log).map_or_else(|_| Stdio::null(), Stdio::from);
        // beside mcli, or in music-tools or elsewhere on PATH
        let beside = std::env::current_exe()
            .map(|exe| exe.with_file_name(PROGRAM))
            .ok()
            .filter(|path| path.is_file());
        let mut child = std::process::Command::new(beside.unwrap_or_else(|| PROGRAM.into()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    format!(
                        "The Spotify player ({PROGRAM}) is not installed. See the README, or pick Soloist in settings (o)"
                    )
                } else {
                    format!("Could not start the Spotify player: {error}")
                }
            })?;
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("Could not start the Spotify player".into());
        };
        let link = Self::over(output, input, Some(child));
        link.commands
            .send(Command::Login {
                token: login.token,
                client_id: login.client_id,
                device_id: login.device_id,
            })
            .map_err(|_| "The Spotify player stopped")?;
        link.wait_ready()?;
        Ok(Arc::new(link))
    }

    fn over(
        output: impl Read + Send + 'static,
        mut input: impl Write + Send + 'static,
        child: Option<Child>,
    ) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            changed: Condvar::new(),
        });
        let (commands, queue) = crossbeam_channel::unbounded::<Command>();
        std::thread::spawn(move || {
            for command in queue {
                let Ok(mut line) = serde_json::to_vec(&command) else {
                    continue;
                };
                line.push(b'\n');
                if input.write_all(&line).and_then(|()| input.flush()).is_err() {
                    break;
                }
            }
        });
        let incoming = shared.clone();
        std::thread::spawn(move || {
            let mut output = BufReader::new(output);
            while let Ok(event) = Event::read(&mut output) {
                incoming.take(event);
            }
            let mut state = incoming.lock();
            state.closed.get_or_insert_with(|| {
                "The Spotify player stopped. Play again to restart it".into()
            });
            incoming.changed.notify_all();
        });
        Self {
            shared,
            commands,
            child: Mutex::new(child),
        }
    }

    fn wait_ready(&self) -> Result<(), String> {
        let until = Instant::now() + LOGIN_TIMEOUT;
        let mut state = self.shared.lock();
        loop {
            if let Some(message) = &state.closed {
                return Err(message.clone());
            }
            if state.ready {
                return Ok(());
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("The Spotify player does not answer".into());
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }

    pub fn alive(&self) -> bool {
        self.shared.lock().closed.is_none()
    }

    /// Fetches the start of a song that is about to play.
    pub fn preload(&self, uri: String) {
        let _ = self.commands.send(Command::Preload { uri });
    }

    /// Another song is wanted: whoever waits for sound of an earlier one stops
    /// waiting (what has arrived already still plays).
    pub fn interrupt(&self) {
        self.shared.lock().ticket += 1;
        self.shared.changed.notify_all();
    }

    fn open(&self, uri: &str, position_ms: u32) -> u32 {
        let epoch = self.forget();
        let _ = self.commands.send(Command::Open {
            epoch,
            uri: uri.into(),
            position_ms,
        });
        epoch
    }

    /// Drops what is held and still on its way.
    fn forget(&self) -> u32 {
        let mut state = self.shared.lock();
        state.epoch = state.epoch.wrapping_add(1);
        state.waiting.clear();
        state.held = 0;
        self.shared.changed.notify_all();
        state.epoch
    }

    /// The song is no longer needed, unless it has been replaced already.
    fn release(&self, epoch: u32) {
        if self.shared.lock().epoch == epoch {
            self.forget();
            let _ = self.commands.send(Command::Stop);
        }
    }

    fn next(&self, epoch: u32, ticket: u64, timeout: Duration) -> Result<Event, StreamError> {
        let until = Instant::now() + timeout;
        let mut state = self.shared.lock();
        loop {
            if state.epoch != epoch {
                return Err(StreamError::Interrupted);
            }
            if let Some(event) = state.waiting.pop_front() {
                if let Event::Audio { pcm, .. } = &event {
                    state.held -= pcm.len();
                }
                self.shared.changed.notify_all();
                return Ok(event);
            }
            if state.ticket != ticket {
                return Err(StreamError::Interrupted);
            }
            if let Some(message) = &state.closed {
                return Err(StreamError::Stopped(message.clone()));
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(StreamError::Stopped(
                    "Spotify sends no sound. Check the internet connection".into(),
                ));
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }

    #[cfg(test)]
    pub fn for_test(
        output: impl Read + Send + 'static,
        input: impl Write + Send + 'static,
    ) -> Arc<Self> {
        Arc::new(Self::over(output, input, None))
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.shared.lock().closed.get_or_insert_with(String::new);
        self.shared.changed.notify_all();
        let child = self
            .child
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The helper a song plays through; none for Soloist, which plays by itself.
#[derive(Clone, Default)]
pub struct Stream(Option<(Arc<Link>, u64)>);

impl Stream {
    /// For the song asked for last.
    pub fn new(link: Arc<Link>) -> Self {
        let ticket = link.shared.lock().ticket;
        Self(Some((link, ticket)))
    }

    pub fn is_some(&self) -> bool {
        self.0.is_some()
    }
}

impl PartialEq for Stream {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(one), Some(two)) => Arc::ptr_eq(&one.0, &two.0) && one.1 == two.1,
            (None, None) => true,
            _ => false,
        }
    }
}

impl Eq for Stream {}

/// One song as the decoder sees it: a container of plain samples.
pub struct SongReader {
    link: Arc<Link>,
    ticket: u64,
    uri: String,
    epoch: u32,
    /// The next sample's place, in frames.
    at: u64,
    finished: bool,
    tracks: [Track; 1],
    info: MediaInfo,
    metadata: MetadataLog,
}

const FORMAT: FormatInfo = FormatInfo {
    format: FORMAT_ID_NULL,
    short_name: "spotify",
    long_name: "Spotify",
};

impl SongReader {
    pub fn open(uri: &str, stream: &Stream) -> Result<Self, StreamError> {
        let (link, ticket) = stream
            .0
            .clone()
            .ok_or_else(|| StreamError::Stopped("The Spotify player is not running".into()))?;
        let mut params = AudioCodecParameters::new();
        params
            .for_codec(CODEC_ID_PCM_F32LE)
            .with_sample_rate(RATE)
            .with_channels(CHANNEL_LAYOUT_STEREO)
            .with_max_frames_per_packet(1 << 14);
        let mut track = Track::new(0);
        track.with_codec_params(CodecParameters::Audio(params));
        let mut reader = Self {
            epoch: link.open(uri, 0),
            link,
            ticket,
            uri: uri.into(),
            at: 0,
            finished: false,
            tracks: [track],
            info: MediaInfo::default(),
            metadata: MetadataLog::default(),
        };
        reader.wait_started()?;
        Ok(reader)
    }

    fn wait_started(&mut self) -> Result<(), StreamError> {
        loop {
            match self.link.next(self.epoch, self.ticket, OPEN_TIMEOUT)? {
                Event::Started { position_ms, .. } => {
                    self.at = u64::from(position_ms) * u64::from(RATE) / 1000;
                    self.finished = false;
                    return Ok(());
                }
                Event::Failed { reason, .. } => return Err(failure(reason)),
                _ => {}
            }
        }
    }
}

fn failure(reason: Reason) -> StreamError {
    match reason {
        Reason::Unavailable => StreamError::Unavailable,
        Reason::Refused => StreamError::Stopped(
            "Spotify does not let this account use the built-in player. Pick Soloist in settings (o)".into(),
        ),
        Reason::Busy => StreamError::Stopped(
            "Spotify: too many songs in a short time. Wait a minute and play again".into(),
        ),
    }
}

impl FormatReader for SongReader {
    fn format_info(&self) -> &FormatInfo {
        &FORMAT
    }

    fn media_info(&self) -> &MediaInfo {
        &self.info
    }

    fn metadata(&mut self) -> Metadata<'_> {
        self.metadata.metadata()
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn seek(&mut self, _: SeekMode, to: SeekTo) -> SymResult<SeekedTo> {
        let millis = match to {
            SeekTo::Time { time, .. } => {
                let (seconds, nanos) = time.parts();
                seconds.max(0) as u64 * 1000 + u64::from(nanos) / 1_000_000
            }
            SeekTo::Timestamp { ts, .. } => ts.get().max(0) as u64 * 1000 / u64::from(RATE),
        };
        let millis = u32::try_from(millis).unwrap_or(u32::MAX);
        self.epoch = self.link.open(&self.uri, millis);
        self.wait_started()?;
        let at = |frames: u64| Timestamp::new(frames as i64);
        Ok(SeekedTo {
            track_id: 0,
            required_ts: at(u64::from(millis) * u64::from(RATE) / 1000),
            actual_ts: at(self.at),
        })
    }

    fn next_packet(&mut self) -> SymResult<Option<Packet>> {
        if self.finished {
            return Ok(None);
        }
        loop {
            match self.link.next(self.epoch, self.ticket, SOUND_TIMEOUT)? {
                Event::Audio { pcm, .. } => {
                    let frames = (pcm.len() / FRAME_BYTES) as u64;
                    let start = Timestamp::new(self.at as i64);
                    self.at += frames;
                    return Ok(Some(Packet::new(0, start, Ticks::new(frames), pcm)));
                }
                Event::Ended { .. } => {
                    self.finished = true;
                    return Ok(None);
                }
                Event::Failed { reason, .. } => return Err(failure(reason).into()),
                _ => {}
            }
        }
    }

    fn into_inner<'s>(self: Box<Self>) -> MediaSourceStream<'s>
    where
        Self: 's,
    {
        MediaSourceStream::new(Box::new(io::Cursor::new(Vec::new())), Default::default())
    }
}

impl Drop for SongReader {
    fn drop(&mut self) {
        // after its end a song may be played once more, which is instant
        // as long as the helper still has it
        if !self.finished {
            self.link.release(self.epoch);
        }
    }
}
