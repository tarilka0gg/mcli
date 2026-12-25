use crate::core::secret_file;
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
        let Some(bytes) = secret_file::read(&self.0, "SoundCloud session file")? else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| io::Error::other("SoundCloud session file is corrupted"))
    }

    pub fn save(&self, session: &StoredScSession) -> io::Result<()> {
        let bytes = serde_json::to_vec(session)
            .map_err(|_| io::Error::other("Saving SoundCloud session"))?;
        secret_file::write(&self.0, &bytes)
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
