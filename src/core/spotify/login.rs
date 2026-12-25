//! Signing in: the browser asks the user, Spotify sends the answer to this
//! computer's own address, and a code is traded for tokens (OAuth with PKCE,
//! so there is no secret). The app id is the user's own; Spotify does not let
//! one be shared by everyone.

use crate::core::secret_file;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use url::form_urlencoded;

pub const ACCOUNTS: &str = "https://accounts.spotify.com";
/// The address to register with the app. Spotify accepts another port too.
pub const REDIRECT: &str = "http://127.0.0.1:8898/callback";
const PORT: u16 = 8898;
const SCOPES: &str = "streaming user-read-private user-library-read playlist-read-private playlist-read-collaborative";
const PATIENCE: Duration = Duration::from_secs(600);

#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    pub client_id: String,
    pub refresh_token: String,
    pub access_token: String,
    /// Unix seconds.
    pub expires_at: u64,
    pub name: String,
    /// How this computer names itself to Spotify.
    pub device_id: String,
}

#[derive(Clone)]
pub struct Store(PathBuf);

impl Store {
    pub fn new(directory: &Path) -> Self {
        Self(directory.join("spotify-session"))
    }

    pub fn load(&self) -> Option<Session> {
        let bytes = secret_file::read(&self.0, "Spotify session file").ok()??;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save(&self, session: &Session) -> io::Result<()> {
        secret_file::write(&self.0, &serde_json::to_vec(session)?)
    }

    /// Held while the login is renewed: a refresh token works only once.
    pub fn lock(&self) -> io::Result<fs::File> {
        crate::config::lock_atomic_write(&self.0)
    }

    pub fn clear(&self) {
        let _lock = self.lock();
        let _ = fs::remove_file(&self.0);
    }
}

pub fn random_name(bytes: usize) -> String {
    let mut random = vec![0; bytes];
    rand::rng().fill_bytes(&mut random);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random)
}

/// 32 hexadecimal digits, the form Spotify's players use.
pub fn new_device_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

/// A sign-in that waits for the browser.
pub struct Pending {
    listener: TcpListener,
    pub url: String,
    pub redirect: String,
    pub verifier: String,
    state: String,
}

impl Pending {
    pub fn start(accounts: &str, client_id: &str) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", PORT))
            .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
            .and_then(|listener| listener.set_nonblocking(true).map(|()| listener))
            .map_err(|error| format!("Cannot wait for the browser: {error}"))?;
        let port = listener.local_addr().map_or(PORT, |address| address.port());
        let redirect = REDIRECT.replace(&PORT.to_string(), &port.to_string());
        let (verifier, state) = (random_name(48), random_name(16));
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()),
        );
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("client_id", client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &redirect)
            .append_pair("scope", SCOPES)
            .append_pair("state", &state)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge)
            .finish();
        Ok(Self {
            listener,
            url: format!("{accounts}/authorize?{query}"),
            redirect,
            verifier,
            state,
        })
    }

    /// The code Spotify sent back; `None` if the user gave up.
    pub fn wait(&self, cancel: &AtomicBool) -> Result<Option<String>, String> {
        let until = Instant::now() + PATIENCE;
        while Instant::now() < until {
            if cancel.load(Ordering::Acquire) {
                return Ok(None);
            }
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    let answer = read_target(&mut stream).and_then(|target| self.answer(&target));
                    let (status, text) = match &answer {
                        Some(Ok(_)) => (
                            "200 OK",
                            "mcli is signed in to Spotify. You can close this page.",
                        ),
                        Some(Err(_)) => {
                            ("200 OK", "mcli was not signed in. You can close this page.")
                        }
                        None => ("404 Not Found", ""),
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n<!doctype html><title>mcli</title><p style=\"font:20px sans-serif;margin:3em\">{text}"
                    );
                    if let Some(answer) = answer {
                        return answer.map(Some);
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        Err("No answer from the browser. Try signing in again".into())
    }

    /// `None` for requests that are not the answer (the page's icon, or some
    /// other program guessing).
    fn answer(&self, target: &str) -> Option<Result<String, String>> {
        let query = target.strip_prefix("/callback?")?;
        let find = |name: &str| {
            form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        if find("state")? != self.state {
            return None;
        }
        match (find("code"), find("error")) {
            (Some(code), _) => Some(Ok(code)),
            (None, Some(error)) if error == "access_denied" => {
                Some(Err("Spotify: access was not allowed".into()))
            }
            (None, error) => Some(Err(format!(
                "Spotify refused the login ({})",
                error.unwrap_or_else(|| "no reason given".into())
            ))),
        }
    }
}

/// The address asked for: `/callback?code=...`.
fn read_target(stream: &mut TcpStream) -> Option<String> {
    stream.set_nonblocking(false).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .ok()?;
    stream
        .set_write_timeout(Some(Duration::from_millis(500)))
        .ok()?;
    let mut request = Vec::new();
    let mut part = [0; 2048];
    while !request.windows(4).any(|end| end == b"\r\n\r\n") {
        let read = stream.read(&mut part).ok()?;
        if read == 0 || request.len() > 16 * 1024 {
            return None;
        }
        request.extend_from_slice(&part[..read]);
    }
    let first = String::from_utf8_lossy(&request);
    let mut words = first.lines().next()?.split(' ');
    (words.next() == Some("GET")).then(|| words.next().map(str::to_owned))?
}

/// The id of an app at developer.spotify.com is 32 hexadecimal digits.
pub fn valid_client_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}
