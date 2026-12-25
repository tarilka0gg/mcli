//! Spotify for people with Premium: search, likes and playlists through its
//! Web API, and two ways to play. One is a helper program (`mcli-spotify`,
//! librespot) whose sound goes through mcli's own output; the other is
//! Soloist, Spotify's own player, which mcli only steers.
//!
//! Nothing is ever saved to disk, unlike with SoundCloud.

pub mod api;
pub mod helper;
pub mod login;
pub mod model;
pub mod soloist;
#[cfg(test)]
pub mod tests;
pub mod worker;

use std::process::Command;

/// Something the user should see in the browser.
pub fn open_in_browser(url: &str) -> bool {
    let (program, first): (&str, &[&str]) = if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(target_os = "android") {
        ("termux-open-url", &[])
    } else {
        ("xdg-open", &[])
    };
    !cfg!(test)
        && Command::new(program)
            .args(first)
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|mut child| std::thread::spawn(move || child.wait()))
            .is_ok()
}
