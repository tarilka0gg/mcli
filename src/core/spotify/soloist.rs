//! Soloist, Spotify's own player without a window. It plays by itself; mcli
//! starts it, sends it songs and follows what it reports, over a WebSocket on
//! this computer. It takes the audio engine's commands and answers with the
//! engine's events, so the rest of mcli need not know which one is playing.
//!
//! Spotify does not allow passing Soloist on: each user's mcli gets it from
//! Spotify, and each user has a key of their own.

use crate::core::audio::decode::DecodeError;
use crate::core::queue::QueueTransition;
use crate::core::types::{
    AudioCommand, AudioEvent, PlaybackSnapshot, RequestId, TrackId, TrackSource, TransportState,
};
use crossbeam_channel::{Receiver, Sender};
use serde_json::{Value, json};
use std::fs;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tungstenite::{Message, WebSocket};

/// Where a user gets the key, and the name other Spotify apps show.
pub const KEY_PAGE: &str = "https://developer.spotify.com/dashboard/soloist";
pub const DEVICE_NAME: &str = "mcli";
const DOWNLOADS: &str = "https://soloist-builds.spotifycdn.com";
const MAX_DOWNLOAD: u64 = 100 << 20;
/// Soloist's exit code for a build older than 90 days.
const EXPIRED: i32 = 10;
/// How long before a song's end the next one is handed over.
const HAND_OVER_MS: u64 = 10_000;
/// Then the song is given up.
const START_TIMEOUT: Duration = Duration::from_secs(25);
/// A pause this close to the end is the end.
const NEAR_END_MS: u64 = 1_500;

fn archive() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "soloist_release_x86_64.tar.gz",
        ("linux", "aarch64") => "soloist_release_arm64.tar.gz",
        ("linux", "arm") => "soloist_release_arm32.tar.gz",
        ("macos", "aarch64") => "soloist_release_osx_arm64.tar.gz",
        ("windows", "x86_64") => "soloist_release_windows_x86_64.zip",
        _ => return None,
    })
}

/// Whether Spotify has a Soloist for this kind of computer.
pub fn supported() -> bool {
    archive().is_some()
}

#[derive(Clone)]
pub struct Folder(PathBuf);

impl Folder {
    pub fn new(config_dir: &Path) -> Self {
        Self(config_dir.join("soloist"))
    }

    fn data(&self) -> PathBuf {
        self.0.join("data")
    }

    fn key_marker(&self) -> PathBuf {
        self.0.join("ready")
    }

    fn program(&self) -> Option<PathBuf> {
        let name = if cfg!(windows) {
            "soloist.exe"
        } else {
            "soloist"
        };
        // the archive may put everything in a folder of its own
        let base = self.0.join("program");
        let inside = fs::read_dir(&base)
            .ok()?
            .flatten()
            .map(|entry| entry.path().join(name));
        std::iter::once(base.join(name))
            .chain(inside)
            .find(|path| path.is_file())
    }

    pub fn installed(&self) -> bool {
        self.key_marker().is_file() && self.program().is_some()
    }

    /// With the key and the Spotify login that Soloist keeps.
    pub fn remove(&self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Gets Soloist from Spotify and gives it the user's key. Without a `key` only
/// the program is replaced.
pub fn install(folder: &Folder, key: Option<&str>) -> Result<(), String> {
    let archive = archive().ok_or("Spotify has no Soloist for this system")?;
    let said = |what: &str| {
        let what = what.to_owned();
        move |error: io::Error| format!("Soloist: {what}: {error}")
    };
    private_dir(&folder.0).map_err(said("making its folder"))?;
    let new = folder.0.join("new");
    let _ = fs::remove_dir_all(&new);
    private_dir(&new).map_err(said("making its folder"))?;
    let packed = folder.0.join(archive);
    let unpacked = download(&format!("{DOWNLOADS}/{archive}"), &packed).and_then(|()| {
        let done = Command::new("tar")
            .arg("-xf")
            .arg(&packed)
            .arg("-C")
            .arg(&new)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match done {
            Ok(status) if status.success() => Ok(()),
            _ => Err("Soloist: tar could not unpack the download".into()),
        }
    });
    let _ = fs::remove_file(&packed);
    unpacked?;
    let program = folder.0.join("program");
    let _ = fs::remove_dir_all(&program);
    fs::rename(&new, &program).map_err(said("putting it in place"))?;
    let program = folder
        .program()
        .ok_or("Soloist: the download has no program in it")?;
    let Some(key) = key else { return Ok(()) };
    private_dir(&folder.data()).map_err(said("making its folder"))?;
    save_key(&program, &folder.data(), key)?;
    crate::config::atomic_write(&folder.key_marker(), b"").map_err(said("finishing"))
}

fn private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn download(url: &str, to: &Path) -> Result<(), String> {
    let failed = |error: String| format!("Soloist: download from Spotify: {error}");
    let agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(600)))
        .https_only(true)
        .user_agent(concat!("mcli/", env!("CARGO_PKG_VERSION")))
        .build()
        .new_agent();
    let response = agent
        .get(url)
        .call()
        .map_err(|error| failed(error.to_string()))?;
    let mut body = response
        .into_body()
        .into_with_config()
        .limit(MAX_DOWNLOAD)
        .reader();
    let mut file = fs::File::create(to).map_err(|error| failed(error.to_string()))?;
    io::copy(&mut body, &mut file).map_err(|error| failed(error.to_string()))?;
    Ok(())
}

/// Through stdin: a key on the command line would show in process lists.
fn save_key(program: &Path, data: &Path, key: &str) -> Result<(), String> {
    let failed = || "Soloist did not take the key".to_owned();
    let mut child = Command::new(program)
        .arg("setup-api-key")
        .arg("--data-dir")
        .arg(data)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Soloist does not start: {error}"))?;
    let sent = child
        .stdin
        .take()
        .is_some_and(|mut input| writeln!(input, "{key}").is_ok());
    match child.wait() {
        Ok(status) if status.success() && sent => Ok(()),
        _ => Err(failed()),
    }
}

/// A key is one line of printable characters without spaces.
pub fn valid_key(key: &str) -> bool {
    (1..=4096).contains(&key.len()) && key.bytes().all(|byte| byte.is_ascii_graphic())
}

#[derive(Default)]
struct Shared {
    snapshot: PlaybackSnapshot,
    /// When `snapshot.position_ms` was right, if it moves since then.
    since: Option<Instant>,
    /// Nobody has picked mcli in a Spotify app yet.
    unpaired: bool,
    /// Something for the status line, once.
    note: Option<String>,
    /// The queue's state that songs may follow each other in, and the last
    /// change of song made in it (as the engine's own gapless handover).
    revision: u64,
    consumed: Option<RequestId>,
    quit: bool,
    gone: bool,
}

pub struct Soloist {
    pub commands: Sender<AudioCommand>,
    pub events: Receiver<AudioEvent>,
    shared: Arc<Mutex<Shared>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Soloist {
    pub fn start(folder: Folder, volume: f32) -> Self {
        Self::spawn(volume, move |shared| launch(&folder, volume, shared))
    }

    #[cfg(test)]
    pub fn at(address: SocketAddr) -> Self {
        Self::spawn(0.5, move |_| Ok((None, address)))
    }

    fn spawn(
        volume: f32,
        launch: impl FnOnce(&Mutex<Shared>) -> Result<(Option<Process>, SocketAddr), String>
        + Send
        + 'static,
    ) -> Self {
        let (commands, incoming) = crossbeam_channel::unbounded();
        let (outgoing, events) = crossbeam_channel::unbounded();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let state = shared.clone();
        let thread = std::thread::spawn(move || {
            let mut player = Player::new(incoming, outgoing, state.clone(), volume);
            let result = launch(&state).and_then(|(mut process, address)| {
                let result =
                    connect(address).and_then(|socket| player.run(socket, process.as_mut()));
                drop(process);
                result
            });
            player.over(result.err());
        });
        Self {
            commands,
            events,
            shared,
            thread: Some(thread),
        }
    }

    pub fn alive(&self) -> bool {
        !lock(&self.shared).gone
    }

    pub fn unpaired(&self) -> bool {
        lock(&self.shared).unpaired
    }

    pub fn set_queue_revision(&self, revision: u64) {
        lock(&self.shared).revision = revision;
    }

    pub fn transition_consumed(&self, token: RequestId) -> bool {
        lock(&self.shared).consumed == Some(token)
    }

    pub fn note(&self) -> Option<String> {
        lock(&self.shared).note.take()
    }

    pub fn snapshot(&self) -> PlaybackSnapshot {
        let shared = lock(&self.shared);
        let mut snapshot = shared.snapshot.clone();
        snapshot.position_ms = shared.position();
        snapshot
    }
}

impl Drop for Soloist {
    fn drop(&mut self) {
        lock(&self.shared).quit = true;
        let _ = self.commands.send(AudioCommand::Shutdown);
        let Some(thread) = self.thread.take() else {
            return;
        };
        // a download may be running, which nobody should wait for
        for _ in 0..60 {
            if thread.is_finished() {
                let _ = thread.join();
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Shared {
    fn position(&self) -> u64 {
        let moved = self
            .since
            .map_or(0, |since| since.elapsed().as_millis() as u64);
        let position = self.snapshot.position_ms + moved;
        self.snapshot
            .duration_ms
            .map_or(position, |end| position.min(end))
    }
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = rustix::process::Pid::from_raw(self.0.id() as i32) {
            // a polite end: it says goodbye to Spotify and tidies its files
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
            for _ in 0..40 {
                if !matches!(self.0.try_wait(), Ok(None)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn launch(
    folder: &Folder,
    volume: f32,
    shared: &Mutex<Shared>,
) -> Result<(Option<Process>, SocketAddr), String> {
    match launch_once(folder, volume, shared) {
        Err(Launch::Expired) => {
            lock(shared).note =
                Some("Soloist is out of date: getting the new one from Spotify…".into());
            install(folder, None)?;
            launch_once(folder, volume, shared)
        }
        result => result,
    }
    .map(|(process, address)| (Some(process), address))
    .map_err(|error| match error {
        Launch::Expired => "Spotify's Soloist download is out of date. Try again later".into(),
        Launch::Failed(message) => message,
    })
}

enum Launch {
    Expired,
    Failed(String),
}

fn launch_once(
    folder: &Folder,
    volume: f32,
    shared: &Mutex<Shared>,
) -> Result<(Process, SocketAddr), Launch> {
    let failed = |message: String| Launch::Failed(message);
    let program = folder
        .program()
        .ok_or_else(|| failed("Soloist is not installed. Set it up in settings (o)".into()))?;
    let (data, log) = (folder.data(), folder.0.join("soloist.log"));
    // left behind if the last one was killed
    for name in ["ws.addr", "ws.port"] {
        let _ = fs::remove_file(data.join(name));
    }
    let mut command = Command::new(program);
    command
        .args([
            "-n",
            DEVICE_NAME,
            "--ws",
            "127.0.0.1:0",
            "-i",
            &percent(volume).to_string(),
        ])
        .arg("--data-dir")
        .arg(&data)
        .arg("--cache-dir")
        .arg(folder.0.join("cache"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(log).map_or_else(|_| Stdio::null(), Stdio::from));
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: only makes one system call in the new process. Without it
        // the music would play on if mcli were killed.
        unsafe {
            command.pre_exec(|| {
                rustix::process::set_parent_process_death_signal(Some(
                    rustix::process::Signal::TERM,
                ))
                .map_err(io::Error::from)
            });
        }
    }
    let mut process = Process(
        command
            .spawn()
            .map_err(|error| failed(format!("Soloist does not start: {error}")))?,
    );
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until && !lock(shared).quit {
        if let Ok(Some(status)) = process.0.try_wait() {
            return Err(match status.code() {
                Some(EXPIRED) => Launch::Expired,
                _ => failed(format!(
                    "Soloist ended at once ({status}). See soloist.log in {}",
                    folder.0.display()
                )),
            });
        }
        let port = fs::read_to_string(data.join("ws.port"))
            .ok()
            .and_then(|port| port.trim().parse::<u16>().ok());
        if let Some(port) = port {
            return Ok((process, SocketAddr::from(([127, 0, 0, 1], port))));
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    Err(failed("Soloist does not answer".into()))
}

fn connect(address: SocketAddr) -> Result<WebSocket<TcpStream>, String> {
    let failed = |error: String| format!("Soloist cannot be reached: {error}");
    let stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))
        .map_err(|error| failed(error.to_string()))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .and_then(|()| stream.set_nodelay(true))
        .map_err(|error| failed(error.to_string()))?;
    let (socket, _) = tungstenite::client(format!("ws://{address}/"), stream)
        .map_err(|error| failed(error.to_string()))?;
    socket
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(40)))
        .map_err(|error| failed(error.to_string()))?;
    Ok(socket)
}

fn percent(volume: f32) -> u32 {
    (volume.clamp(0.0, 1.0) * 100.0).round() as u32
}

struct Song {
    track_id: TrackId,
    uri: String,
    duration_ms: Option<u64>,
}

struct Next {
    song: Song,
    transition: QueueTransition,
}

struct Player {
    commands: Receiver<AudioCommand>,
    events: Sender<AudioEvent>,
    shared: Arc<Mutex<Shared>>,
    outbox: Vec<Value>,
    volume: u32,
    logged_in: bool,
    current: Option<Song>,
    request_id: RequestId,
    /// The song has not begun; what Soloist reports until then is about the
    /// one before.
    starting: bool,
    /// When it was sent.
    sent: Option<Instant>,
    /// Then: where to go on from, and whether to stay paused.
    resume: (Option<u64>, bool),
    /// What Soloist calls the song that plays. Spotify may swap a song for the
    /// same one under another name.
    playing: String,
    next: Option<Next>,
    /// What waits in Soloist's own queue. It cannot be taken out again.
    handed: Option<String>,
    seeks: Vec<(RequestId, u64)>,
}

impl Player {
    fn new(
        commands: Receiver<AudioCommand>,
        events: Sender<AudioEvent>,
        shared: Arc<Mutex<Shared>>,
        volume: f32,
    ) -> Self {
        Self {
            commands,
            events,
            shared,
            outbox: Vec::new(),
            volume: percent(volume),
            logged_in: false,
            current: None,
            request_id: 0,
            starting: false,
            sent: None,
            resume: (None, false),
            playing: String::new(),
            next: None,
            handed: None,
            seeks: Vec::new(),
        }
    }

    fn run(
        &mut self,
        mut socket: WebSocket<TcpStream>,
        mut process: Option<&mut Process>,
    ) -> Result<(), String> {
        loop {
            while let Ok(command) = self.commands.try_recv() {
                if matches!(command, AudioCommand::Shutdown) {
                    return Ok(());
                }
                self.command(command);
            }
            self.hand_over();
            self.give_up();
            for mut message in std::mem::take(&mut self.outbox) {
                message["type"] = "command".into();
                socket
                    .send(Message::text(message.to_string()))
                    .map_err(|_| "Soloist stopped. Play again to restart it")?;
            }
            // waits up to 40 ms, so commands are not left lying
            match socket.read() {
                Ok(Message::Text(text)) => {
                    if let Ok(event) = serde_json::from_str(&text) {
                        self.event(&event);
                    }
                }
                Ok(Message::Close(_)) => {
                    return Err("Soloist stopped. Play again to restart it".into());
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => return Err("Soloist stopped. Play again to restart it".into()),
            }
            if let Some(process) = process.as_mut()
                && let Ok(Some(_)) = process.0.try_wait()
            {
                return Err("Soloist stopped. Play again to restart it".into());
            }
        }
    }

    /// The end of this Soloist: whoever waits for a song hears why.
    fn over(&mut self, reason: Option<String>) {
        while let Ok(command) = self.commands.try_recv() {
            if let AudioCommand::Open {
                playable,
                request_id,
                ..
            } = command
                && let TrackSource::Spotify { uri, .. } = playable.source
            {
                self.request_id = request_id;
                self.current = Some(Song {
                    track_id: playable.track_id,
                    uri,
                    duration_ms: playable.duration_ms,
                });
            }
        }
        let mut shared = lock(&self.shared);
        shared.gone = true;
        shared.unpaired = false;
        shared.since = None;
        shared.snapshot.state = TransportState::Stopped;
        drop(shared);
        if let Some(message) = reason {
            match self.current.take() {
                Some(song) => {
                    let _ = self.events.send(AudioEvent::SourceFailed {
                        error: DecodeError::Refused(message),
                        request_id: self.request_id,
                        track_id: song.track_id,
                    });
                }
                None => lock(&self.shared).note = Some(message),
            }
        }
    }

    /// Without a login Soloist answers everything with an error.
    fn say(&mut self, command: Value) {
        if self.logged_in {
            self.outbox.push(command);
        }
    }

    fn command(&mut self, command: AudioCommand) {
        match command {
            AudioCommand::Open {
                playable,
                autoplay,
                resume_ms,
                request_id,
                ..
            } => {
                let TrackSource::Spotify { uri, .. } = playable.source else {
                    return;
                };
                self.request_id = request_id;
                self.resume = (resume_ms, !autoplay);
                self.next = None;
                self.seeks.clear();
                self.begin(
                    Song {
                        track_id: playable.track_id,
                        uri,
                        duration_ms: playable.duration_ms,
                    },
                    TransportState::Buffering,
                );
                self.play_current();
            }
            AudioCommand::PrimeNext {
                playable,
                transition,
            } => {
                self.next = match (playable, transition) {
                    (Some(playable), Some(transition)) => match playable.source {
                        TrackSource::Spotify { uri, .. } => Some(Next {
                            song: Song {
                                track_id: playable.track_id,
                                uri,
                                duration_ms: playable.duration_ms,
                            },
                            transition,
                        }),
                        _ => None,
                    },
                    _ => None,
                };
            }
            AudioCommand::SetPaused(paused) => {
                if self.starting {
                    self.resume.1 = paused;
                } else if self.current.is_some() {
                    self.say(json!({"command": if paused { "pause" } else { "play" }}));
                }
            }
            AudioCommand::Seek {
                target_ms,
                request_id,
            } => {
                if self.starting {
                    self.resume.0 = Some(target_ms);
                } else if self.current.is_some() {
                    self.seeks.push((request_id, target_ms));
                    self.say(json!({"command": "seek", "position_ms": target_ms}));
                }
            }
            AudioCommand::SetVolume(volume) => {
                self.volume = percent(volume);
                self.say(json!({"command": "set_volume", "volume": self.volume}));
            }
            AudioCommand::Stop => {
                if self.current.take().is_some() {
                    self.say(json!({"command": "pause"}));
                }
                self.starting = false;
                self.sent = None;
                self.next = None;
                let mut shared = lock(&self.shared);
                shared.since = None;
                shared.snapshot = PlaybackSnapshot::default();
            }
            // these are about sound going through mcli
            AudioCommand::SetEqualizer(_)
            | AudioCommand::SetDevice { .. }
            | AudioCommand::RecoverOutput(_)
            | AudioCommand::Shutdown => {}
        }
    }

    fn begin(&mut self, song: Song, state: TransportState) {
        let mut shared = lock(&self.shared);
        shared.since = None;
        shared.snapshot = PlaybackSnapshot {
            track_id: Some(song.track_id),
            position_ms: 0,
            duration_ms: song.duration_ms,
            state,
            output_format: None,
            seekable: true,
        };
        drop(shared);
        self.current = Some(song);
    }

    fn play_current(&mut self) {
        let Some(song) = &self.current else { return };
        self.starting = true;
        self.sent = self.logged_in.then(Instant::now);
        let uri = song.uri.clone();
        self.say(json!({"command": "play", "uri": uri}));
    }

    /// A song that never begins; Soloist does not say why.
    fn give_up(&mut self) {
        if self.sent.is_some_and(|sent| sent.elapsed() > START_TIMEOUT) {
            self.fail(DecodeError::Format(
                "Soloist: Spotify did not start this song".into(),
            ));
        }
    }

    fn fail(&mut self, error: DecodeError) {
        self.starting = false;
        self.sent = None;
        self.set_state(TransportState::Stopped);
        if let Some(song) = self.current.take() {
            let _ = self.events.send(AudioEvent::SourceFailed {
                error,
                request_id: self.request_id,
                track_id: song.track_id,
            });
        }
    }

    /// Puts the next song in Soloist's own queue, so there is no gap. Late,
    /// because the user may still pick another one.
    fn hand_over(&mut self) {
        let Some(song) = self
            .current
            .as_ref()
            .filter(|_| !self.starting && self.handed.is_none())
        else {
            return;
        };
        let shared = lock(&self.shared);
        let left = shared
            .snapshot
            .duration_ms
            .map(|duration| duration.saturating_sub(shared.position()));
        let playing = shared.snapshot.state == TransportState::Playing;
        drop(shared);
        if let Some(next) = &self.next
            && playing
            && next.song.uri != song.uri
            && left.is_some_and(|left| left < HAND_OVER_MS)
        {
            let uri = next.song.uri.clone();
            self.handed = Some(uri.clone());
            self.say(json!({"command": "add_to_queue", "uri": uri}));
        }
    }

    fn event(&mut self, event: &Value) {
        match event["type"].as_str().unwrap_or_default() {
            "auth_state" => self.auth(event["logged_in"] == true),
            "device_changed" => {
                // the user went on listening on another device
                if event["is_active"] == false && !self.starting && self.current.is_some() {
                    self.set_state(TransportState::Paused);
                }
            }
            "track_changed" => self.song_is(&event["item"]),
            "playback_state" => {
                self.song_is(&event["item"]);
                // before the status: a pause at the very end is the end
                let near_end = self.near_end();
                self.anchor(&event["position"]);
                self.status(event["status"].as_str(), near_end);
            }
            "playback_changed" => {
                let near_end = self.near_end();
                self.status(event["status"].as_str(), near_end);
            }
            "position_sync" if !self.starting => self.anchor(&event["position"]),
            "command_result" if event["command"] == "seek" => self.seeked(true),
            "error" => {
                let message = event["message"].as_str().unwrap_or("error");
                let message = format!("Soloist: {message}");
                if self.sent.is_some() {
                    self.fail(DecodeError::Refused(message));
                } else if self.seeks.is_empty() {
                    lock(&self.shared).note = Some(message);
                } else {
                    self.seeked(false);
                }
            }
            _ => {}
        }
    }

    fn auth(&mut self, logged_in: bool) {
        let before = std::mem::replace(&mut self.logged_in, logged_in);
        lock(&self.shared).unpaired = !logged_in;
        if logged_in && !before {
            // the phone may have left these on; mcli has its own
            self.say(json!({"command": "set_repeat_track", "enabled": false}));
            self.say(json!({"command": "set_repeat_context", "enabled": false}));
            self.say(json!({"command": "set_shuffle", "enabled": false}));
            self.say(json!({"command": "set_volume", "volume": self.volume}));
            if self.starting {
                self.play_current();
            }
        }
    }

    /// Soloist says which song it is at.
    fn song_is(&mut self, item: &Value) {
        let Some(uri) = item["uri"].as_str().filter(|uri| !uri.is_empty()) else {
            return;
        };
        let Some(song) = &self.current else {
            self.playing = uri.into();
            return;
        };
        if self.starting {
            // the song before may still be reported for a moment
            if uri != song.uri && uri == self.playing {
                return;
            }
            self.playing = uri.into();
            self.starting = false;
            self.sent = None;
            self.set_duration(item);
            let _ = self.events.send(AudioEvent::Opened {
                request_id: self.request_id,
            });
            if let (Some(position), _) = self.resume {
                self.say(json!({"command": "seek", "position_ms": position}));
            }
            if self.resume.1 {
                self.say(json!({"command": "pause"}));
            }
            return;
        }
        if uri == self.playing {
            self.set_duration(item);
            return;
        }
        self.playing = uri.into();
        let handed = self.handed.take_if(|handed| handed == uri).is_some();
        let next = self.next.take_if(|next| handed && next.song.uri == uri);
        match next.filter(|next| self.consume(next.transition)) {
            Some(next) => {
                let track_id = next.song.track_id;
                self.begin(next.song, TransportState::Playing);
                lock(&self.shared).since = Some(Instant::now());
                self.set_duration(item);
                let _ = self.events.send(AudioEvent::TrackChanged {
                    transition: next.transition,
                    track_id,
                });
            }
            None => {
                // Spotify's own idea of what comes next, or a "next" from the
                // phone: mcli's queue goes on instead
                self.say(json!({"command": "pause"}));
                self.ended();
            }
        }
    }

    /// Whether the queue is still as it was when this song was made the next.
    fn consume(&self, transition: QueueTransition) -> bool {
        let mut shared = lock(&self.shared);
        let valid = shared.revision == transition.queue_revision;
        if valid {
            shared.consumed = Some(transition.token);
        }
        valid
    }

    fn set_duration(&self, item: &Value) {
        if let Some(duration) = item["decorations"]["playback"]["duration_ms"].as_u64() {
            lock(&self.shared).snapshot.duration_ms = Some(duration);
        }
    }

    fn anchor(&self, position: &Value) {
        if self.starting || self.current.is_none() {
            return;
        }
        let Some(at) = position["position_ms"].as_u64() else {
            return;
        };
        let moving = position["speed"].as_f64().is_some_and(|speed| speed > 0.0);
        let age = position["timestamp_ms"].as_u64().map_or(0, |then| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |now| (now.as_millis() as u64).saturating_sub(then))
        });
        let mut shared = lock(&self.shared);
        // the clocks are the same computer's; a big difference is an old event
        shared.snapshot.position_ms = at + if moving && age < 60_000 { age } else { 0 };
        shared.since = moving.then(Instant::now);
    }

    fn near_end(&self) -> bool {
        let shared = lock(&self.shared);
        shared
            .snapshot
            .duration_ms
            .is_some_and(|end| shared.position() + NEAR_END_MS >= end)
    }

    fn status(&mut self, status: Option<&str>, near_end: bool) {
        if self.starting || self.current.is_none() {
            return;
        }
        match status {
            Some("playing") => self.set_state(TransportState::Playing),
            Some("buffering") => self.set_state(TransportState::Buffering),
            Some("idle") => self.ended(),
            Some("paused") if near_end => self.ended(),
            Some("paused") => self.set_state(TransportState::Paused),
            _ => {}
        }
    }

    fn set_state(&self, state: TransportState) {
        let mut shared = lock(&self.shared);
        if state == TransportState::Playing {
            shared.since.get_or_insert_with(Instant::now);
        } else {
            shared.snapshot.position_ms = shared.position();
            shared.since = None;
        }
        shared.snapshot.state = state;
    }

    fn ended(&mut self) {
        let Some(song) = self.current.take() else {
            return;
        };
        self.next = None;
        self.set_state(TransportState::Stopped);
        let _ = self.events.send(AudioEvent::Ended {
            track_id: song.track_id,
            request_id: self.request_id,
        });
    }

    fn seeked(&mut self, done: bool) {
        if self.seeks.is_empty() {
            return;
        }
        let (request_id, target) = self.seeks.remove(0);
        let mut shared = lock(&self.shared);
        if done {
            shared.snapshot.position_ms = target;
            shared.since = shared.since.map(|_| Instant::now());
        }
        let actual_ms = shared.position();
        drop(shared);
        let _ = self.events.send(AudioEvent::SeekCompleted {
            request_id,
            actual_ms,
        });
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A folder with a shell script in Soloist's place.
    struct Fake(Folder);

    impl Fake {
        fn new(name: &str, script: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("mc-soloist-{name}-{}", std::process::id()));
            let folder = Folder::new(&dir);
            let program = folder.0.join("program/soloist-1.0/soloist");
            fs::create_dir_all(program.parent().unwrap()).unwrap();
            fs::create_dir_all(folder.data()).unwrap();
            fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            Self(folder)
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.0.parent().unwrap());
        }
    }

    #[test]
    fn it_is_started_with_its_folders_and_ended_politely() {
        let fake = Fake::new(
            "runs",
            r#"while [ "$1" != --data-dir ]; do args="$args $1"; shift; done
echo "$args" > "$2/args"
trap 'echo bye > "'"$2"'/bye"; exit 0' TERM
printf 4567 > "$2/ws.port"
while :; do sleep 0.02; done"#,
        );
        let (process, address) =
            launch_once(&fake.0, 0.42, &Mutex::default()).unwrap_or_else(|_| panic!("starts"));
        assert_eq!(address, "127.0.0.1:4567".parse().unwrap());
        let args = fs::read_to_string(fake.0.data().join("args")).unwrap();
        assert_eq!(args.trim(), "-n mcli --ws 127.0.0.1:0 -i 42");
        drop(process);
        assert_eq!(
            fs::read_to_string(fake.0.data().join("bye")).unwrap(),
            "bye\n"
        );
    }

    #[test]
    fn an_old_build_is_told_from_a_broken_one() {
        let result = |name, script| {
            let fake = Fake::new(name, script);
            launch_once(&fake.0, 1.0, &Mutex::default()).err().unwrap()
        };
        assert!(matches!(result("old", "exit 10"), Launch::Expired));
        assert!(matches!(result("broken", "exit 3"), Launch::Failed(text) if text.contains("3")));
        let nothing = Folder::new(Path::new("/nonexistent/mcli"));
        assert!(!nothing.installed());
        assert!(matches!(
            launch_once(&nothing, 1.0, &Mutex::default()),
            Err(Launch::Failed(text)) if text.contains("not installed")
        ));
    }

    #[test]
    fn the_key_goes_through_stdin_only() {
        let fake = Fake::new(
            "key",
            r#"[ "$#" = 3 ] && read key && echo "$*|$key" > "$3/got""#,
        );
        let program = fake.0.program().unwrap();
        save_key(&program, &fake.0.data(), "the-key").unwrap();
        let got = fs::read_to_string(fake.0.data().join("got")).unwrap();
        let data = fake.0.data().display().to_string();
        assert_eq!(
            got.trim(),
            format!("setup-api-key --data-dir {data}|the-key")
        );
        assert!(!valid_key("two words") && !valid_key("") && valid_key("abc-1.2_3="));

        let refusing = Fake::new("nokey", "exit 1");
        assert!(save_key(&refusing.0.program().unwrap(), &refusing.0.data(), "x").is_err());
    }
}
