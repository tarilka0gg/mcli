//! Which server it is, and who the user is there.

use crate::core::secret_file;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use symphonia::core::checksum::Md5;
use symphonia::core::io::Monitor;
use url::Url;

/// The oldest version with everything mcli asks for. Servers refuse a newer
/// one than their own, and all the newer ones take this.
const API_VERSION: &str = "1.13.0";

/// How the user proves who it is. The password itself is kept only for
/// servers that take nothing else.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Proof {
    /// A hash of the password and `salt`.
    Token { salt: String, token: String },
    Password(String),
    /// Made by the server for this player, instead of user and password.
    ApiKey(String),
}

/// Not `Debug`: none of this belongs in a message.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    /// `https://music.example.com` or `http://192.168.1.5:4533/music`.
    pub server: String,
    pub user: String,
    pub proof: Proof,
}

impl Proof {
    pub fn token(password: &str) -> Self {
        let salt = format!("{:016x}", rand::random::<u64>());
        let mut md5 = Md5::default();
        md5.process_buf_bytes(password.as_bytes());
        md5.process_buf_bytes(salt.as_bytes());
        let token = hex(&md5.md5());
        Self::Token { salt, token }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Login {
    /// `user @ server`, for the screen.
    pub fn name(&self) -> String {
        let host = self.server.split_once("://").map_or(&*self.server, |(_, host)| host);
        if self.user.is_empty() { host.to_owned() } else { format!("{} @ {host}", self.user) }
    }

    /// The address of a call. It has the login in it: not to be shown, and
    /// not to be given to other programs.
    pub fn address(&self, call: &str, fields: &[(&str, &str)]) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        match &self.proof {
            Proof::Token { salt, token } => {
                query.append_pair("u", &self.user).append_pair("t", token).append_pair("s", salt);
            }
            Proof::Password(password) => {
                let hidden = format!("enc:{}", hex(password.as_bytes()));
                query.append_pair("u", &self.user).append_pair("p", &hidden);
            }
            Proof::ApiKey(key) => {
                query.append_pair("apiKey", key);
            }
        }
        query.extend_pairs(general()).extend_pairs(fields);
        format!("{}/rest/{call}.view?{}", self.server, query.finish())
    }
}

/// Servers keep a list of players by this name.
pub const USER_AGENT: &str = concat!("mcli/", env!("CARGO_PKG_VERSION"));

fn general() -> [(&'static str, &'static str); 3] {
    [("v", API_VERSION), ("c", "mcli"), ("f", "json")]
}

/// A call that proves nothing: a server answers it with an error of its own.
pub fn anonymous(server: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(general()).finish();
    format!("{server}/rest/ping.view?{query}")
}

/// Is this an address [`Login::address`] made?
pub fn has_login(address: &str) -> bool {
    address.split_once('?').is_some_and(|(path, _)| path.contains("/rest/") && path.ends_with(".view"))
}

/// Does the server convert the song this address leads to?
pub fn is_converted(address: &str) -> bool {
    has_login(address) && address.contains("/rest/stream.view?") && !address.ends_with("&format=raw")
}

/// The same login and the same `id`, for another call.
pub fn same_for(address: &str, call: &str) -> Option<String> {
    let (path, query) = address.split_once('?').filter(|_| has_login(address))?;
    let (server, _) = path.rsplit_once("/rest/")?;
    Some(format!("{server}/rest/{call}.view?{query}"))
}

/// The servers a typed address may mean, the best first: people leave out
/// `https://` and paste the address of the server's web page.
pub fn servers(typed: &str) -> Result<Vec<String>, String> {
    let wrong = || "This is not an address. Like https://music.example.com or 192.168.1.5:4533".to_owned();
    let typed = typed.trim();
    if typed.is_empty() {
        return Err("Type the address of your server".into());
    }
    let schemes: &[&str] = if typed.contains("://") { &[""] } else { &["https://", "http://"] };
    let server = |scheme: &&str| {
        let url = Url::parse(&format!("{scheme}{typed}")).map_err(|_| wrong())?;
        if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
            return Err(wrong());
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("Leave user and password out of the address".into());
        }
        let mut path = url.path().trim_end_matches('/');
        for page in ["/app", "/rest"] {
            path = path.strip_suffix(page).unwrap_or(path);
        }
        Ok(format!("{}{path}", url.origin().ascii_serialization()))
    };
    schemes.iter().map(server).collect()
}

pub struct Store(PathBuf);

impl Store {
    pub fn new(directory: &Path) -> Self {
        Self(directory.join("subsonic-session"))
    }

    pub fn load(&self) -> Option<Login> {
        let bytes = secret_file::read(&self.0, "music server session file").ok()??;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save(&self, login: &Login) -> io::Result<()> {
        secret_file::write(&self.0, &serde_json::to_vec(login)?)
    }

    pub fn clear(&self) {
        let _ = fs::remove_file(&self.0);
    }
}
