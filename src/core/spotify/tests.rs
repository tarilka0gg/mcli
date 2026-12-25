//! Against stand-ins on this computer: nothing here reaches the real Spotify.

use super::api::{Api, ApiError};
use super::helper::protocol::{Command, Event, FRAME_BYTES, RATE, Reason};
use super::helper::{Link, Stream};
use super::login::{Session, Store};
use super::soloist::Soloist;
use super::worker::{self, SpRequest, SpResponse};
use crate::core::audio::decode::{DecodeError, DecodeStep, TrackDecoder};
use crate::core::queue::QueueTransition;
use crate::core::stream::http_source::HttpAudioError;
use crate::core::types::*;
use base64::Engine;
use crossbeam_channel::{Receiver, Sender, unbounded};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SONG_SECS: u32 = 3;
pub const SECOND: Duration = Duration::from_secs(1);

/// A helper that plays a ramp: the left sample is the time in the song, in
/// tens of seconds. A song's name says what goes wrong with it.
pub fn fake_helper() -> (Arc<Link>, Receiver<Command>) {
    let (sound, mut out) = std::io::pipe().unwrap();
    let (commands, input) = std::io::pipe().unwrap();
    let (tell, told) = unbounded();
    let (heard, queue) = unbounded();
    std::thread::spawn(move || {
        for line in BufReader::new(commands).lines().map_while(Result::ok) {
            let _ = heard.send(serde_json::from_str::<Command>(&line).unwrap());
        }
    });
    std::thread::spawn(move || {
        let mut playing: Option<(u32, u32)> = None;
        loop {
            let command = if playing.is_some() {
                queue.try_recv().ok()
            } else {
                match queue.recv() {
                    Ok(command) => Some(command),
                    Err(_) => return,
                }
            };
            let mut events = Vec::new();
            match &command {
                Some(Command::Open {
                    epoch,
                    uri,
                    position_ms,
                }) => {
                    let (epoch, position_ms) = (*epoch, *position_ms);
                    playing = None;
                    let failed = |reason| Event::Failed { epoch, reason };
                    events.push(match uri.as_str() {
                        "spotify:track:gone" => failed(Reason::Unavailable),
                        "spotify:track:refused" => failed(Reason::Refused),
                        "spotify:track:silent" => {
                            let _ = tell.send(command.unwrap());
                            continue;
                        }
                        _ => {
                            playing = Some((epoch, position_ms * (RATE / 100) / 10));
                            Event::Started { epoch, position_ms }
                        }
                    });
                }
                Some(Command::Stop) => playing = None,
                _ => {}
            }
            if let Some(command) = command {
                let _ = tell.send(command);
            }
            if let Some((epoch, at)) = playing.as_mut().filter(|_| events.is_empty()) {
                let frames = 1024.min(SONG_SECS * RATE - *at);
                let pcm = (*at..*at + frames)
                    .flat_map(|frame| {
                        let left = frame as f32 / RATE as f32 / 10.0;
                        [left.to_le_bytes(), (-left).to_le_bytes()].concat()
                    })
                    .collect();
                *at += frames;
                events.push(if frames == 0 {
                    Event::Ended { epoch: *epoch }
                } else {
                    Event::Audio { epoch: *epoch, pcm }
                });
                if frames == 0 {
                    playing = None;
                }
            }
            for event in events {
                if event.write(&mut out).is_err() {
                    return;
                }
            }
        }
    });
    (Link::for_test(sound, input), told)
}

pub fn song(name: &str) -> super::model::SpTrack {
    super::model::SpTrack {
        id: name.into(),
        title: format!("Song {name}"),
        artist: "Artist".into(),
        album: "Album".into(),
        duration_ms: Some(u64::from(SONG_SECS) * 1000),
        cover_url: None,
    }
}

fn open(link: &Arc<Link>, name: &str) -> Result<TrackDecoder, DecodeError> {
    let playable = Playable::from(&song(name).to_meta(Stream::new(link.clone())));
    TrackDecoder::open(&playable, RATE, 2)
}

/// The next block's start and first samples.
fn block(decoder: &mut TrackDecoder) -> Option<(u64, f32, f32, usize)> {
    match decoder.next_block(1) {
        DecodeStep::Block(block) => Some((
            block.start_ms,
            block.samples[0],
            block.samples[1],
            block.valid_frames,
        )),
        DecodeStep::Eof => None,
        DecodeStep::Error(error) => panic!("{error}"),
    }
}

#[test]
fn a_song_from_the_helper_plays_seeks_and_ends_like_a_file() {
    let (link, told) = fake_helper();
    let mut decoder = open(&link, "one").unwrap();
    assert!(decoder.capabilities().seekable);
    assert_eq!(decoder.capabilities().duration_ms, Some(3000));
    let mut frames = 0;
    while let Some((start, left, right, count)) = block(&mut decoder) {
        let seconds = frames as f32 / RATE as f32;
        assert!((left * 10.0 - seconds).abs() < 1e-3, "{left} at {seconds}");
        assert_eq!(right, -left);
        assert!(start.abs_diff((seconds * 1000.0) as u64) <= 1);
        frames += count;
    }
    assert_eq!(frames, (SONG_SECS * RATE) as usize, "not one frame is lost");

    // back into a song that has ended, and forward in one that plays
    for target in [1500, 2500, 700] {
        assert_eq!(decoder.seek_ms(target).unwrap(), target);
        let (start, left, ..) = block(&mut decoder).unwrap();
        assert_eq!(start, target);
        assert!(
            (left * 10_000.0 - target as f32).abs() < 1.0,
            "{left} after {target}"
        );
    }
    // another song: nothing of the old one is heard, and its end is told
    let mut other = open(&link, "two").unwrap();
    assert_eq!(block(&mut other).unwrap().1, 0.0);
    drop(decoder);
    assert!(
        block(&mut other).is_some(),
        "the old song's end stops only itself"
    );
    drop(other);
    let last = told.iter().find(|command| matches!(command, Command::Stop));
    assert!(last.is_some());
}

#[test]
fn a_song_that_fails_is_told_apart_from_a_service_that_fails() {
    let (link, _told) = fake_helper();
    let error = |name| open(&link, name).err().unwrap();
    assert!(
        matches!(error("gone"), DecodeError::Format(_)),
        "the next song may play"
    );
    assert!(matches!(error("refused"), DecodeError::Refused(text) if text.contains("Soloist")));
    assert!(open(&link, "one").is_ok(), "and the helper goes on");
}

#[test]
fn whoever_waits_for_a_song_stops_when_another_is_wanted() {
    let (link, _told) = fake_helper();
    let meta = song("silent").to_meta(Stream::new(link.clone()));
    let waiting = std::thread::spawn(move || TrackDecoder::open(&Playable::from(&meta), RATE, 2));
    std::thread::sleep(Duration::from_millis(50));
    let since = Instant::now();
    link.interrupt();
    let error = waiting.join().unwrap().err().unwrap();
    assert!(
        matches!(error, DecodeError::Http(HttpAudioError::Cancelled)),
        "{error}"
    );
    assert!(since.elapsed() < SECOND);
    assert!(open(&link, "one").is_ok());
}

#[test]
fn a_helper_that_ends_says_why() {
    for (last, expected) in [
        (
            Some(Event::Fatal("This account has no Premium".into())),
            "Premium",
        ),
        (None, "stopped"),
    ] {
        let (sound, mut out) = std::io::pipe().unwrap();
        let (_commands, input) = std::io::pipe().unwrap();
        let link = Link::for_test(sound, input);
        let meta = song("one").to_meta(Stream::new(link.clone()));
        let waiting =
            std::thread::spawn(move || TrackDecoder::open(&Playable::from(&meta), RATE, 2));
        std::thread::sleep(Duration::from_millis(20));
        if let Some(last) = last {
            last.write(&mut out).unwrap();
        }
        drop(out);
        let error = waiting.join().unwrap().err().unwrap();
        assert!(
            matches!(&error, DecodeError::Refused(text) if text.contains(expected)),
            "{error}"
        );
        assert!(!link.alive());
    }
    assert_eq!(FRAME_BYTES, 8);
}

// The Web API and the login

struct Request {
    line: String,
    token: String,
    body: String,
}

type Answer = (u16, &'static str, Value);

struct Server {
    url: String,
    dir: PathBuf,
}

impl Server {
    fn start(answer: impl Fn(&Request) -> Answer + Send + Sync + 'static) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mc-spotify-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let answer = Arc::new(answer);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let answer = answer.clone();
                std::thread::spawn(move || serve(stream, &*answer));
            }
        });
        Self { url, dir }
    }

    fn api(&self) -> Api {
        Api::at(self.url.clone(), self.url.clone(), self.store())
    }

    fn store(&self) -> Store {
        Store::new(&self.dir)
    }

    fn sign_in(&self, access: &str, expires_at: u64) {
        self.store()
            .save(&Session {
                client_id: "c".repeat(32),
                refresh_token: "refresh-0".into(),
                access_token: access.into(),
                expires_at,
                name: "User".into(),
                device_id: "d".repeat(32),
            })
            .unwrap();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn serve(mut stream: TcpStream, answer: &impl Fn(&Request) -> Answer) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap_or(0);
    let (mut length, mut token) = (0, String::new());
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
            break;
        }
        match header.split_once(':') {
            Some((name, value)) if name.eq_ignore_ascii_case("content-length") => {
                length = value.trim().parse().unwrap();
            }
            Some((name, value)) if name.eq_ignore_ascii_case("authorization") => {
                token = value.trim().replace("Bearer ", "");
            }
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let (status, headers, value) = answer(&Request {
        line: line.trim().trim_end_matches(" HTTP/1.1").into(),
        token,
        body: String::from_utf8(body).unwrap(),
    });
    let body = value.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn param(query: &str, name: &str) -> String {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

const FAR: u64 = 4_000_000_000;

fn track(id: &str) -> Value {
    json!({"id": id, "type": "track", "name": format!("Song {id}"), "duration_ms": 1000,
        "artists": [{"name": "A"}], "album": {"name": "B", "images": []}})
}

fn next(responses: &Receiver<SpResponse>) -> SpResponse {
    responses.recv_timeout(10 * SECOND).expect("an answer")
}

/// What a browser does with an address; the answer's first line.
fn browse(address: &str) -> String {
    let rest = address.strip_prefix("http://").unwrap();
    let (host, path) = rest.split_once('/').unwrap();
    let mut stream = TcpStream::connect(host).unwrap();
    write!(stream, "GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    line
}

#[test]
fn signing_in_goes_through_the_browser_and_is_kept_private() {
    let challenge = Arc::new(Mutex::new(String::new()));
    let expected = challenge.clone();
    let server = Server::start(move |request| {
        if request.line == "POST /api/token" {
            let digest = ring::digest::digest(
                &ring::digest::SHA256,
                param(&request.body, "code_verifier").as_bytes(),
            );
            let proof = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
            assert_eq!(proof, *expected.lock().unwrap(), "the code is ours");
            assert_eq!(param(&request.body, "code"), "the-code");
            let token = json!({"access_token": "a1", "refresh_token": "r1", "expires_in": 3600});
            return (200, "", token);
        }
        assert_eq!(
            (request.line.as_str(), request.token.as_str()),
            ("GET /me", "a1")
        );
        (200, "", json!({"id": "u1", "display_name": "Some One"}))
    });
    let (requests, responses) = worker::spawn_with(server.api(), server.dir.clone());
    requests
        .send(SpRequest::SignIn {
            client_id: "c".repeat(32),
            cancel: Arc::default(),
        })
        .unwrap();
    let SpResponse::LoginPage(page) = next(&responses) else {
        panic!("the page comes first");
    };
    let query = page.split_once('?').unwrap().1;
    *challenge.lock().unwrap() = param(query, "code_challenge");
    assert_eq!(param(query, "client_id"), "c".repeat(32));
    assert!(param(query, "scope").contains("streaming"));
    let redirect = param(query, "redirect_uri");
    assert!(redirect.starts_with("http://127.0.0.1:") && redirect.ends_with("/callback"));

    // others who knock: the browser's icon request, and a guessed answer
    assert!(browse(&redirect.replace("callback", "favicon.ico")).contains("404"));
    assert!(browse(&format!("{redirect}?code=evil&state=guess")).contains("404"));
    let state = param(query, "state");
    assert!(browse(&format!("{redirect}?code=the-code&state={state}")).contains("200"));
    assert!(matches!(next(&responses), SpResponse::SignedIn(name) if name == "Some One"));

    let session = server.store().load().unwrap();
    assert_eq!(
        (
            session.access_token.as_str(),
            session.refresh_token.as_str()
        ),
        ("a1", "r1")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(server.dir.join("spotify-session"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
    }
    requests.send(SpRequest::SignOut).unwrap();
    let until = Instant::now() + 5 * SECOND;
    while server.store().load().is_some() {
        assert!(Instant::now() < until, "signing out deletes the login");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn giving_up_or_refusing_ends_the_sign_in() {
    let server = Server::start(|_| panic!("nothing to ask"));
    let (requests, responses) = worker::spawn_with(server.api(), server.dir.clone());
    let begin = || {
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let client_id = "c".repeat(32);
        requests
            .send(SpRequest::SignIn {
                client_id,
                cancel: cancel.clone(),
            })
            .unwrap();
        let SpResponse::LoginPage(page) = next(&responses) else {
            panic!()
        };
        (page.split_once('?').unwrap().1.to_owned(), cancel)
    };
    let (_, cancel) = begin();
    cancel.store(true, Ordering::Release);
    let (query, _) = begin();
    let (redirect, state) = (param(&query, "redirect_uri"), param(&query, "state"));
    browse(&format!("{redirect}?error=access_denied&state={state}"));
    assert!(
        matches!(next(&responses), SpResponse::LoginFailed(text) if text.contains("not allowed"))
    );
    assert!(server.store().load().is_none());
}

#[test]
fn long_lists_come_in_pages_and_spotifys_pauses_are_kept() {
    let busy = AtomicUsize::new(0);
    let server = Server::start(move |request| match request.line.as_str() {
        "GET /me/tracks?limit=50&offset=0" => (
            200,
            "",
            json!({"items": [{"track": track("a")}, {"track": null}], "next": "more"}),
        ),
        "GET /me/tracks?limit=50&offset=50" if busy.fetch_add(1, Ordering::SeqCst) == 0 => {
            (429, "Retry-After: 1\r\n", json!({"error": {"status": 429}}))
        }
        "GET /me/tracks?limit=50&offset=50" => (
            200,
            "",
            json!({"items": [{"track": track("b")}], "next": null}),
        ),
        "GET /search?type=track&q=quota&limit=10&offset=0" => (
            429,
            "Retry-After: 7200\r\n",
            json!({"error": {"reason": "QUOTA_EXCEEDED"}}),
        ),
        "GET /search?type=track&q=a+%26+b&limit=10&offset=0" => (
            200,
            "",
            json!({"tracks": {"items": [track("c")], "next": null}}),
        ),
        "GET /playlists/p1?fields=id,name,owner(display_name),items(total)" => (
            200,
            "",
            json!({"id": "p1", "name": "List", "owner": {"display_name": "X"}, "items": {"total": 2}}),
        ),
        "GET /playlists/p1/items?limit=100&offset=0" => (
            200,
            "",
            json!({"items": [{"item": track("d")}, {"track": track("e")}], "next": null}),
        ),
        other => panic!("{other}"),
    });
    server.sign_in("a0", FAR);
    let (requests, responses) = worker::spawn_with(server.api(), server.dir.clone());
    let songs = |request: RequestId| {
        let (mut ids, since) = (Vec::new(), Instant::now());
        loop {
            match next(&responses) {
                SpResponse::Songs { request_id, page } => {
                    assert_eq!(request_id, request);
                    ids.extend(page.result?.into_iter().map(|song| song.id));
                    if page.last {
                        return Ok::<_, String>((ids, since.elapsed()));
                    }
                }
                SpResponse::Found { list, .. } => {
                    assert_eq!((list.id, list.track_count), ("p1".into(), 2))
                }
                _ => panic!(),
            }
        }
    };
    requests.send(SpRequest::Likes { request_id: 1 }).unwrap();
    let (ids, took) = songs(1).unwrap();
    assert_eq!(ids, ["a", "b"]);
    assert!(took >= SECOND, "waited as told: {took:?}");
    let search = |request_id, query: &str| SpRequest::Search {
        request_id,
        query: query.into(),
        playlists: false,
    };
    requests.send(search(2, "quota")).unwrap();
    assert!(songs(2).unwrap_err().contains("120 min"));
    requests.send(search(3, "a & b")).unwrap();
    assert_eq!(songs(3).unwrap().0, ["c"]);
    requests
        .send(search(4, "https://open.spotify.com/playlist/p1?si=x"))
        .unwrap();
    assert_eq!(songs(4).unwrap().0, ["d", "e"]);
}

#[test]
fn an_old_login_is_renewed_once_and_a_dead_one_ends() {
    let renewals = Arc::new(AtomicUsize::new(0));
    let (count, dead) = (renewals.clone(), Arc::new(Mutex::new(false)));
    let ended = dead.clone();
    let server = Server::start(move |request| {
        if request.line == "POST /api/token" {
            if *ended.lock().unwrap() {
                return (400, "", json!({"error": "invalid_grant"}));
            }
            let used = param(&request.body, "refresh_token");
            let round = count.fetch_add(1, Ordering::SeqCst);
            assert_eq!(used, format!("refresh-{round}"), "each one works once");
            let round = round + 1;
            let token = json!({"access_token": format!("a{round}"),
                "refresh_token": format!("refresh-{round}"), "expires_in": 3600});
            return (200, "", token);
        }
        if request.token == "a1" {
            return (401, "", json!({"error": {"status": 401}}));
        }
        (200, "", json!({"items": [], "next": null}))
    });
    server.sign_in("a0", 1);
    // two at once, as two windows of mcli: a1 is refused, a2 works
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| assert!(server.api().likes(0).is_ok()));
        }
    });
    assert_eq!(renewals.load(Ordering::SeqCst), 2);
    assert_eq!(server.store().load().unwrap().refresh_token, "refresh-2");

    *dead.lock().unwrap() = true;
    server.sign_in("a9", 1);
    assert_eq!(server.api().likes(0).err(), Some(ApiError::SignedOut));
    let (requests, responses) = worker::spawn_with(server.api(), server.dir.clone());
    requests.send(SpRequest::Likes { request_id: 1 }).unwrap();
    assert!(matches!(next(&responses), SpResponse::LoginOver));
    assert!(matches!(next(&responses), SpResponse::Songs { page, .. } if page.result.is_err()));
    assert!(
        server.store().load().is_none(),
        "the dead login is not tried again"
    );
}

// Soloist

/// A Soloist that does nothing by itself: the test says what it reports.
pub struct FakeSoloist {
    pub address: SocketAddr,
    pub say: Sender<Value>,
    pub commands: Receiver<Value>,
}

impl FakeSoloist {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (say, to_say) = unbounded::<Value>();
        let (heard, commands) = unbounded();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            socket
                .get_ref()
                .set_read_timeout(Some(Duration::from_millis(5)))
                .unwrap();
            loop {
                match to_say.try_recv() {
                    Ok(event) => {
                        let _ = socket.send(tungstenite::Message::text(event.to_string()));
                    }
                    Err(crossbeam_channel::TryRecvError::Disconnected) => return,
                    Err(_) => {}
                }
                match socket.read() {
                    Ok(tungstenite::Message::Text(text)) => {
                        let _ = heard.send(serde_json::from_str(&text).unwrap());
                    }
                    Err(tungstenite::Error::Io(_)) => {}
                    Err(_) => return,
                    Ok(_) => {}
                }
            }
        });
        Self {
            address,
            say,
            commands,
        }
    }

    pub fn log_in(&self) {
        let state = json!({"type": "auth_state", "logged_in": true, "is_active": false, "device_name": "mcli"});
        self.say.send(state).unwrap();
        self.expect("set_volume");
    }

    /// Skips to the next command of this name.
    pub fn expect(&self, name: &str) -> Value {
        let until = Instant::now() + 5 * SECOND;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let command = self
                .commands
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no {name}"));
            assert_eq!(command["type"], "command");
            if command["command"] == name {
                return command;
            }
        }
    }

    pub fn state(&self, name: &str, status: &str, position_ms: u64) {
        let moving = if status == "playing" { 1.0 } else { 0.0 };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        self.say
            .send(
                json!({"type": "playback_state", "status": status, "is_active": true,
                "item": {"uri": format!("spotify:track:{name}"),
                    "decorations": {"playback": {"duration_ms": 180_000}}},
                "position": {"position_ms": position_ms, "timestamp_ms": now, "speed": moving}}),
            )
            .unwrap();
    }
}

fn wait(what: &str, ready: impl Fn() -> bool) {
    let until = Instant::now() + 5 * SECOND;
    while !ready() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn open_command(name: &str, request_id: RequestId, resume_ms: Option<u64>) -> AudioCommand {
    AudioCommand::Open {
        playable: Playable::from(&song(name).to_meta(Stream::default())),
        autoplay: true,
        resume_ms,
        request_id,
        stream_open: None,
    }
}

fn event(soloist: &Soloist) -> AudioEvent {
    soloist.events.recv_timeout(5 * SECOND).expect("an event")
}

fn ahead(name: &str, token: RequestId, queue_revision: u64) -> AudioCommand {
    let mut queue = crate::core::queue::QueueState::default();
    queue.replace(vec![(1, crate::core::queue::QueueSource::Local)], 0);
    let entry_id = queue.current().unwrap().id;
    AudioCommand::PrimeNext {
        playable: Some(Playable::from(&song(name).to_meta(Stream::default()))),
        transition: Some(QueueTransition {
            token,
            entry_id,
            queue_revision,
        }),
    }
}

#[test]
fn soloist_waits_to_be_picked_and_then_plays_seeks_and_pauses() {
    let fake = FakeSoloist::start();
    let soloist = Soloist::at(fake.address);
    fake.say
        .send(json!({"type": "auth_state", "logged_in": false}))
        .unwrap();
    wait("says that nobody picked it", || soloist.unpaired());
    soloist
        .commands
        .send(open_command("one", 7, Some(30_000)))
        .unwrap();
    assert!(
        fake.commands
            .recv_timeout(Duration::from_millis(150))
            .is_err(),
        "no use before"
    );
    assert_eq!(soloist.snapshot().state, TransportState::Buffering);

    fake.log_in();
    assert_eq!(fake.expect("play")["uri"], "spotify:track:one");
    // the song from before, still reported
    fake.state("one", "playing", 0);
    assert!(matches!(
        event(&soloist),
        AudioEvent::Opened { request_id: 7 }
    ));
    assert_eq!(fake.expect("seek")["position_ms"], 30_000);
    fake.state("one", "playing", 30_000);
    wait("the position runs", || {
        (30_100..31_000).contains(&soloist.snapshot().position_ms)
    });
    assert_eq!(soloist.snapshot().duration_ms, Some(180_000));
    assert!(!soloist.unpaired());

    soloist
        .commands
        .send(AudioCommand::Seek {
            target_ms: 60_000,
            request_id: 8,
        })
        .unwrap();
    assert_eq!(fake.expect("seek")["position_ms"], 60_000);
    fake.say
        .send(json!({"type": "command_result", "command": "seek"}))
        .unwrap();
    assert!(
        matches!(event(&soloist), AudioEvent::SeekCompleted { request_id: 8, actual_ms } if actual_ms >= 60_000)
    );

    soloist
        .commands
        .send(AudioCommand::SetPaused(true))
        .unwrap();
    fake.expect("pause");
    fake.state("one", "paused", 61_000);
    wait("paused", || {
        soloist.snapshot().state == TransportState::Paused
    });
    assert_eq!(soloist.snapshot().position_ms, 61_000);
    soloist.commands.send(AudioCommand::SetVolume(0.3)).unwrap();
    assert_eq!(fake.expect("set_volume")["volume"], 30);
    soloist.commands.send(AudioCommand::Stop).unwrap();
    fake.expect("pause");
    wait("stopped", || soloist.snapshot().track_id.is_none());
    assert!(soloist.events.is_empty());
}

#[test]
fn soloist_goes_on_to_the_next_song_only_if_the_queue_is_unchanged() {
    let fake = FakeSoloist::start();
    let soloist = Soloist::at(fake.address);
    fake.log_in();
    soloist.set_queue_revision(1);
    soloist.commands.send(open_command("one", 1, None)).unwrap();
    fake.expect("play");
    fake.state("one", "playing", 0);
    event(&soloist);
    soloist.commands.send(ahead("two", 5, 1)).unwrap();
    assert!(
        fake.commands
            .recv_timeout(Duration::from_millis(150))
            .is_err(),
        "not this early"
    );
    fake.state("one", "playing", 175_000);
    assert_eq!(fake.expect("add_to_queue")["uri"], "spotify:track:two");
    fake.state("two", "playing", 0);
    assert!(
        matches!(event(&soloist), AudioEvent::TrackChanged { transition, track_id }
        if transition.token == 5 && track_id == song("two").track_id())
    );
    assert!(soloist.transition_consumed(5));
    assert_eq!(soloist.snapshot().track_id, Some(song("two").track_id()));

    // the queue changes after "three" was handed over: it must not play
    soloist.commands.send(ahead("three", 6, 1)).unwrap();
    fake.state("two", "playing", 176_000);
    assert_eq!(fake.expect("add_to_queue")["uri"], "spotify:track:three");
    soloist.set_queue_revision(2);
    fake.state("three", "playing", 0);
    fake.expect("pause");
    assert!(
        matches!(event(&soloist), AudioEvent::Ended { track_id, .. } if track_id == song("two").track_id())
    );
    assert!(!soloist.transition_consumed(6));

    // Spotify's own "similar songs" after the last one are not wanted either
    soloist
        .commands
        .send(open_command("four", 2, None))
        .unwrap();
    fake.expect("play");
    fake.state("three", "paused", 100);
    fake.state("four", "playing", 0);
    assert!(matches!(
        event(&soloist),
        AudioEvent::Opened { request_id: 2 }
    ));
    fake.state("similar", "playing", 0);
    fake.expect("pause");
    assert!(matches!(
        event(&soloist),
        AudioEvent::Ended { request_id: 2, .. }
    ));
}

#[test]
fn soloist_that_goes_away_or_refuses_is_reported() {
    let fake = FakeSoloist::start();
    let soloist = Soloist::at(fake.address);
    fake.log_in();
    soloist.commands.send(open_command("one", 1, None)).unwrap();
    fake.expect("play");
    fake.say
        .send(json!({"type": "error", "message": "premium required"}))
        .unwrap();
    assert!(
        matches!(event(&soloist), AudioEvent::SourceFailed { error: DecodeError::Refused(text), request_id: 1, .. }
        if text.contains("premium required"))
    );
    assert!(soloist.alive());

    soloist.commands.send(open_command("two", 2, None)).unwrap();
    fake.expect("play");
    fake.state("two", "playing", 0);
    assert!(matches!(
        event(&soloist),
        AudioEvent::Opened { request_id: 2 }
    ));
    drop(fake);
    assert!(matches!(
        event(&soloist),
        AudioEvent::SourceFailed {
            error: DecodeError::Refused(_),
            request_id: 2,
            ..
        }
    ));
    assert!(!soloist.alive());
    assert_eq!(soloist.snapshot().state, TransportState::Stopped);
}
