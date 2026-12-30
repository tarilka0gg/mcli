//! The YouTube login of Firefox and the browsers made from it. Chrome's
//! family encrypts its cookies for itself; they can be pasted.

use super::login::{Cookies, Source};
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

const COOKIES: &str = "cookies.sqlite";

/// Where each browser has its profiles.
fn roots() -> Vec<(&'static str, PathBuf)> {
    #[cfg(windows)]
    let (base, places) = (
        std::env::var_os("APPDATA").map(PathBuf::from),
        [
            ("Firefox", "Mozilla/Firefox/Profiles"),
            ("Zen", "zen/Profiles"),
            ("LibreWolf", "librewolf/Profiles"),
            ("Floorp", "Floorp/Profiles"),
            ("Waterfox", "Waterfox/Profiles"),
        ],
    );
    #[cfg(target_os = "macos")]
    let (base, places) = (
        std::env::home_dir().map(|home| home.join("Library/Application Support")),
        [
            ("Firefox", "Firefox/Profiles"),
            ("Zen", "zen/Profiles"),
            ("LibreWolf", "librewolf/Profiles"),
            ("Floorp", "Floorp/Profiles"),
            ("Waterfox", "Waterfox/Profiles"),
        ],
    );
    #[cfg(not(any(windows, target_os = "macos")))]
    let (base, places) = (
        std::env::home_dir(),
        [
            ("Firefox", ".mozilla/firefox"),
            ("Firefox", ".config/mozilla/firefox"),
            ("Firefox (Flatpak)", ".var/app/org.mozilla.firefox/.mozilla/firefox"),
            ("Firefox (Snap)", "snap/firefox/common/.mozilla/firefox"),
            ("Zen", ".zen"),
            ("Zen", ".config/zen"),
            ("Zen (Flatpak)", ".var/app/app.zen_browser.zen/.zen"),
            ("LibreWolf", ".librewolf"),
            ("LibreWolf", ".config/librewolf/librewolf"),
            ("Floorp", ".floorp"),
            ("Waterfox", ".waterfox"),
        ],
    );
    let base = base.unwrap_or_default();
    places.into_iter().map(|(name, place)| (name, base.join(place))).collect()
}

/// The profiles there are, the last used one first. None is opened.
pub fn profiles() -> Vec<Source> {
    profiles_in(roots())
}

fn profiles_in(roots: Vec<(&'static str, PathBuf)>) -> Vec<Source> {
    let mut found = Vec::new();
    for (browser, root) in roots {
        for entry in fs::read_dir(root).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(cookies) = fs::metadata(path.join(COOKIES)) else {
                continue;
            };
            // "x7k2.Default (release)": the letters in front mean nothing
            let folder = entry.file_name().to_string_lossy().into_owned();
            let profile = folder.split_once('.').map_or(folder.as_str(), |(_, name)| name);
            let used = cookies.modified().unwrap_or(std::time::UNIX_EPOCH);
            let name = format!("{browser} · {profile}");
            found.push((used, Source::Browser { path, name }));
        }
    }
    found.sort_by_key(|(used, _)| std::cmp::Reverse(*used));
    found.into_iter().map(|(_, source)| source).collect()
}

/// A folder only this user can look into.
struct Copy(PathBuf);

impl Copy {
    fn new() -> io::Result<Self> {
        static COPIES: AtomicU32 = AtomicU32::new(0);
        let number = COPIES.fetch_add(1, Ordering::Relaxed);
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join(format!("mcli-cookies-{}-{number}", std::process::id()));
        let mut folder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        // an error if somebody else has made it before
        folder.create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// YouTube's cookies in a profile, `None` without a login there. The browser
/// keeps its file locked while it runs, so a copy is read and deleted.
pub fn cookies(profile: &Path) -> Result<Option<Cookies>, String> {
    let read = || -> Result<Vec<(String, String)>, Box<dyn std::error::Error>> {
        let copy = Copy::new()?;
        let file = copy.0.join(COOKIES);
        fs::copy(profile.join(COOKIES), &file)?;
        // the newest cookies are often still in here
        let wal = "cookies.sqlite-wal";
        let _ = fs::copy(profile.join(wal), copy.0.join(wal));
        let database = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let mut cookies = database.prepare(
            "SELECT name, value FROM moz_cookies \
             WHERE host IN ('.youtube.com', 'youtube.com', 'music.youtube.com', '.music.youtube.com') \
             AND originAttributes = ''",
        )?;
        let rows = cookies.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    };
    read()
        .map(Cookies::new)
        .map_err(|_| format!("Could not read the cookies in {}", profile.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_is_read_from_a_browser_that_is_open() {
        let root = std::env::temp_dir().join(format!("mc-yt-browser-{}", std::process::id()));
        let profile = root.join("abc.Default (release)");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(root.join("Crash Reports")).unwrap();
        // the browser: its file stays locked, its last cookies in the WAL
        let browser = Connection::open(profile.join(COOKIES)).unwrap();
        browser
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA locking_mode=EXCLUSIVE; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE moz_cookies (host TEXT, name TEXT, value TEXT, originAttributes TEXT);
                 INSERT INTO moz_cookies VALUES
                   ('.youtube.com', 'SAPISID', 'key', ''),
                   ('.youtube.com', 'SAPISID', 'work', '^userContextId=2'),
                   ('.example.com', 'OTHER', 'private', '');",
            )
            .unwrap();
        let found = profiles_in(vec![("Firefox", root.clone())]);
        let [Source::Browser { path, name }] = &found[..] else {
            panic!("one profile expected");
        };
        assert_eq!(name, "Firefox · Default (release)");
        let read = cookies(path).unwrap().unwrap();
        assert_eq!((read.header.as_str(), read.key.as_str()), ("SAPISID=key", "key"));
        browser.execute_batch("DELETE FROM moz_cookies").unwrap();
        assert!(cookies(path).unwrap().is_none());
        drop(browser);
        fs::remove_file(profile.join(COOKIES)).unwrap();
        assert!(cookies(&profile).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
