//! Whose YouTube Music it is. YouTube has no login for other players, so mcli
//! uses the one of the user's browser, or cookies pasted by hand. Of a
//! browser's login only the place is kept here: it is read again every time,
//! because the browser renews it.

use crate::core::secret_file;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    /// A browser's profile folder, and the name to show.
    Browser { path: PathBuf, name: String },
    /// An exported `cookies.txt`.
    File(PathBuf),
    /// What a browser sends as `Cookie:`.
    Pasted(String),
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    pub source: Source,
    /// Which of the browser's Google accounts.
    pub slot: u32,
    pub name: String,
}

pub struct Store(PathBuf);

impl Store {
    pub fn new(directory: &Path) -> Self {
        Self(directory.join("youtube-session"))
    }

    pub fn load(&self) -> Option<Session> {
        let bytes = secret_file::read(&self.0, "YouTube session file").ok()??;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save(&self, session: &Session) -> io::Result<()> {
        secret_file::write(&self.0, &serde_json::to_vec(session)?)
    }

    pub fn clear(&self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The cookies of a login, ready to send.
#[derive(Clone, PartialEq, Eq)]
pub struct Cookies {
    pub header: String,
    /// Proves that the request comes from who has the cookies.
    pub key: String,
}

impl Cookies {
    pub fn new(cookies: impl IntoIterator<Item = (String, String)>) -> Option<Self> {
        let clean = |text: &str| {
            let bad = |byte: u8| !(0x21..0x7f).contains(&byte) || byte == b';';
            !text.is_empty() && !text.bytes().any(bad)
        };
        let cookies: Vec<_> = cookies
            .into_iter()
            .filter(|(name, value)| clean(name) && clean(value))
            .collect();
        let get = |wanted: &str| cookies.iter().find(|(name, _)| name == wanted);
        let key = get("SAPISID").or_else(|| get("__Secure-3PAPISID"))?.1.clone();
        let header = cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        Some(Self { header, key })
    }
}

/// `name=value; name=value`, with or without `Cookie:` in front.
fn from_header(pasted: &str) -> Option<Cookies> {
    let pasted = pasted.trim();
    let pasted = match pasted.split_once(':') {
        Some((name, rest)) if name.eq_ignore_ascii_case("cookie") => rest,
        _ => pasted,
    };
    Cookies::new(pasted.split(';').filter_map(|cookie| {
        let (name, value) = cookie.trim().split_once('=')?;
        Some((name.to_owned(), value.to_owned()))
    }))
}

/// Netscape's `cookies.txt`: host, subdomains, path, secure, expiry, name, value.
fn from_file(text: &str) -> Option<Cookies> {
    Cookies::new(text.lines().filter_map(|line| {
        let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        let fields: Vec<_> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
        let ours = fields.len() >= 7
            && matches!(
                fields[0].trim_start_matches('.'),
                "youtube.com" | "www.youtube.com" | "music.youtube.com"
            );
        ours.then(|| (fields[5].to_owned(), fields[6].to_owned()))
    }))
}

impl Source {
    /// What was typed: a file, or the cookies themselves.
    pub fn typed(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Paste the cookies, or the path of a cookies.txt".into());
        }
        if from_header(text).is_some() {
            return Ok(Self::Pasted(text.to_owned()));
        }
        let path = crate::config::expand_user_path(text);
        if text.len() < 4096 && path.is_file() {
            return Ok(Self::File(path));
        }
        Err("Neither a file nor the cookies of a signed-in YouTube (SAPISID is missing)".into())
    }

    pub fn cookies(&self) -> Result<Cookies, String> {
        match self {
            #[cfg(not(target_os = "android"))]
            Self::Browser { path, name } => super::browsers::cookies(path)?
                .ok_or_else(|| format!("{name} is not signed in to YouTube")),
            #[cfg(target_os = "android")]
            Self::Browser { .. } => Err("Paste the cookies instead".into()),
            Self::File(path) => fs::read_to_string(path)
                .map_err(|_| format!("Could not read {}", path.display()))
                .and_then(|text| {
                    from_file(&text).ok_or_else(|| {
                        format!("{} has no YouTube login in it", path.display())
                    })
                }),
            Self::Pasted(text) => {
                from_header(text).ok_or_else(|| "The pasted cookies have no login".into())
            }
        }
    }

    /// What to do when YouTube does not know the login (any more).
    pub fn refused(&self) -> String {
        match self {
            Self::Browser { name, .. } => format!(
                "YouTube did not accept the login of {name}. Open music.youtube.com there, sign in, then press F5"
            ),
            Self::File(path) => format!(
                "YouTube did not accept the login in {}. Export it again, then press F5",
                path.display()
            ),
            Self::Pasted(_) => {
                "YouTube did not accept the pasted login. Sign out (L) and paste it again".into()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_cookies_and_files_are_told_apart() {
        let pasted = " Cookie: SID=a; SAPISID=key/1; PREF=f1=2&x ";
        let source = Source::typed(pasted).unwrap();
        let cookies = source.cookies().unwrap();
        assert_eq!(cookies.key, "key/1");
        assert_eq!(cookies.header, "SID=a; SAPISID=key/1; PREF=f1=2&x");
        assert!(Source::typed("SID=a; PREF=b").is_err());
        assert!(Source::typed("").is_err());

        let path = std::env::temp_dir().join(format!("mc-yt-cookies-{}", std::process::id()));
        fs::write(
            &path,
            "# Netscape HTTP Cookie File\n\
             #HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tSID\ta\n\
             .youtube.com\tTRUE\t/\tTRUE\t0\t__Secure-3PAPISID\tkey\r\n\
             .example.com\tTRUE\t/\tTRUE\t0\tOTHER\tprivate\n",
        )
        .unwrap();
        let source = Source::typed(&path.display().to_string()).unwrap();
        let cookies = source.cookies().unwrap();
        assert_eq!((cookies.key.as_str(), cookies.header.contains("private")), ("key", false));
        fs::remove_file(path).unwrap();
        assert!(source.cookies().is_err());
    }

    #[test]
    fn a_cookie_cannot_break_out_of_its_header() {
        let bad = ("evil".to_owned(), "a\r\nHost: x".to_owned());
        let cookies = Cookies::new([bad, ("SAPISID".into(), "k".into())]).unwrap();
        assert_eq!(cookies.header, "SAPISID=k");
    }
}
