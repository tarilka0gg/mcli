//! POSIX shared memory for kitty graphics (`t=s`): the terminal reads the pixels
//! straight from memory, so a frame costs no compression and no base64 on the pty.
//! The terminal unlinks each object once it has read it.

use std::io;
#[cfg(unix)]
use std::sync::atomic::{AtomicU32, Ordering};

#[cfg(unix)]
static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A fresh object name for this process.
#[cfg(unix)]
pub fn name() -> String {
    format!(
        "/mcli-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(unix)]
pub fn write(name: &str, bytes: &[u8]) -> io::Result<()> {
    use rustix::{fs, shm};
    use std::io::Write;
    let fd = shm::open(
        name,
        shm::OFlags::CREATE | shm::OFlags::EXCL | shm::OFlags::RDWR,
        fs::Mode::RUSR | fs::Mode::WUSR,
    )?;
    fs::ftruncate(&fd, bytes.len() as u64)?;
    let written = std::fs::File::from(fd).write_all(bytes);
    if written.is_err() {
        unlink(name);
    }
    written
}

/// Remove an object the terminal may not have taken; a missing one is fine.
#[cfg(unix)]
pub fn unlink(name: &str) {
    let _ = rustix::shm::unlink(name);
}

#[cfg(not(unix))]
pub fn name() -> String {
    String::new()
}

#[cfg(not(unix))]
pub fn write(_name: &str, _bytes: &[u8]) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(unix))]
pub fn unlink(_name: &str) {}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn an_object_holds_its_bytes_until_unlinked() {
        let name = super::name();
        super::write(&name, b"abc").unwrap();
        let fd = rustix::shm::open(
            name.as_str(),
            rustix::shm::OFlags::RDONLY,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(format!("/proc/self/fd/{}", {
                use std::os::fd::AsRawFd;
                fd.as_raw_fd()
            }))
            .unwrap(),
            b"abc"
        );
        super::unlink(&name);
        assert!(super::write(&name, b"x").is_ok(), "name is free again");
        super::unlink(&name);
    }
}
