use super::api::{Client, Place, parse_lyrics};
use super::login::{Login, Proof, Store, has_login, is_converted, same_for, servers};
use super::model::{Kind, SubList, SubRow, SubSong};
use super::worker::{self, SubRequest, SubResponse};
use crate::core::lyrics::LyricsState;
use crate::core::stream::http_source::tests::{Server, response};
use crate::core::types::TrackSource;
use serde_json::{Value, json};

pub fn song(id: &str, format: &str) -> SubSong {
    SubSong {
        server: "https://music.test".into(),
        id: id.into(),
        title: format!("Song {id}"),
        artist: "Artist".into(),
        album: "Album".into(),
        duration_ms: Some(200_000),
        cover: Some("al-1".into()),
        format: format.into(),
        kbps: Some(900),
        bit_depth: Some(24),
        sample_rate: Some(96_000),
    }
}

pub fn login() -> Login {
    Login { server: "https://music.test".into(), user: "me".into(), proof: Proof::token("sesame") }
}

fn answer(mut body: Value) -> Vec<u8> {
    body["status"] = json!("ok");
    let body = json!({"subsonic-response": body}).to_string();
    response("200 OK", "Content-Type: application/json\r\n", body.as_bytes())
}

fn refuse(code: u64) -> Vec<u8> {
    let error = json!({"code": code, "message": "no"});
    let body = json!({"subsonic-response": {"status": "failed", "error": error}}).to_string();
    response("200 OK", "Content-Type: application/json\r\n", body.as_bytes())
}

fn base(server: &Server) -> String {
    server.url.trim_end_matches("/audio").to_owned()
}

#[test]
fn a_pasted_address_leads_to_the_server() {
    assert_eq!(servers(" music.test ").unwrap(), ["https://music.test", "http://music.test"]);
    assert_eq!(servers("192.168.1.5:4533").unwrap()[1], "http://192.168.1.5:4533");
    assert_eq!(servers("https://music.test/app/#/login").unwrap(), ["https://music.test"]);
    assert_eq!(servers("http://music.test:80/airsonic/rest/").unwrap(), ["http://music.test/airsonic"]);
    for wrong in ["", "ftp://music.test", "https://me:secret@music.test", "not an address"] {
        let error = servers(wrong).unwrap_err();
        assert!(!error.contains("secret"), "{error}");
    }
}

#[test]
fn the_password_itself_is_not_sent_or_kept() {
    let login = Login { server: "https://x.test/m".into(), user: "a&b".into(), proof: Proof::token("sesame") };
    let Proof::Token { salt, token } = &login.proof else { panic!() };
    assert_eq!((salt.len(), token.len()), (16, 32));
    let address = login.address("stream", &[("id", "1 2"), ("format", "raw")]);
    assert!(address.starts_with("https://x.test/m/rest/stream.view?u=a%26b&t="), "{address}");
    assert!(address.ends_with("&v=1.13.0&c=mcli&f=json&id=1+2&format=raw"), "{address}");
    assert!(has_login(&address) && !is_converted(&address));
    let lyrics = same_for(&address, "getLyricsBySongId").unwrap();
    assert!(lyrics.contains("/m/rest/getLyricsBySongId.view?") && lyrics.contains("&id=1+2"));
    assert!(!has_login("https://i.ytimg.com/vi/x/hqdefault.jpg?t=1"));
    assert!(!crate::core::diagnostics::redact(&address).contains(&**token));
    assert_eq!(login.name(), "a&b @ x.test/m");

    let dir = std::env::temp_dir().join(crate::core::unique());
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::new(&dir);
    store.save(&login).unwrap();
    assert!(Store::new(&dir).load() == Some(login));
    let saved = std::fs::read_to_string(dir.join("subsonic-session")).unwrap();
    assert!(!saved.contains("sesame"));
    store.clear();
    assert!(store.load().is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The example of the API's description.
#[test]
fn the_token_is_the_one_servers_expect() {
    use symphonia::core::{checksum::Md5, io::Monitor};
    let mut md5 = Md5::default();
    md5.process_buf_bytes(b"sesame");
    md5.process_buf_bytes(b"c19b2d");
    let token: String = md5.md5().iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(token, "26719a1196d2a940705a59634eb18eab");
}

#[test]
fn sign_in_tries_the_hash_then_the_password_and_takes_an_api_key() {
    // as Airsonic: the same error for a wrong password and for no hashes
    let server = Server::start(|request| match request {
        _ if request.contains("p=enc%3A736573616d65") => answer(json!({})),
        _ if request.contains("&t=") => refuse(41),
        _ if request.contains("tokenInfo") => answer(json!({"tokenInfo": {"username": "me"}})),
        _ if request.contains("apiKey=good") => answer(json!({})),
        _ if request.contains("apiKey=") => refuse(44),
        _ if request.contains("u=") => refuse(40),
        _ => refuse(10),
    });
    let client = Client::default();
    let login = client.sign_in(&base(&server), "me", "sesame").unwrap();
    assert!(matches!(&login.proof, Proof::Password(password) if password == "sesame"));
    assert!(!server.requests()[0].contains("u="), "nothing of the login goes to an unknown server");
    let Err(error) = client.sign_in(&base(&server), "me", "wrong") else { panic!() };
    assert_eq!(error, "Wrong user or password");
    let login = client.sign_in(&base(&server), " ", " good ").unwrap();
    assert!(login.user == "me" && login.proof == Proof::ApiKey("good".into()));
    assert!(!login.address("ping", &[]).contains("u="), "a user beside the key is an error");
    let Err(error) = client.sign_in(&base(&server), "", "bad") else { panic!() };
    assert!(error.contains("API key"), "{error}");
}

#[test]
fn what_is_no_music_server_is_told_apart() {
    let page = Server::start(|_| response("200 OK", "Content-Type: text/html\r\n", b"<html>"));
    let missing = Server::start(|_| response("404 Not Found", "", b"no"));
    let client = Client::default();
    for server in [&page, &missing] {
        let Err(error) = client.sign_in(&base(server), "me", "sesame") else { panic!() };
        assert!(error.starts_with("There is no Subsonic server"), "{error}");
        assert!(server.requests().iter().all(|request| !request.contains("t=")));
    }
    let Err(error) = client.sign_in("http://127.0.0.1:1", "me", "sesame") else { panic!() };
    assert!(error.starts_with("Nothing answers"), "{error}");
}

#[test]
fn a_redirect_is_followed_once_and_kept() {
    let server = Server::start(|_| refuse(10));
    let to = format!("Location: {}/music/rest/ping.view?v=1\r\n", base(&server));
    let old = Server::start(move |_| response("301 Moved Permanently", &to, b""));
    let login = Client::default().sign_in(&base(&old), "me", "sesame");
    assert!(login.is_err(), "the fake server refuses everybody");
    assert_eq!(old.requests().len(), 1, "the login went straight to the new place");
    assert!(server.requests()[1].starts_with("GET /music/rest/ping.view?u=me"));
}

#[test]
fn answers_become_rows_whatever_the_server_makes_of_them() {
    let server = Server::start(|request| match request {
        _ if request.contains("search3") => answer(json!({"searchResult3": {
            "artist": [{"id": "ar-1", "name": "Aster", "albumCount": 1}],
            // no brackets around a single one, and numbers as ids
            "album": {"id": 5, "name": "First", "artist": "Aster", "year": 2005, "songCount": 8},
            "song": [
                {"id": 7, "title": "One", "artist": "Aster", "duration": 40, "suffix": "FLAC",
                 "bitRate": 900, "bitDepth": 24, "samplingRate": 96000, "coverArt": "al-5"},
                {"id": "8", "title": "A film", "isVideo": true},
                {"title": "nothing to play it by"},
                {"id": "9", "title": "", "suffix": "wma"}
            ]}})),
        _ if request.contains("getPlaylists") => answer(json!({"playlists": {}})),
        _ if request.contains("getArtists") => answer(json!({"artists": {"index": [
            {"name": "A", "artist": [{"id": "1", "name": "Aster"}]},
            {"name": "B", "artist": [{"id": "2", "name": "Borealis", "albumCount": 3}]}]}})),
        _ => refuse(70),
    });
    let login = Login { server: base(&server), ..login() };
    let client = Client::default();
    let page = |place: &Place| client.page(&login, place, 0).map(|page| page.rows);
    let rows = page(&Place::Search("a & b".into())).unwrap();
    assert!(server.requests()[0].contains("query=a+%26+b"));
    let [SubRow::List(artist), SubRow::List(album), SubRow::Song(one), SubRow::Song(other)] = &rows[..]
    else {
        panic!("{rows:?}")
    };
    assert_eq!((artist.kind, artist.info.as_str()), (Kind::Artist, "1 album"));
    assert_eq!((album.id.as_str(), album.artist.as_str()), ("5", "Aster"));
    assert_eq!(album.info, "2005 · 8 songs");
    assert_eq!((one.id.as_str(), one.format.as_str(), one.duration_ms), ("7", "flac", Some(40_000)));
    assert_eq!((other.title.as_str(), other.converted()), ("Untitled", true));
    assert!(page(&Place::Playlists).unwrap().is_empty());
    assert_eq!(page(&Place::Artists).unwrap().len(), 2);
    let gone = SubList { kind: Kind::Album, ..album.clone() };
    assert_eq!(page(&Place::In(gone)).unwrap_err(), "The server says: no");
}

#[test]
fn a_song_plays_as_it_is_or_converted() {
    let meta = song("7", "flac").to_meta(&login());
    assert_eq!(meta.quality_badge(), "FLAC 24/96");
    let TrackSource::HttpVod { url, ext, cover_url: Some(cover), .. } = &meta.source else { panic!() };
    assert!(url.ends_with("&id=7&format=raw") && ext == "flac" && !is_converted(url));
    assert!(cover.contains("/rest/getCoverArt.view?") && cover.contains("&id=al-1"));
    assert!(!format!("{meta:?}").contains("&t="), "{meta:?}");

    let meta = song("8", "ape").to_meta(&login());
    assert_eq!(meta.quality_badge(), "APE AS MP3");
    let TrackSource::HttpVod { url, ext, .. } = &meta.source else { panic!() };
    assert!(url.ends_with("&format=mp3&maxBitRate=320") && ext == "mp3" && is_converted(url));

    let elsewhere = SubSong { server: "https://other.test".into(), ..song("7", "flac") };
    assert_ne!(elsewhere.track_id(), song("7", "flac").track_id());
}

#[test]
fn lyrics_with_times_are_chosen_and_moved_by_the_offset() {
    let plain = json!({"synced": false, "line": [{"value": "la"}, {"value": "la la"}]});
    let timed = json!({"synced": true, "offset": 500, "line": [
        {"start": 300, "value": "early"}, {"start": 2500, "value": "late"}]});
    let Some(LyricsState::Synced { lines, .. }) = parse_lyrics(&json!([plain, timed])) else { panic!() };
    let times: Vec<_> = lines.iter().map(|line| (line.time_ms, line.text.as_str())).collect();
    assert_eq!(times, [(0, "early"), (2_000, "late")]);
    let Some(LyricsState::Plain { lines, .. }) = parse_lyrics(&json!([plain])) else { panic!() };
    assert_eq!(lines, ["la", "la la"]);
    assert!(parse_lyrics(&json!([])).is_none() && parse_lyrics(&Value::Null).is_none());
    assert!(parse_lyrics(&json!([{"synced": false, "line": [{"value": " "}]}])).is_none());
}

/// Albums come in pages until there are no more, or the server repeats itself.
#[test]
fn long_lists_come_page_by_page() {
    for stuck in [false, true] {
        let server = Server::start(move |request| {
            let offset = request.split("offset=").nth(1).and_then(|rest| {
                rest.split(['&', ' ']).next().unwrap().parse::<u64>().ok()
            });
            let from = if stuck { 0 } else { offset.unwrap() };
            let albums: Vec<_> = (from..(from + 3).min(7)).map(|id| json!({"id": id, "name": id})).collect();
            answer(json!({"albumList2": {"album": albums}}))
        });
        let dir = std::env::temp_dir().join(crate::core::unique());
        std::fs::create_dir_all(&dir).unwrap();
        Store::new(&dir).save(&Login { server: base(&server), ..login() }).unwrap();
        let (requests, responses) = worker::spawn(dir.clone());
        requests.send(SubRequest::List { request_id: 4, place: Place::Albums }).unwrap();
        let mut albums = Vec::new();
        loop {
            let wait = std::time::Duration::from_secs(5);
            let Ok(SubResponse::Rows { request_id: 4, page }) = responses.recv_timeout(wait) else {
                panic!("no answer")
            };
            assert_eq!(page.first, albums.is_empty());
            albums.extend(page.result.unwrap());
            if page.last {
                break;
            }
        }
        assert_eq!(albums.len(), if stuck { 3 } else { 7 });
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
