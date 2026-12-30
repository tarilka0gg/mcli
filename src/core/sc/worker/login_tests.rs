//! The login against a fake SoundCloud on the loopback: nothing here touches
//! the real service or a real session.

use super::*;
use crate::core::sc::session;
use base64::Engine;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn jwt(exp: u64, name: &str) -> String {
    let enc = |v: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
    format!(
        "{}.{}.{name}",
        enc(r#"{"alg":"RS256"}"#),
        enc(&format!(r#"{{"exp":{exp},"client_id":"abc123"}}"#))
    )
}

#[derive(Default)]
struct Server {
    /// Access tokens `/me` accepts.
    good: Mutex<HashSet<String>>,
    /// The one refresh token that still works.
    refresh: Mutex<String>,
    renewals: AtomicUsize,
    /// No network: connections are closed unanswered.
    down: AtomicBool,
    /// `/me` answers 500.
    no_profile: AtomicBool,
    /// Holds the next renewal back: says it has arrived, then waits.
    gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
}

struct Fake {
    state: Arc<Server>,
    url: String,
    dir: std::path::PathBuf,
}

impl Fake {
    /// `lifetime`: seconds from the local clock at which issued tokens expire.
    fn new(lifetime: i64) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mc-login-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let state = Arc::new(Server::default());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = state.clone();
        let tag = NEXT.fetch_add(1, Ordering::Relaxed);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let server = server.clone();
                std::thread::spawn(move || answer(stream, &server, lifetime, tag));
            }
        });
        Self { state, url, dir }
    }

    fn store(&self) -> ScSecretStore {
        ScSecretStore::new(&self.dir)
    }

    fn api(&self, token: Option<String>) -> ScApi {
        let mut api = ScApi::new(self.dir.join("cache"), token);
        api.set_store(self.store());
        api.set_client_id("abc123");
        api.api_base = self.url.clone();
        api.token_url = format!("{}/oauth/token", self.url);
        api
    }

    fn keep(&self, token: &str, refresh: &str) {
        self.store()
            .save(&StoredScSession {
                token: token.into(),
                refresh_token: Some(refresh.into()),
                user_id: Some("1".into()),
                username: Some("old".into()),
            })
            .unwrap();
    }

    fn renewals(&self) -> usize {
        self.state.renewals.load(Ordering::SeqCst)
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        set_writable(&self.dir, true);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn set_writable(dir: &Path, writable: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if writable { 0o700 } else { 0o500 };
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode));
    }
}

fn answer(stream: std::net::TcpStream, server: &Server, lifetime: i64, tag: usize) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut first = String::new();
    reader.read_line(&mut first).unwrap_or(0);
    let (mut length, mut auth) = (0, String::new());
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        if lower.starts_with("authorization:") {
            auth = line["authorization:".len()..].trim().to_string();
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    if server.down.load(Ordering::SeqCst) {
        return;
    }
    if first.starts_with("POST /oauth/token")
        && let Some((arrived, release)) = server.gate.lock().unwrap().take()
    {
        let _ = arrived.send(());
        let _ = release.recv_timeout(Duration::from_millis(300));
    }
    let (status, reply) = if first.starts_with("POST /oauth/token") {
        let body = String::from_utf8_lossy(&body);
        let mut valid = server.refresh.lock().unwrap();
        if body.split('&').any(|p| p == format!("refresh_token={valid}")) {
            let n = server.renewals.fetch_add(1, Ordering::SeqCst) + 1;
            let access = jwt((now() as i64 + lifetime) as u64, &format!("new{tag}x{n}"));
            *valid = format!("r{n}");
            server.good.lock().unwrap().insert(access.clone());
            (
                "200 OK",
                format!(r#"{{"access_token":"{access}","refresh_token":"r{n}"}}"#),
            )
        } else {
            ("400 Bad Request", r#"{"error":"invalid_grant"}"#.into())
        }
    } else if server.no_profile.load(Ordering::SeqCst) {
        ("500 Internal Server Error", "{}".into())
    } else if auth
        .strip_prefix("OAuth ")
        .is_some_and(|t| server.good.lock().unwrap().contains(t))
    {
        ("200 OK", r#"{"id":7,"username":"new"}"#.to_string())
    } else {
        ("401 Unauthorized", "{}".into())
    };
    let _ = write!(
        &stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

#[test]
fn an_expired_token_pasted_with_its_refresh_token_signs_in() {
    let fake = Fake::new(86_400);
    *fake.state.refresh.lock().unwrap() = "r0".into();
    let mut api = fake.api(None);
    let user = sign_in(
        &fake.store(),
        &mut api,
        &format!("{} r0", jwt(now() - 100, "old")),
    )
    .unwrap();
    assert_eq!(user.username, "new");
    let stored = fake.store().load().unwrap().unwrap();
    assert_eq!(stored.refresh_token.as_deref(), Some("r1"));
    assert_eq!(api.token(), Some(stored.token.as_str()));
}

#[test]
fn a_bad_paste_does_not_replace_the_stored_login() {
    let fake = Fake::new(86_400);
    let good = jwt(now() + 3600, "good");
    fake.state.good.lock().unwrap().insert(good.clone());
    fake.keep(&good, "keep");
    let mut api = fake.api(Some(good.clone()));
    let bad = format!("{} spent", jwt(now() + 3600, "bad"));
    assert!(sign_in(&fake.store(), &mut api, &bad).is_err());
    let stored = fake.store().load().unwrap().unwrap();
    assert_eq!(stored.token, good);
    assert_eq!(stored.refresh_token.as_deref(), Some("keep"));
    assert_eq!(api.token(), Some(good.as_str()), "still signed in");
}

#[test]
fn many_clients_with_an_expired_token_renew_it_once() {
    let fake = Fake::new(86_400);
    *fake.state.refresh.lock().unwrap() = "r0".into();
    let old = jwt(now() - 100, "old");
    fake.keep(&old, "r0");
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let mut api = fake.api(Some(old.clone()));
            scope.spawn(move || api.me().unwrap());
        }
    });
    assert_eq!(fake.renewals(), 1);
}

/// A clock behind: the token looks fine here, the server says 401.
#[test]
fn a_refused_token_is_renewed_even_if_the_clock_calls_it_valid() {
    let fake = Fake::new(86_400);
    *fake.state.refresh.lock().unwrap() = "r0".into();
    let dead = jwt(now() + 3600, "dead");
    fake.keep(&dead, "r0");
    fake.api(Some(dead)).me().unwrap();
    assert_eq!(fake.renewals(), 1);
}

/// A clock ahead by more than a token lives: every new token looks expired.
#[test]
fn a_clock_far_ahead_does_not_renew_on_every_request() {
    let fake = Fake::new(-3600);
    *fake.state.refresh.lock().unwrap() = "r0".into();
    let old = jwt(now() - 90_000, "old");
    fake.keep(&old, "r0");
    let mut api = fake.api(Some(old));
    for _ in 0..3 {
        api.me().unwrap();
    }
    assert_eq!(fake.renewals(), 1);
}

#[test]
#[cfg(unix)]
fn a_renewal_that_cannot_be_saved_keeps_the_login_alive() {
    let fake = Fake::new(86_400);
    *fake.state.refresh.lock().unwrap() = "r0".into();
    let old = jwt(now() - 100, "old");
    fake.keep(&old, "r0");
    drop(fake.store().lock().unwrap());
    set_writable(&fake.dir, false);
    // root writes anywhere: nothing to test then
    if std::fs::write(fake.dir.join("probe"), b"").is_ok() {
        return;
    }
    fake.api(Some(old.clone())).me().unwrap();
    fake.api(Some(old.clone())).me().unwrap();
    assert_eq!(fake.renewals(), 1);
    set_writable(&fake.dir, true);
    fake.api(Some(old)).me().unwrap();
    let stored = fake.store().load().unwrap().unwrap();
    assert_eq!(stored.refresh_token.as_deref(), Some("r1"), "written later");
}

#[test]
fn offline_leaves_the_stored_login_alone() {
    let fake = Fake::new(86_400);
    let old = jwt(now() - 100, "old");
    fake.keep(&old, "r0");
    let mut api = fake.api(Some(old.clone()));
    // nothing listens on port 1
    api.token_url = "http://127.0.0.1:1/oauth/token".into();
    let error = api.me().unwrap_err();
    assert!(error.contains("unreachable"), "{error}");
    assert!(error != session::EXPIRED);
    let stored = fake.store().load().unwrap().unwrap();
    assert_eq!((stored.token, stored.refresh_token.as_deref()), (old, Some("r0")));
}

/// The worker itself, on the fake server.
fn worker(fake: &Fake) -> (Sender<ScRequest>, Receiver<ScResponse>) {
    let (requests, req_rx) = unbounded();
    let (res_tx, responses) = unbounded();
    let (store, mut api) = (fake.store(), fake.api(None));
    api.token_url = format!("{}/oauth/token", fake.url);
    let finder = Finder::new(fake.dir.join("picks"));
    std::thread::spawn(move || serve(store, api, finder, req_rx, res_tx));
    (requests, responses)
}

fn restored(responses: &Receiver<ScResponse>) -> Option<ScUser> {
    match responses.recv_timeout(Duration::from_secs(5)).unwrap() {
        ScResponse::SessionRestored(user) => user,
        _ => panic!("expected the session"),
    }
}

/// A stored login whose profile was never fetched.
fn keep_nameless(fake: &Fake, token: &str) {
    fake.store()
        .save(&StoredScSession {
            token: token.into(),
            refresh_token: Some("r0".into()),
            user_id: None,
            username: None,
        })
        .unwrap();
}

#[test]
fn starting_offline_stays_signed_in_and_recovers_with_the_network() {
    let fake = Fake::new(86_400);
    *fake.state.refresh.lock().unwrap() = "r0".into();
    fake.state.down.store(true, Ordering::SeqCst);
    keep_nameless(&fake, &jwt(now() - 100, "old"));
    let (requests, responses) = worker(&fake);
    requests.send(ScRequest::LoadSession).unwrap();
    let user = restored(&responses).expect("not shown as signed out");
    assert_eq!(user.username, OFFLINE_NAME);
    // several attempts fail quietly
    assert!(responses.recv_timeout(Duration::from_millis(200)).is_err());
    fake.state.down.store(false, Ordering::SeqCst);
    assert_eq!(restored(&responses).unwrap().username, "new");
    let stored = fake.store().load().unwrap().unwrap();
    assert_eq!(stored.user_id.as_deref(), Some("7"));
    // the renewal made on the way is what stays, not the spent pair
    assert_eq!(stored.refresh_token.as_deref(), Some("r1"));
}

#[test]
fn a_login_soundcloud_refuses_is_shown_as_signed_out() {
    let fake = Fake::new(86_400);
    *fake.state.refresh.lock().unwrap() = "another".into();
    keep_nameless(&fake, &jwt(now() - 100, "old"));
    let (requests, responses) = worker(&fake);
    requests.send(ScRequest::LoadSession).unwrap();
    assert!(restored(&responses).is_none());
}

#[test]
fn a_renewed_pair_signs_in_even_when_the_profile_cannot_be_fetched() {
    let fake = Fake::new(86_400);
    *fake.state.refresh.lock().unwrap() = "r0".into();
    fake.state.no_profile.store(true, Ordering::SeqCst);
    let (requests, responses) = worker(&fake);
    let token = format!("{} r0", jwt(now() - 100, "old"));
    requests.send(ScRequest::SignInWithToken { token }).unwrap();
    let ScResponse::SignedIn(user) = responses.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("expected to be signed in")
    };
    assert_eq!(user.username, OFFLINE_NAME);
    fake.state.no_profile.store(false, Ordering::SeqCst);
    assert_eq!(restored(&responses).unwrap().username, "new");
}

#[test]
fn signing_out_during_a_renewal_is_not_undone_by_it() {
    let fake = Fake::new(86_400);
    *fake.state.refresh.lock().unwrap() = "r0".into();
    let old = jwt(now() - 100, "old");
    fake.keep(&old, "r0");
    let (arrived_tx, arrived) = unbounded();
    let (release, release_rx) = unbounded();
    *fake.state.gate.lock().unwrap() = Some((arrived_tx, release_rx));
    std::thread::scope(|scope| {
        let mut api = fake.api(Some(old));
        scope.spawn(move || api.me());
        arrived.recv_timeout(Duration::from_secs(5)).unwrap();
        // the server holds the reply until the sign-out returns, or, when the
        // sign-out rightly waits for the renewal, for 300 ms
        fake.store().clear().unwrap();
        let _ = release.send(());
    });
    assert_eq!(fake.renewals(), 1);
    assert!(fake.store().load().unwrap().is_none());
}
