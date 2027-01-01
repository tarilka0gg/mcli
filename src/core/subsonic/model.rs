use super::login::Login;
use crate::core::types::{TrackId, TrackMeta, TrackSource};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// The ids and the names are enough to play it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubSong {
    /// Ids mean nothing on another server.
    pub server: String,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// The picture's id.
    #[serde(default)]
    pub cover: Option<String>,
    /// As in the file's name: `flac`.
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub kbps: Option<u32>,
    #[serde(default)]
    pub bit_depth: Option<u8>,
    #[serde(default)]
    pub sample_rate: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Artist,
    Album,
    Playlist,
}

/// Something to open: an artist has albums in it, the others songs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubList {
    pub kind: Kind,
    pub id: String,
    pub title: String,
    /// Whose album it is.
    #[serde(default)]
    pub artist: String,
    /// The year, how many songs.
    #[serde(default)]
    pub info: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubRow {
    List(SubList),
    Song(SubSong),
}

/// What mcli plays as it is. The server is asked to turn the rest into MP3.
const PLAYED_HERE: [&str; 15] = [
    "mp3", "flac", "ogg", "oga", "opus", "m4a", "m4b", "mp4", "aac", "alac", "wav", "wave", "webm",
    "mka", "mkv",
];

/// For the ones above the best there is in MP3.
const CONVERTED_KBPS: &str = "320";

/// Ids are numbers on some servers.
fn word(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn number<T: TryFrom<u64>>(value: &Value) -> Option<T> {
    value.as_u64().filter(|number| *number > 0)?.try_into().ok()
}

/// Old servers leave out the brackets around a single thing.
pub fn many(value: &Value) -> &[Value] {
    match value {
        Value::Array(items) => items,
        Value::Object(_) => std::slice::from_ref(value),
        _ => &[],
    }
}

fn count(number: u64, what: &str) -> String {
    format!("{number} {what}{}", if number == 1 { "" } else { "s" })
}

impl SubSong {
    pub fn parse(server: &str, item: &Value) -> Option<Self> {
        if item["isDir"] == true || item["isVideo"] == true {
            return None;
        }
        Some(Self {
            server: server.to_owned(),
            id: word(&item["id"])?,
            title: word(&item["title"]).unwrap_or_else(|| "Untitled".into()),
            artist: word(&item["displayArtist"]).or_else(|| word(&item["artist"])).unwrap_or_default(),
            album: word(&item["album"]).unwrap_or_default(),
            duration_ms: number::<u64>(&item["duration"]).map(|seconds| seconds * 1000),
            cover: word(&item["coverArt"]),
            format: word(&item["suffix"]).unwrap_or_default().to_lowercase(),
            kbps: number(&item["bitRate"]),
            bit_depth: number(&item["bitDepth"]),
            sample_rate: number(&item["samplingRate"]),
        })
    }

    pub fn track_id(&self) -> TrackId {
        let mut hasher = DefaultHasher::new();
        ("subsonic:", &self.server, &self.id).hash(&mut hasher);
        hasher.finish()
    }

    /// Does the server have to convert it? Then it cannot be seeked in.
    pub fn converted(&self) -> bool {
        !self.format.is_empty() && !PLAYED_HERE.contains(&&*self.format)
    }

    pub fn to_meta(&self, login: &Login) -> TrackMeta {
        let id = ("id", &*self.id);
        let (url, ext) = if self.converted() {
            let fields = [id, ("format", "mp3"), ("maxBitRate", CONVERTED_KBPS)];
            (login.address("stream", &fields), "mp3")
        } else {
            (login.address("stream", &[id, ("format", "raw")]), &*self.format)
        };
        let cover_url = self
            .cover
            .as_deref()
            .map(|cover| login.address("getCoverArt", &[("id", cover), ("size", "600")]));
        let codec = self.format.to_uppercase();
        TrackMeta {
            id: self.track_id(),
            file_name: format!("subsonic-{}.{ext}", self.id),
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            year: None,
            album_artist: None,
            track_number: None,
            disc_number: None,
            duration_ms: self.duration_ms,
            container: ext.to_owned(),
            codec: if self.converted() { format!("{codec} as MP3") } else { codec },
            sample_rate: self.sample_rate.filter(|_| !self.converted()),
            channels: None,
            bit_depth: self.bit_depth.filter(|_| !self.converted()),
            bitrate_kbps: self.kbps.filter(|_| !self.converted()),
            file_size: 0,
            mtime_secs: 0,
            first_seen_secs: 0,
            search_haystack: format!("{} {} subsonic", self.title, self.artist).to_lowercase(),
            source: TrackSource::HttpVod {
                url,
                ext: ext.to_owned(),
                headers: Vec::new(),
                cover_url,
            },
        }
    }
}

impl SubList {
    pub fn parse(kind: Kind, item: &Value) -> Option<Self> {
        let songs = || number::<u64>(&item["songCount"]).map(|songs| count(songs, "song"));
        let info = match kind {
            Kind::Artist => [number::<u64>(&item["albumCount"]).map(|albums| count(albums, "album")), None],
            Kind::Album => [number::<u64>(&item["year"]).map(|year| year.to_string()), songs()],
            Kind::Playlist => [word(&item["owner"]), songs()],
        };
        let artist = if kind == Kind::Album { &item["displayArtist"] } else { &Value::Null };
        Some(Self {
            kind,
            id: word(&item["id"])?,
            title: word(&item["name"]).or_else(|| word(&item["title"])).unwrap_or_else(|| "Untitled".into()),
            artist: word(artist)
                .or_else(|| word(&item["artist"]).filter(|_| kind == Kind::Album))
                .unwrap_or_default(),
            info: info.into_iter().flatten().collect::<Vec<_>>().join(" · "),
        })
    }
}
