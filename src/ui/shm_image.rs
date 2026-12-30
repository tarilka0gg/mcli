//! POSIX shared memory for kitty graphics (`t=s`): the terminal reads the pixels
//! straight from memory, so a frame costs no compression and no base64 on the pty.
//! The terminal unlinks each object once it has read it.

use std::io;
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A fresh object name for this process.
pub fn name() -> String {
    format!(
        "/mcli-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

pub fn write(name: &str, bytes: &[u8]) -> io::Result<()> {
    use rustix::{fs, shm};
    let fd = shm::open(
        name,
        shm::OFlags::CREATE | shm::OFlags::EXCL | shm::OFlags::RDWR,
        fs::Mode::RUSR | fs::Mode::WUSR,
    )?;
    let written = fs::ftruncate(&fd, bytes.len() as u64)
        .map_err(io::Error::from)
        .and_then(|()| copy_in(fd, bytes));
    if written.is_err() {
        unlink(name);
    }
    written
}

fn copy_in(fd: std::os::fd::OwnedFd, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    std::fs::File::from(fd).write_all(bytes)
}

/// Remove an object the terminal may not have taken; a missing one is fine.
pub fn unlink(name: &str) {
    let _ = rustix::shm::unlink(name);
}

#[cfg(test)]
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
        // mapped, as the terminal reads it
        let held = unsafe {
            use rustix::mm;
            let (prot, flags) = (mm::ProtFlags::READ, mm::MapFlags::SHARED);
            let map = mm::mmap(std::ptr::null_mut(), 3, prot, flags, &fd, 0).unwrap();
            let held = std::slice::from_raw_parts(map.cast::<u8>(), 3).to_vec();
            mm::munmap(map, 3).unwrap();
            held
        };
        assert_eq!(held, b"abc");
        super::unlink(&name);
        assert!(super::write(&name, b"x").is_ok(), "name is free again");
        super::unlink(&name);
    }
}
