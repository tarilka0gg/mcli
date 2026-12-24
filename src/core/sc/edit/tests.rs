//! Against a small SoundCloud on the loopback that keeps likes and a playlist.

use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Account {
    /// Newest first, as SoundCloud lists them.
    likes: Vec<u64>,
    playlist: Vec<u64>,
    owner: u64,
    /// Tracks the playlist claims to have beyond those it sends.
    hidden: u64,
    /// Answers with the bot puzzle to writes.
    puzzle: bool,
    /// How many of the next new likes fail.
    fail_likes: usize,
}

fn answer(account: &mut Account, method: &str, path: &str, body: &str) -> (u16, String) {
    if method != "GET" && account.puzzle {
        return (403, r#"{"url":"https://geo.captcha-delivery.com/x"}"#.into());
    }
    let track = path.rsplit('/').next().and_then(|id| id.parse::<u64>().ok());
    match (method, path) {
        ("GET", "/me/track_likes/ids") => (200, json!({"collection": account.likes}).to_string()),
        ("PUT", path) if path.starts_with("/users/7/track_likes/") => {
            let id = track.unwrap();
            if !account.likes.contains(&id) {
                if account.fail_likes > 0 {
                    account.fail_likes -= 1;
                    return (500, "{}".into());
                }
                account.likes.insert(0, id);
            }
            (200, "\"OK\"".into())
        }
        ("DELETE", path) if path.starts_with("/users/7/track_likes/") => {
            let before = account.likes.len();
            account.likes.retain(|like| Some(*like) != track);
            (if account.likes.len() < before { 200 } else { 404 }, "{}".into())
        }
        ("GET", "/users/7/playlists") => (
            200,
            json!({"collection": [{"id": 50, "title": "Mix/1", "track_count": 3}]}).to_string(),
        ),
        ("GET", "/playlists/50") => (
            200,
            json!({
                "id": 50,
                "user": {"id": account.owner},
                "track_count": account.playlist.len() as u64 + account.hidden,
                "tracks": account.playlist.iter().map(|id| json!({"id": id})).collect::<Vec<_>>(),
            })
            .to_string(),
        ),
        ("PUT", "/playlists/50") => {
            let body: Value = serde_json::from_str(body).unwrap();
            account.playlist = body["playlist"]["tracks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_u64().unwrap())
                .collect();
            (200, "{}".into())
        }
        _ => (400, "{}".into()),
    }
}

fn soundcloud(account: Account) -> (ScApi, Arc<Mutex<Account>>) {
    let account = Arc::new(Mutex::new(account));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = account.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            let (mut length, mut login) = (0, false);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                let line = line.to_ascii_lowercase();
                if let Some(value) = line.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                login |= line.trim() == "authorization: oauth tok";
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let mut words = first.split_whitespace();
            let method = words.next().unwrap_or_default();
            let target = words.next().unwrap_or_default();
            let path = target.split('?').next().unwrap_or_default();
            let (status, reply) = if login {
                let body = String::from_utf8_lossy(&body);
                answer(&mut state.lock().unwrap(), method, path, &body)
            } else {
                (401, "{}".into())
            };
            let _ = write!(
                &stream,
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    let mut api = ScApi::new(std::env::temp_dir().join("mc-edit-cache"), Some("tok".into()));
    api.set_token(Some("tok".into()), Some("7".into()));
    api.set_client_id("abc123");
    api.api_base = base;
    (api, account)
}

fn account() -> Account {
    Account {
        likes: vec![1, 2, 3],
        playlist: vec![1, 2, 3],
        owner: 7,
        ..Account::default()
    }
}

fn mix() -> Lists {
    Lists {
        open: None,
        folders: vec!["Mix_1".into()],
    }
}

#[test]
fn a_like_is_given_again_to_be_first() {
    let (mut api, state) = soundcloud(account());
    assert_eq!(api.like_on_top("3", false), Ok(true));
    assert_eq!(state.lock().unwrap().likes, [3, 1, 2]);
    assert_eq!(api.like_on_top("9", false), Ok(false));
    assert_eq!(state.lock().unwrap().likes, [3, 1, 2], "never liked");
    assert_eq!(api.like_on_top("9", true), Ok(true));
    assert_eq!(state.lock().unwrap().likes, [9, 3, 1, 2]);
}

#[test]
fn no_like_is_lost_when_soundcloud_refuses() {
    let (mut api, state) = soundcloud(Account {
        puzzle: true,
        ..account()
    });
    assert!(api.like_on_top("3", true).unwrap_err().contains("browser"));
    assert_eq!(state.lock().unwrap().likes, [1, 2, 3]);

    let (mut api, state) = soundcloud(Account {
        fail_likes: 3,
        ..account()
    });
    assert_eq!(api.like_on_top("3", true), Ok(true));
    assert_eq!(state.lock().unwrap().likes, [3, 1, 2], "tried again until it held");
}

#[test]
fn removing_covers_likes_and_the_named_playlist() {
    let (mut api, state) = soundcloud(account());
    let (places, result) = api.remove_song("2", &mix());
    assert_eq!(places, [Place::Likes, Place::Playlist("50".into())]);
    assert_eq!(
        result.unwrap(),
        "removed from your likes and 'Mix/1' on SoundCloud"
    );
    let state = state.lock().unwrap();
    assert_eq!((&state.likes[..], &state.playlist[..]), (&[1, 3][..], &[1, 3][..]));
}

#[test]
fn a_playlist_is_reordered_only_whole_and_only_if_it_is_yours() {
    let (mut api, state) = soundcloud(account());
    assert!(api.song_on_top("3", &mix(), false).1.is_ok());
    assert_eq!(state.lock().unwrap().playlist, [3, 1, 2]);
    assert_eq!(state.lock().unwrap().likes, [1, 2, 3], "likes stay");

    for account in [
        Account { hidden: 1, ..account() },
        Account { owner: 8, ..account() },
    ] {
        let (mut api, state) = soundcloud(account);
        let (places, result) = api.song_on_top("3", &mix(), false);
        assert!(places.is_empty() && result.is_err());
        assert_eq!(state.lock().unwrap().playlist, [1, 2, 3]);
    }
}

/// Whether the real SoundCloud takes these requests, without changing
/// anything: the newest like is given again, and a track that is not liked is
/// "unliked".
/// `MUSIC_SC_LIVE_DIR=~/.config/term-player cargo test live_likes -- --ignored --nocapture`
#[test]
#[ignore]
fn live_likes_are_accepted() {
    let dir = std::path::PathBuf::from(std::env::var("MUSIC_SC_LIVE_DIR").unwrap());
    let store = crate::core::sc::secrets::ScSecretStore::new(&dir);
    let stored = store.load().unwrap().unwrap();
    let mut api = ScApi::new(std::env::temp_dir().join("mcli-live-cache"), None);
    api.set_token(Some(stored.token), stored.user_id);
    api.set_store(store);
    let before = api.likes().unwrap();
    let first = before[0].number();
    assert!(api.is_liked(&first).unwrap(), "ids list");
    let path = api.like_path(&first).unwrap();
    eprintln!("like of the newest like again: {:?}", api.put_like(&path));
    let other = api
        .search_tracks("test tone 440")
        .unwrap()
        .into_iter()
        .map(|track| track.number())
        .find(|id| !api.is_liked(id).unwrap())
        .unwrap();
    let path = api.like_path(&other).unwrap();
    eprintln!("unlike of a track not liked: {:?}", api.drop_like(&path));
    let after = api.likes().unwrap();
    let ids = |list: &[crate::core::sc::model::ScTrackItem]| {
        list.iter().map(|track| track.number()).collect::<Vec<_>>()
    };
    assert_eq!(ids(&before), ids(&after), "the likes are as they were");
}
