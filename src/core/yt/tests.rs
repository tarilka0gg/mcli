//! Everything against a stand-in on the loopback: nothing here asks YouTube
//! or SoundCloud, and no real login is touched.

use super::api::Client;
use super::elsewhere::{Finder, Opened, Version};
use super::login::{Session, Source, Store};
use super::model::tests::{found, row};
use super::streams::Streams;
use super::worker::{YtRequest, YtResponse, spawn_with};
use crate::core::sc::api::ScApi;
use crate::core::sc::model::ScTrackItem;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Asked {
    pub path: String,
    pub cookie: String,
    pub authorization: String,
    pub body: Value,
}

type Answers = dyn Fn(&Asked) -> (u16, Value) + Send + Sync;

pub struct Fake {
    pub url: String,
    pub dir: PathBuf,
    log: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    pub fn new(answers: impl Fn(&Asked) -> (u16, Value) + Send + Sync + 'static) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("mc-yt-{}-{number}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let (answers, seen): (Arc<Answers>, _) = (Arc::new(answers), log.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (answers, seen) = (answers.clone(), seen.clone());
                std::thread::spawn(move || serve(&stream, &*answers, &seen));
            }
        });
        Self { url, dir, log }
    }

    /// What was asked for since the last time.
    fn log(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    fn finder(&self) -> Finder {
        Finder::with(Client::at(&self.url), Streams::at(&self.url), self.dir.join("picks"))
    }

    fn soundcloud(&self, login: bool) -> ScApi {
        // a token that has no end written in it is not renewed
        let mut api = ScApi::new(self.dir.join("cache"), login.then(|| "token".to_owned()));
        api.set_client_id("abc123");
        api.api_base = self.url.clone();
        api
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn serve(stream: &TcpStream, answers: &Answers, log: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    let _ = reader.read_line(&mut first);
    let mut asked = Asked {
        path: first.split(' ').nth(1).unwrap_or_default().to_owned(),
        cookie: String::new(),
        authorization: String::new(),
        body: Value::Null,
    };
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        let Some((name, value)) = line.trim().split_once(": ") else {
            continue;
        };
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.parse().unwrap_or(0),
            "cookie" => asked.cookie = value.to_owned(),
            "authorization" => asked.authorization = value.to_owned(),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    asked.body = serde_json::from_slice(&body).unwrap_or_default();
    let what = ["query", "browseId", "continuation", "videoId"]
        .iter()
        .find_map(|name| asked.body[name].as_str());
    let path = asked.path.split('?').next().unwrap_or_default();
    log.lock().unwrap().push(format!(
        "{} {}",
        path.trim_start_matches("/youtubei/v1/"),
        what.unwrap_or_default()
    ));
    let (status, answer) = if asked.path == "/sw.js_data" {
        let mut client = vec![Value::Null; 13];
        client.push(json!("visitor"));
        (200, json!([[0, 0, [[client]]]]))
    } else {
        answers(&asked)
    };
    let answer = match asked.path.as_str() {
        "/sw.js_data" => format!(")]}}'\n{answer}"),
        _ => answer.to_string(),
    };
    let _ = write!(
        &*stream,
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    );
}

const OFFICIAL: &str = "MUSIC_VIDEO_TYPE_ATV";
const VIDEO: &str = "MUSIC_VIDEO_TYPE_UGC";

fn sound(id: &str) -> Value {
    json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"title": "T", "author": "A", "lengthSeconds": "231"},
        "streamingData": {"adaptiveFormats": [
            {"mimeType": "audio/webm; codecs=\"opus\"", "url": id, "bitrate": 130_000}
        ]}
    })
}

fn locked_song() -> Value {
    json!({
        "id": 5, "title": "Starboy (feat. Daft Punk)", "user": {"username": "LabelRecords"},
        "duration": 30_000, "full_duration": 230_500, "policy": "SNIP",
        "publisher_metadata": {"artist": "The Weeknd", "isrc": "USUG11600976", "explicit": true},
        "media": {"transcodings": [
            {"url": "x", "snipped": true, "format": {"protocol": "progressive", "mime_type": "audio/mpeg"}}
        ]}
    })
}

fn item() -> ScTrackItem {
    crate::core::sc::api::parse_track(&locked_song()).unwrap()
}

fn is_video_search(asked: &Asked) -> bool {
    asked.body["params"].as_str().is_some_and(|filter| filter.starts_with("EgWKAQIQ"))
}

/// Two official uploads, the first of which cannot be played, and a video.
fn youtube(asked: &Asked) -> (u16, Value) {
    if asked.path.starts_with("/tracks/") {
        return (200, locked_song());
    }
    if asked.path.contains("/player") {
        let id = asked.body["videoId"].as_str().unwrap();
        return (200, match id {
            "gone" => json!({"playabilityStatus": {"status": "ERROR", "reason": "gone"}}),
            _ => sound(id),
        });
    }
    let about = "The Weeknd • Starboy • 3:51";
    (200, found(if is_video_search(asked) {
        vec![
            row("film", "The Weeknd - Starboy ft. Daft Punk (Official Video)", "Somebody • 1B views • 4:04", VIDEO),
            row("fast", "Starboy (Sped Up)", "Somebody • 1M views • 3:50", VIDEO),
        ]
    } else {
        vec![
            row("remix", "Starboy (Kygo Remix)", about, OFFICIAL),
            row("gone", "Starboy (feat. Daft Punk)", about, OFFICIAL),
            row("right", "Starboy (feat. Daft Punk)", about, OFFICIAL),
        ]
    }))
}

fn played(result: Result<Opened, String>) -> String {
    match result {
        Ok(Opened::YouTube { song, stream, why }) => {
            assert_eq!(song.id, stream.url);
            assert!(why.ends_with("30-second preview without Go+"), "{why}");
            song.id
        }
        Ok(Opened::SoundCloud(_)) => panic!("SoundCloud does not play it"),
        Err(message) => format!("error: {message}"),
    }
}

#[test]
fn a_locked_song_plays_from_youtube_and_the_picked_version_is_kept() {
    let fake = Fake::new(youtube);
    let (mut finder, mut api) = (fake.finder(), fake.soundcloud(false));
    let item = item();
    assert!(item.locked);
    let mut open = |finder: &mut Finder, version: Version| {
        played(finder.open(&mut api, &item, &version))
    };
    assert_eq!(open(&mut finder, Version::Any), "right");
    assert!(fake.log().contains(&"search The Weeknd Starboy (feat. Daft Punk)".to_owned()));
    assert_eq!(open(&mut finder, Version::Any), "right");
    assert!(!fake.log().iter().any(|line| line.starts_with("search")), "known by now");

    let refused = open(&mut finder, Version::SoundCloudOnly);
    assert!(refused.starts_with("error: ") && refused.contains("Go+"), "{refused}");
    assert!(!fake.log().iter().any(|line| line.starts_with("player")));

    // the longer video is only for who asks; then round to the first again
    assert_eq!(open(&mut finder, Version::Another("right".into())), "film");
    let mut later = fake.finder();
    fake.log();
    assert_eq!(open(&mut later, Version::Any), "film");
    assert!(!fake.log().iter().any(|line| line.starts_with("search")));
    assert_eq!(open(&mut later, Version::Another("film".into())), "right");
    assert_eq!(open(&mut later, Version::Any), "right");
}

#[test]
fn when_youtube_asks_for_a_pause_it_gets_one() {
    let fake = Fake::new(|asked| match asked.path.starts_with("/tracks/") {
        true => (200, locked_song()),
        false => (403, json!({})),
    });
    let mut finder = fake.finder();
    let mut api = fake.soundcloud(false);
    for _ in 0..3 {
        let refused = played(finder.open(&mut api, &item(), &Version::Any));
        assert!(refused.contains("without Go+ · YouTube asks for a pause"), "{refused}");
    }
    let searches = fake.log().iter().filter(|line| line.starts_with("search")).count();
    assert_eq!(searches, 1);

    // a song found before needs no search
    let known = r#"{"5": {"id": "right", "title": "T", "artist": "A"}}"#;
    std::fs::write(fake.dir.join("picks"), known).unwrap();
    let fake_sound = Fake::new(youtube);
    let mut finder =
        Finder::with(Client::at(&fake.url), Streams::at(&fake_sound.url), fake.dir.join("picks"));
    assert_eq!(played(finder.open(&mut api, &item(), &Version::Any)), "right");
}

#[test]
fn a_song_that_is_not_there_is_not_replaced_by_another() {
    let fake = Fake::new(|asked| {
        if asked.path.starts_with("/tracks/") {
            return (200, locked_song());
        }
        let wrong = row("cover", "Starboy", "Boyce Avenue • Covers • 3:51", OFFICIAL);
        (200, found(vec![wrong]))
    });
    let mut finder = fake.finder();
    let mut api = fake.soundcloud(false);
    let refused = played(finder.open(&mut api, &item(), &Version::Any));
    assert!(refused.contains("without Go+ · not found on YouTube either"), "{refused}");
    let searches = fake.log().iter().filter(|line| line.starts_with("search")).count();
    assert_eq!(searches, 3, "by name, by number, among the videos");
    let none = played(finder.open(&mut api, &item(), &Version::Another("x".into())));
    assert!(none.contains("no other version"), "{none}");
}

#[test]
fn what_a_login_gets_encrypted_is_asked_for_as_a_visitor() {
    let fake = Fake::new(|asked| {
        if asked.path.starts_with("/tracks/") {
            let signed_in = asked.authorization.starts_with("OAuth");
            let protocol = if signed_in { "ctr-encrypted-hls" } else { "progressive" };
            let base = "http://unused.example/stream";
            return (200, json!({"id": 5, "title": "Song", "policy": "ALLOW", "media": {"transcodings": [
                {"url": base, "format": {"protocol": protocol, "mime_type": "audio/mpeg"}}
            ]}}));
        }
        (500, json!({}))
    });
    let mut api = fake.soundcloud(true);
    let song = ScTrackItem { locked: false, ..item() };
    // the address of the plain stream leads nowhere here, but it is that far
    let error = api.resolve_audio(&song).unwrap_err();
    assert!(!error.contains("encrypted"), "{error}");
    let tracks = fake.log().iter().filter(|line| line.starts_with("/tracks/5")).count();
    assert_eq!(tracks, 2);
}

fn login(dir: &std::path::Path, key: &str) -> Source {
    let path = dir.join("cookies.txt");
    let line = format!(".youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\t{key}\n");
    std::fs::write(&path, line).unwrap();
    Source::File(path)
}

#[test]
fn the_tab_lists_what_the_account_has_with_a_login_that_is_read_again() {
    let signed_out = || json!({"responseContext": {"serviceTrackingParams": [
        {"params": [{"key": "logged_in", "value": "0"}]}
    ]}});
    let fake = Fake::new(move |asked| {
        if asked.path.contains("accounts_list") {
            let first = asked.cookie == "SAPISID=new" || asked.cookie == "SAPISID=old";
            return if first {
                (200, json!({"x": [{"accountItem": {"isSelected": true, "accountName": {"simpleText": "Me"}}}]}))
            } else {
                (401, json!({}))
            };
        }
        if asked.cookie != "SAPISID=new" || !asked.authorization.starts_with("SAPISIDHASH ") {
            return (200, signed_out());
        }
        let songs = |id: &str, next: Option<&str>| {
            let mut rows = vec![row(id, id, "Artist", OFFICIAL)];
            rows.extend(next.map(|next| json!({"continuationItemRenderer": {
                "continuationEndpoint": {"continuationCommand": {"token": next}}
            }})));
            json!({"musicPlaylistShelfRenderer": {"contents": rows}})
        };
        let name = ["browseId", "continuation"].iter().find_map(|name| asked.body[name].as_str());
        (200, match name {
            Some("VLLM") => songs("one", Some("p2")),
            Some("p2") => songs("two", Some("p3")),
            Some("p3") => songs("three", None),
            _ => json!({}),
        })
    });
    let store = || Store::new(&fake.dir);
    let (requests, responses) =
        spawn_with(Client::at(&fake.url), Streams::at(&fake.url), store());
    let next = || responses.recv_timeout(Duration::from_secs(5)).unwrap();

    requests.send(YtRequest::Look(login(&fake.dir, "wrong"))).unwrap();
    let YtResponse::Accounts(_, Err(message)) = next() else { panic!() };
    assert!(message.contains("did not accept"), "{message}");

    requests.send(YtRequest::Look(login(&fake.dir, "old"))).unwrap();
    let YtResponse::Accounts(source, Ok(accounts)) = next() else { panic!() };
    assert_eq!(accounts[0].name, "Me");
    let session = Session { source, slot: 0, name: "Me".into() };
    requests.send(YtRequest::SignIn(session)).unwrap();
    assert!(matches!(next(), YtResponse::SignedIn(Ok(name)) if name == "Me"));
    assert_eq!(store().load().unwrap().name, "Me");

    // YouTube has forgotten the old cookies, and there are no newer ones
    requests.send(YtRequest::Likes { request_id: 1 }).unwrap();
    let YtResponse::Songs { page, .. } = next() else { panic!() };
    assert!(page.last && page.result.unwrap_err().contains("did not accept"));

    login(&fake.dir, "new");
    requests.send(YtRequest::Likes { request_id: 2 }).unwrap();
    let mut names = Vec::new();
    loop {
        let YtResponse::Songs { request_id: 2, page } = next() else { panic!() };
        assert_eq!(page.first, names.is_empty());
        names.extend(page.result.unwrap().into_iter().map(|song| song.title));
        if page.last {
            break;
        }
    }
    assert_eq!(names, ["one", "two", "three"]);

    requests.send(YtRequest::SignOut).unwrap();
    requests.send(YtRequest::Likes { request_id: 3 }).unwrap();
    next();
    assert!(store().load().is_none());
    assert!(!fake.log().is_empty());
}

/// How many locked songs of these searches are found, and whether they sound:
/// `MUSIC_YT_LIVE='drake;daft punk' cargo test live_locked -- --ignored --nocapture`
#[test]
#[ignore = "asks the real SoundCloud and YouTube, as a visitor"]
fn live_locked_songs_are_found_and_sound() {
    use crate::core::audio::decode::{DecodeStep, TrackDecoder};
    use crate::core::types::Playable;
    let searches = std::env::var("MUSIC_YT_LIVE").unwrap_or_else(|_| "daft punk".into());
    let most: usize = std::env::var("MUSIC_YT_MOST").map_or(6, |most| most.parse().unwrap());
    let dir = std::env::temp_dir().join(format!("mc-yt-live-{}", std::process::id()));
    std::thread::scope(|scope| {
        for query in searches.split(';') {
            let dir = &dir;
            scope.spawn(move || {
                let mut api = ScApi::new(dir.join("cache"), None);
                let mut finder = Finder::new(dir.join(format!("picks-{query}")));
                let songs = api.search_tracks(query).unwrap();
                for item in songs.into_iter().filter(|item| item.locked).take(most) {
                    let name = format!("{} — {} [{}]", item.artist, item.title, item.duration_ms.unwrap_or(0) / 1000);
                    let started = std::time::Instant::now();
                    let (song, stream) = match finder.open(&mut api, &item, &Version::Any) {
                        Ok(Opened::YouTube { song, stream, .. }) => (song, stream),
                        Ok(Opened::SoundCloud(_)) => {
                            eprintln!("OPEN  {name}");
                            continue;
                        }
                        Err(error) => {
                            eprintln!("NONE  {name}: {error}");
                            continue;
                        }
                    };
                    let took = started.elapsed().as_millis();
                    let meta = song.to_meta(stream);
                    let half = meta.duration_ms.unwrap() / 2;
                    let playable = Playable::from(&meta);
                    let mut decoder = match TrackDecoder::open(&playable, 48_000, 2) {
                        Ok(decoder) => decoder,
                        Err(error) => {
                            let at = std::time::Instant::now();
                            while TrackDecoder::open(&playable, 48_000, 2).is_err() && at.elapsed().as_secs() < 8 {
                                std::thread::sleep(Duration::from_millis(250));
                            }
                            eprintln!("LATE  {name}: {error}; same address works after {} ms", at.elapsed().as_millis());
                            continue;
                        }
                    };
                    let landed = decoder.seek_ms(half).unwrap();
                    assert!(landed.abs_diff(half) < 1_000, "{landed} {half}");
                    let mut loudest = 0.0_f32;
                    for _ in 0..200 {
                        match decoder.next_block(0) {
                            DecodeStep::Block(block) => {
                                let samples = block.samples.iter().map(|sample| sample.abs());
                                loudest = loudest.max(samples.fold(0.0, f32::max));
                            }
                            DecodeStep::Eof => break,
                            DecodeStep::Error(error) => panic!("{name}: {error}"),
                        }
                    }
                    eprintln!(
                        "{} {name} -> {} — {} [{}] {} {took} ms, loudest {loudest:.2}",
                        if song.official { "SONG " } else { "VIDEO" },
                        song.artist, song.title, song.duration_ms.unwrap_or(0) / 1000, meta.codec,
                    );
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&dir);
}
