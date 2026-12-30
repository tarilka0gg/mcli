//! Files with logins in them: only the user can read them.

use std::fs;
use std::io;
use std::path::Path;

/// `None` if there is no such file; an error if others could read it.
pub fn read(path: &Path, what: &str) -> io::Result<Option<Vec<u8>>> {
    use std::os::unix::fs::PermissionsExt;
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 => {
            return Err(io::Error::other(format!("Unsafe permissions on {what}")));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(Some(bytes))
}

pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    crate::config::atomic_write(path, bytes)
}

