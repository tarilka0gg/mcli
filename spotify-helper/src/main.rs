//! Plays Spotify songs for mcli: librespot fetches and decodes them, mcli gets
//! the sound through a pipe and plays it like any other song.
//!
//! A program of its own, because librespot ends its whole process for accounts
//! without Premium, and because most people do not need it.

// mcli uses this file too, and other parts of it
#[allow(dead_code)]
mod protocol;

use librespot_core::authentication::Credentials;
use librespot_core::{Session, SessionConfig, SpotifyUri};
use librespot_playback::audio_backend::{Sink, SinkError, SinkResult};
use librespot_playback::config::{Bitrate, PlayerConfig};
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;
use librespot_playback::mixer::NoOpVolume;
use librespot_playback::player::{Player, PlayerEvent, PlayerEventChannel};
use librespot_protocol::authentication::AuthenticationType;
use protocol::{Command, Event, Reason};
use std::collections::VecDeque;
use std::io::{self, BufRead};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const LOGIN_TIMEOUT: Duration = Duration::from_secs(25);
/// Waits before a song Spotify refused as "too many" is asked for again.
const BACK_OFF: [Duration; 3] = [
    Duration::from_secs(3),
    Duration::from_secs(5),
    Duration::from_secs(10),
];

/// What Spotify answered instead of the last song's key. librespot only logs it.
static KEY_ERROR: AtomicU8 = AtomicU8::new(0);
const KEY_REFUSED: u8 = 1;
const KEY_BUSY: u8 = 2;

fn send(event: &Event) -> io::Result<()> {
    event.write(&mut io::stdout().lock())
}

/// mcli keeps what is written here in `spotify.log`.
struct Log;

impl log::Log for Log {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let text = record.args().to_string();
        eprintln!("{} {text}", record.level());
        if let Some(code) = key_error(&text) {
            KEY_ERROR.store(code, Ordering::Release);
        } else if text.contains("does not support") && text.contains("accounts") {
            // librespot calls exit() right after this line
            let _ = send(&Event::Fatal("Spotify plays here only with Premium".into()));
        }
    }

    fn flush(&self) {}
}

/// "error audio key 0 1" -> 1
fn key_error(line: &str) -> Option<u8> {
    let code = line.strip_prefix("error audio key ")?.split(' ').nth(1)?;
    u8::from_str_radix(code, 16).ok()
}

#[derive(Clone)]
struct Load {
    epoch: u32,
    uri: SpotifyUri,
    position_ms: u32,
    tries: usize,
}

enum Message {
    Command(Command),
    /// The song was refused as "too many"; ask again a little later.
    Again(Load),
    Closed,
}

/// Turns the player's events and sound into messages. The player sends both
/// from one thread, so taking the waiting events first, under the lock, keeps
/// them in the order they were made in.
struct Output {
    events: Option<PlayerEventChannel>,
    /// Loads the player has not announced yet.
    loads: VecDeque<Load>,
    /// The announced one, with the player's own number for it.
    current: Option<(u64, Load)>,
    messages: Sender<Message>,
}

impl Output {
    fn pass_events(&mut self) -> io::Result<()> {
        while let Some(event) = self
            .events
            .as_mut()
            .and_then(|events| events.try_recv().ok())
        {
            match event {
                PlayerEvent::PlayRequestIdChanged { play_request_id } => {
                    self.current = self.loads.pop_front().map(|load| (play_request_id, load));
                }
                PlayerEvent::Playing {
                    play_request_id,
                    position_ms,
                    ..
                } => {
                    if let Some(epoch) = self.epoch_of(play_request_id) {
                        send(&Event::Started { epoch, position_ms })?;
                    }
                }
                PlayerEvent::EndOfTrack {
                    play_request_id, ..
                } => {
                    if let Some(epoch) = self.epoch_of(play_request_id) {
                        send(&Event::Ended { epoch })?;
                    }
                }
                PlayerEvent::Unavailable {
                    play_request_id,
                    track_id,
                } => self.unavailable(play_request_id, &track_id)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn epoch_of(&self, request: u64) -> Option<u32> {
        self.current
            .as_ref()
            .filter(|(current, _)| *current == request)
            .map(|(_, load)| load.epoch)
    }

    fn unavailable(&mut self, request: u64, uri: &SpotifyUri) -> io::Result<()> {
        // a song that could not be loaded ahead is reported under the playing one
        let Some((_, load)) = self
            .current
            .take_if(|(current, load)| *current == request && load.uri == *uri)
        else {
            return Ok(());
        };
        let reason = match KEY_ERROR.load(Ordering::Acquire) {
            KEY_REFUSED => Reason::Refused,
            KEY_BUSY if load.tries < BACK_OFF.len() => {
                let _ = self.messages.send(Message::Again(load));
                return Ok(());
            }
            KEY_BUSY => Reason::Busy,
            _ => Reason::Unavailable,
        };
        send(&Event::Failed {
            epoch: load.epoch,
            reason,
        })
    }
}

fn lock(output: &Mutex<Output>) -> MutexGuard<'_, Output> {
    output
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct PipeSink(Arc<Mutex<Output>>);

impl Sink for PipeSink {
    /// Blocks while mcli has enough: that is what keeps the player in step.
    fn write(&mut self, packet: AudioPacket, _: &mut Converter) -> SinkResult<()> {
        let samples = packet
            .samples()
            .map_err(|error| SinkError::OnWrite(error.to_string()))?;
        let epoch = {
            let mut output = lock(&self.0);
            output.pass_events().map_err(gone)?;
            output.current.as_ref().map(|(_, load)| load.epoch)
        };
        let Some(epoch) = epoch else { return Ok(()) };
        let pcm = samples
            .iter()
            .flat_map(|sample| (*sample as f32).to_le_bytes())
            .collect();
        send(&Event::Audio { epoch, pcm }).map_err(gone)
    }
}

fn gone(error: io::Error) -> SinkError {
    SinkError::OnWrite(error.to_string())
}

struct Helper {
    runtime: tokio::runtime::Runtime,
    config: SessionConfig,
    session: Session,
    player: Arc<Player>,
    output: Arc<Mutex<Output>>,
}

impl Helper {
    fn start(login: Command, messages: Sender<Message>) -> Result<Self, String> {
        let Command::Login {
            token,
            client_id,
            device_id,
        } = login
        else {
            return Err("the login comes first".into());
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        let config = SessionConfig {
            client_id,
            device_id,
            ..SessionConfig::default()
        };
        let session = connect(&runtime, &config, Credentials::with_access_token(token))?;
        let output = Arc::new(Mutex::new(Output {
            events: None,
            loads: VecDeque::new(),
            current: None,
            messages,
        }));
        let sink = PipeSink(output.clone());
        let player = Player::new(
            PlayerConfig {
                bitrate: Bitrate::Bitrate320,
                ..PlayerConfig::default()
            },
            session.clone(),
            Box::new(NoOpVolume),
            move || Box::new(sink),
        );
        lock(&output).events = Some(player.get_player_event_channel());
        Ok(Self {
            runtime,
            config,
            session,
            player,
            output,
        })
    }

    fn load(&mut self, load: Load) -> Result<(), String> {
        if self.session.is_invalid() {
            let known = Credentials {
                username: Some(self.session.username()),
                auth_type: AuthenticationType::AUTHENTICATION_STORED_SPOTIFY_CREDENTIALS,
                auth_data: self.session.auth_data(),
            };
            self.session = connect(&self.runtime, &self.config, known)?;
            self.player.set_session(self.session.clone());
        }
        KEY_ERROR.store(0, Ordering::Release);
        let (uri, position_ms) = (load.uri.clone(), load.position_ms);
        let mut output = lock(&self.output);
        output.loads.push_back(load);
        self.player.load(uri, true, position_ms);
        Ok(())
    }

    fn run(&mut self, messages: &Receiver<Message>) -> Result<(), String> {
        let mut again: Option<(Instant, Load)> = None;
        loop {
            // events that no sound follows are passed on from here
            let wait = Duration::from_millis(15);
            let message = match messages.recv_timeout(wait) {
                Ok(message) => message,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
                Err(RecvTimeoutError::Timeout) => {
                    if let Ok(mut output) = self.output.try_lock() {
                        output.pass_events().map_err(|error| error.to_string())?;
                    }
                    if let Some((_, load)) = again.take_if(|(at, _)| Instant::now() >= *at) {
                        self.load(load)?;
                    }
                    continue;
                }
            };
            match message {
                Message::Closed => return Ok(()),
                Message::Again(mut load) => {
                    let wait = BACK_OFF[load.tries.min(BACK_OFF.len() - 1)];
                    load.tries += 1;
                    again = Some((Instant::now() + wait, load));
                }
                Message::Command(Command::Open {
                    epoch,
                    uri,
                    position_ms,
                }) => {
                    again = None;
                    match SpotifyUri::from_uri(&uri) {
                        Ok(uri) if uri.is_playable() => self.load(Load {
                            epoch,
                            uri,
                            position_ms,
                            tries: 0,
                        })?,
                        _ => send(&Event::Failed {
                            epoch,
                            reason: Reason::Unavailable,
                        })
                        .map_err(|error| error.to_string())?,
                    }
                }
                Message::Command(Command::Preload { uri }) => {
                    if let Ok(uri) = SpotifyUri::from_uri(&uri)
                        && uri.is_playable()
                    {
                        self.player.preload(uri);
                    }
                }
                Message::Command(Command::Stop) => {
                    again = None;
                    self.player.stop();
                }
                Message::Command(Command::Login { .. }) => {}
            }
        }
    }
}

fn connect(
    runtime: &tokio::runtime::Runtime,
    config: &SessionConfig,
    credentials: Credentials,
) -> Result<Session, String> {
    let _context = runtime.enter();
    let session = Session::new(config.clone(), None);
    let connecting = session.connect(credentials, false);
    match runtime.block_on(async { tokio::time::timeout(LOGIN_TIMEOUT, connecting).await }) {
        Ok(Ok(())) => Ok(session),
        Ok(Err(error)) => {
            eprintln!("login: {error}");
            Err("Spotify did not accept the login for its player".into())
        }
        Err(_) => Err("Spotify's player login took too long".into()),
    }
}

fn main() {
    log::set_logger(&Log).expect("no logger was set before");
    log::set_max_level(log::LevelFilter::Warn);
    let (sender, messages) = channel();
    let commands = sender.clone();
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str(&line) {
                Ok(command) => {
                    if commands.send(Message::Command(command)).is_err() {
                        return;
                    }
                }
                Err(_) => eprintln!("a command that is not understood"),
            }
        }
        // mcli is gone; the player may be waiting for its pipe
        let _ = commands.send(Message::Closed);
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(0);
    });
    let Ok(Message::Command(login)) = messages.recv() else {
        return;
    };
    let result = Helper::start(login, sender).and_then(|mut helper| {
        send(&Event::Ready).map_err(|error| error.to_string())?;
        helper.run(&messages)
    });
    if let Err(message) = result {
        let _ = send(&Event::Fatal(message));
        std::process::exit(1);
    }
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_errors_are_read_from_the_log_line() {
        assert_eq!(key_error("error audio key 0 1"), Some(KEY_REFUSED));
        assert_eq!(key_error("error audio key 0 2"), Some(KEY_BUSY));
        assert_eq!(key_error("Audio key response timeout"), None);
    }

    #[test]
    fn messages_survive_the_pipe() {
        let events = [
            Event::Ready,
            Event::Started {
                epoch: 7,
                position_ms: 61_000,
            },
            Event::Audio {
                epoch: 7,
                pcm: 0.5f32.to_le_bytes().repeat(4),
            },
            Event::Ended { epoch: 7 },
            Event::Failed {
                epoch: 8,
                reason: Reason::Refused,
            },
            Event::Fatal("over".into()),
        ];
        let mut pipe = Vec::new();
        for event in &events {
            event.write(&mut pipe).unwrap();
        }
        let mut input = pipe.as_slice();
        for event in &events {
            assert_eq!(Event::read(&mut input).unwrap(), *event);
        }
        assert!(Event::read(&mut input).is_err());
        // a sound message cut inside a sample is not taken for one
        let mut cut = vec![b'p', 1, 0, 0, 0, 3, 0, 0, 0];
        cut.extend([0; 3]);
        assert!(Event::read(&mut cut.as_slice()).is_err());
    }
}
