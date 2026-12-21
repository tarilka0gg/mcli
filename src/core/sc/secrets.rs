use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
pub struct StoredScSession {
    pub token: String,
    /// Buys a new access token when the 24-hour one runs out (newer logins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
}

impl std::fmt::Debug for StoredScSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StoredScSession")
            .field("user_id", &self.user_id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct ScSecretStore(PathBuf);

impl ScSecretStore {
    pub fn new(directory: &Path) -> Self {
        Self(directory.join("sc-session"))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Held while the login is renewed: the refresh token works only once.
    pub fn lock(&self) -> io::Result<fs::File> {
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.0.with_file_name("sc-session.lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    pub fn load(&self) -> io::Result<Option<StoredScSession>> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            match fs::symlink_metadata(&self.0) {
                Ok(metadata)
                    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 =>
                {
                    return Err(io::Error::other(
                        "Unsafe permissions on SoundCloud session file",
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        let bytes = match fs::read(&self.0) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        #[cfg(windows)]
        let bytes = dpapi(&bytes, false)?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| io::Error::other("SoundCloud session file is corrupted"))
    }

    pub fn save(&self, session: &StoredScSession) -> io::Result<()> {
        let bytes = serde_json::to_vec(session)
            .map_err(|_| io::Error::other("Saving SoundCloud session"))?;
        #[cfg(windows)]
        return crate::config::atomic_write(&self.0, &dpapi(&bytes, true)?);
        #[cfg(not(windows))]
        crate::config::atomic_write(&self.0, &bytes)
    }

    pub fn clear(&self) -> io::Result<()> {
        // a renewal in flight must not write the login back afterwards
        let _lock = self.lock();
        match fs::remove_file(&self.0) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sc_secret_store_round_trips_and_redacts_debug() {
        let dir =
            std::env::temp_dir().join(format!("music-cli-sc-test-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let store = ScSecretStore::new(&dir);
        assert!(store.load().unwrap().is_none());
        let session = StoredScSession {
            token: "2-299999-test-secret".into(),
            refresh_token: Some("refresh-test-secret".into()),
            user_id: Some("12345".into()),
            username: Some("dj_test".into()),
        };
        store.save(&session).unwrap();
        let loaded = store.load().unwrap().unwrap();
        assert_eq!(loaded.token, "2-299999-test-secret");
        assert!(!format!("{loaded:?}").contains("2-299999-test-secret"));
        assert_eq!(loaded.refresh_token.as_deref(), Some("refresh-test-secret"));
        assert!(!format!("{loaded:?}").contains("refresh-test-secret"));
        store.clear().unwrap();
        assert!(store.load().unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
