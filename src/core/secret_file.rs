//! Files with logins in them: only the user can read them, and on Windows
//! they are encrypted for the user's account.

use std::fs;
use std::io;
use std::path::Path;

/// `None` if there is no such file; an error if others could read it.
pub fn read(path: &Path, what: &str) -> io::Result<Option<Vec<u8>>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match fs::symlink_metadata(path) {
            Ok(metadata) if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 => {
                return Err(io::Error::other(format!("Unsafe permissions on {what}")));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    #[cfg(windows)]
    let bytes = dpapi(&bytes, false)?;
    #[cfg(not(unix))]
    let _ = what;
    Ok(Some(bytes))
}

pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    #[cfg(windows)]
    return crate::config::atomic_write(path, &dpapi(bytes, true)?);
    #[cfg(not(windows))]
    crate::config::atomic_write(path, bytes)
}

#[cfg(windows)]
fn dpapi(input: &[u8], protect: bool) -> io::Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: input.len().try_into().map_err(io::Error::other)?,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    let ok = unsafe {
        if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let data = slice.to_vec();
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(data)
}
