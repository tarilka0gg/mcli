//! The players that are open go on as another version of the program, each in
//! its terminal and with its song: `music --renew`, which `--update` does too.
//!
//! Each of them is asked with a signal. It writes down what it has (see
//! app/again.rs) in a piece of memory without a name, and starts the program
//! that is now where its own was in its own place.

use rustix::fs::{MemfdFlags, memfd_create};
use rustix::process::{Pid, Signal, getuid, kill_process};
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Tells the new program the number of the open file with what the old one had.
const FROM: &str = "MUSIC_AGAIN";
const MEMORY: &str = "music-again";
/// What the program is called: installed, and as cargo builds it.
const NAMES: [&str; 2] = ["music", "term-player"];

type FileId = (u64, u64);

fn file_id(path: impl AsRef<Path>) -> Option<FileId> {
    fs::metadata(path).ok().map(|meta| (meta.dev(), meta.ino()))
}

/// This player, listening for the signal.
pub struct Hot {
    asked: Arc<AtomicBool>,
    /// Where the program was when it started: an update moves its file away.
    path: PathBuf,
    running: Option<FileId>,
}

impl Hot {
    pub fn listen() -> io::Result<Self> {
        let asked = Arc::new(AtomicBool::new(false));
        let hot = Self {
            path: std::env::current_exe()?,
            running: file_id("/proc/self/exe"),
            asked: asked.clone(),
        };
        signal_hook::flag::register(signal_hook::consts::SIGUSR1, asked)?;
        Ok(hot)
    }

    pub fn asked(&self) -> bool {
        self.asked.load(Ordering::Relaxed)
    }

    /// The request is dealt with, one way or another.
    pub fn done(&self) {
        self.asked.store(false, Ordering::Relaxed);
    }

    /// Whether there is another program to go on as, and it starts here.
    pub fn check(&self) -> Result<(), String> {
        if file_id(&self.path) == self.running {
            return Err("This is the newest version already".into());
        }
        let starts = Command::new(&self.path)
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .is_ok_and(|out| out.status.success() && out.stdout.starts_with(b"music-cli "));
        if starts {
            Ok(())
        } else {
            Err("The new version does not start here: this one goes on".into())
        }
    }

    /// Becomes the new program. Comes back only if that failed, and the old
    /// one could not start again either.
    pub fn go(&self, state: &[u8]) -> io::Error {
        let memory = match hand_over(state) {
            Ok(memory) => memory,
            Err(error) => return error,
        };
        // Asked again on the way: that would end the new one, which does not
        // listen yet. What is ignored stays so over the start.
        // SAFETY: sets how a signal is treated, with a constant.
        unsafe { libc::signal(libc::SIGUSR1, libc::SIG_IGN) };
        let start = |path: &Path| {
            Command::new(path)
                .args(std::env::args_os().skip(1))
                .env(FROM, memory.as_raw_fd().to_string())
                .exec()
        };
        let _ = start(&self.path);
        start(Path::new("/proc/self/exe"))
    }
}

/// An open file for the next program: it stays open over the start.
fn hand_over(state: &[u8]) -> io::Result<File> {
    let mut memory = File::from(memfd_create(MEMORY, MemfdFlags::empty())?);
    memory.write_all(state)?;
    memory.rewind()?;
    Ok(memory)
}

/// What the program before this one had, if it became this one. The first
/// thing main does.
pub fn handed() -> Option<serde_json::Value> {
    let number = std::env::var(FROM).ok()?;
    // SAFETY: no other thread exists yet.
    unsafe { std::env::remove_var(FROM) };
    crate::core::yt::browsers::forget_old_copies();
    let number: i32 = number.parse().ok().filter(|number| *number > 2)?;
    let link = fs::read_link(format!("/proc/self/fd/{number}")).ok()?;
    if !link.to_str()?.starts_with(&format!("/memfd:{MEMORY}")) {
        return None;
    }
    // SAFETY: the file is open, nothing here owns it yet, and it closes here.
    let mut memory = unsafe { File::from_raw_fd(number) };
    let mut state = Vec::new();
    memory.read_to_end(&mut state).ok()?;
    // Whatever cannot be read is as if it was not there: the player starts anew.
    serde_json::from_slice(&state).ok()
}

struct Player {
    pid: i32,
    running: FileId,
    listens: bool,
}

/// The players of this user, without this process and the one that started it
/// (`--update`, still the version before).
fn players() -> Vec<Player> {
    let own = [std::process::id(), std::os::unix::process::parent_id()];
    let user = getuid().as_raw();
    let find = |entry: fs::DirEntry| {
        let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
        let dir = entry.path();
        if own.contains(&pid) || entry.metadata().ok()?.uid() != user {
            return None;
        }
        let name = fs::read_to_string(dir.join("comm")).ok()?;
        if !NAMES.contains(&name.trim_end()) {
            return None;
        }
        let status = fs::read_to_string(dir.join("status")).ok()?;
        Some(Player {
            pid: pid as i32,
            running: file_id(dir.join("exe"))?,
            listens: listens(&status),
        })
    };
    let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
    entries.filter_map(find).collect()
}

/// Whether the process has something of its own for the signal: it would end
/// any other.
fn listens(status: &str) -> bool {
    let caught = status.lines().find_map(|line| line.strip_prefix("SigCgt:"));
    caught
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
        .is_some_and(|mask| mask >> (signal_hook::consts::SIGUSR1 - 1) & 1 == 1)
}

fn count(number: usize) -> String {
    match number {
        1 => "1 open player".into(),
        _ => format!("{number} open players"),
    }
}

/// `--renew`: the open players go on as this version.
pub fn renew() -> Result<(), String> {
    let new = file_id("/proc/self/exe").ok_or("cannot find this program's own file")?;
    let mut open = players();
    if open
        .iter()
        .any(|player| player.running != new && !player.listens)
    {
        // maybe it only starts
        std::thread::sleep(Duration::from_millis(300));
        open = players();
    }
    let (current, others): (Vec<_>, Vec<_>) =
        open.into_iter().partition(|player| player.running == new);
    let (mut waiting, deaf): (Vec<_>, Vec<_>) =
        others.into_iter().partition(|player| player.listens);
    waiting.retain(|player| {
        Pid::from_raw(player.pid).is_some_and(|pid| kill_process(pid, Signal::USR1).is_ok())
    });
    let asked = waiting.len();
    let mut renewed = 0;
    let until = Instant::now() + Duration::from_secs(8);
    while !waiting.is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
        waiting.retain(|player| {
            let running = file_id(format!("/proc/{}/exe", player.pid));
            // none: it was closed
            renewed += usize::from(running.is_some_and(|running| running != player.running));
            running == Some(player.running)
        });
    }
    let version = env!("CARGO_PKG_VERSION");
    if renewed > 0 {
        println!("{} now {version}, the song goes on", count(renewed));
    }
    if !waiting.is_empty() {
        println!("{} not yet: its status line says why", count(waiting.len()));
    }
    if !deaf.is_empty() {
        println!(
            "{} from before this was there: close and start it again, this one time",
            count(deaf.len())
        );
    }
    if asked == 0 && deaf.is_empty() {
        println!(
            "{}",
            match current.len() {
                0 => "no player is open: the next one is the new version".into(),
                open => format!("{} the newest version already", count(open)),
            }
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_process_that_listens_is_asked() {
        assert!(listens("Name:\tmusic\nSigCgt:\t0000000000000200\n"));
        assert!(!listens("Name:\tmusic\nSigCgt:\t0000000108000440\n"));
        assert!(!listens("Name:\tmusic\nSigIgn:\t0000000000000200\n"));
    }
}
