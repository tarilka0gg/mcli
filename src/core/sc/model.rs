use crate::core::diagnostics::redact;
use crate::core::types::{TrackId, TrackMeta, TrackSource};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ScSection {
    #[default]
    Search,
    Likes,
    Playlists,
}

impl ScSection {
    pub const ALL: [Self; 3] = [Self::Search, Self::Likes, Self::Playlists];

    pub fn index(self) -> usize {
        match self {
            Self::Search => 0,
            Self::Likes => 1,
            Self::Playlists => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Search => "Search",
            Self::Likes => "Likes",
            Self::Playlists => "Playlists",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ScUser {
    pub id: String,
    pub username: String,
}

impl std::fmt::Debug for ScUser {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ScUser")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ScTrackItem {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub duration_ms: Option<u64>,
    pub artwork_url: Option<String>,
    pub permalink_url: Option<String>,
    /// SoundCloud plays it only in its own apps, or only its beginning.
    #[serde(default)]
    pub locked: bool,
}

impl std::fmt::Debug for ScTrackItem {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ScTrackItem")
            .field("id", &self.id)
            .field("title", &redact(&self.title))
            .field("duration_ms", &self.duration_ms)
            .finish_non_exhaustive()
    }
}

impl ScTrackItem {
    /// The bare id, also when SoundCloud gave `soundcloud:tracks:123`.
    pub fn number(&self) -> String {
        let digits: String = self.id.chars().filter(char::is_ascii_digit).collect();
        if digits.is_empty() { self.id.clone() } else { digits }
    }

    pub fn track_id(&self) -> TrackId {
        let mut hasher = DefaultHasher::new();
        "sc:".hash(&mut hasher);
        self.id.hash(&mut hasher);
        hasher.finish()
    }

    pub fn to_stream_meta(&self, url: String, ext: String, codec: String) -> TrackMeta {
        let haystack = format!("{} {} soundcloud", self.title, self.artist).to_lowercase();
        TrackMeta {
            id: self.track_id(),
            source: TrackSource::HttpVod {
                url,
                ext: ext.clone(),
                headers: Vec::new(),
                cover_url: self.artwork_url.clone(),
            },
            file_name: format!("sc-{}.{ext}", self.id),
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: "SoundCloud".to_string(),
            year: None,
            album_artist: None,
            track_number: None,
            disc_number: None,
            duration_ms: self.duration_ms,
            container: ext,
            codec,
            sample_rate: None,
            channels: None,
            bit_depth: None,
            bitrate_kbps: None,
            file_size: 0,
            mtime_secs: 0,
            first_seen_secs: 0,
            search_haystack: haystack,
        }
    }

    pub fn to_cached_meta(&self, path: PathBuf, ext: String, codec: String) -> TrackMeta {
        let haystack = format!("{} {} soundcloud", self.title, self.artist).to_lowercase();
        TrackMeta {
            id: self.track_id(),
            source: TrackSource::Local(path),
            file_name: format!("sc-{}.{ext}", self.id),
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: "SoundCloud".to_string(),
            year: None,
            album_artist: None,
            track_number: None,
            disc_number: None,
            duration_ms: self.duration_ms,
            container: ext,
            codec,
            sample_rate: None,
            channels: None,
            bit_depth: None,
            bitrate_kbps: None,
            file_size: 0,
            mtime_secs: 0,
            first_seen_secs: 0,
            search_haystack: haystack,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScPlaylist {
    pub id: String,
    pub title: String,
    pub author: String,
    pub track_count: u32,
    #[serde(default)]
    pub artwork_url: Option<String>,
}
