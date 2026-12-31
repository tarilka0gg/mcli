use super::helper::Stream;
use crate::core::types::{TrackId, TrackMeta, TrackSource};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpTrack {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: Option<u64>,
    pub cover_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpPlaylist {
    pub id: String,
    pub title: String,
    pub author: String,
    pub track_count: u64,
    /// An album from a pasted link: its songs come from another place.
    pub album: bool,
    pub cover_url: Option<String>,
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// The picture to draw: big enough for HD, not the largest there is.
fn cover(images: &Value) -> Option<String> {
    let images = images.as_array()?;
    images
        .iter()
        .filter(|image| image["width"].as_u64().is_none_or(|width| width >= 300))
        .min_by_key(|image| image["width"].as_u64().unwrap_or(u64::MAX))
        .or_else(|| images.first())
        .and_then(|image| image["url"].as_str())
        .map(str::to_owned)
}

fn artists(value: &Value) -> String {
    let names: Vec<_> = value["artists"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|artist| artist["name"].as_str())
        .collect();
    names.join(", ")
}

impl SpTrack {
    /// `None` for what is no Spotify song: podcasts, files someone added from
    /// their own computer, songs that are gone.
    pub fn parse(value: &Value) -> Option<Self> {
        if value["is_local"] == true || value["type"].as_str().is_some_and(|kind| kind != "track") {
            return None;
        }
        Some(Self {
            id: valid_id(value["id"].as_str()?)?.to_owned(),
            title: text(&value["name"]),
            artist: artists(value),
            album: text(&value["album"]["name"]),
            duration_ms: value["duration_ms"].as_u64(),
            cover_url: cover(&value["album"]["images"]),
        })
    }

    pub fn uri(&self) -> String {
        format!("spotify:track:{}", self.id)
    }

    pub fn track_id(&self) -> TrackId {
        let mut hasher = DefaultHasher::new();
        "spotify:".hash(&mut hasher);
        self.id.hash(&mut hasher);
        hasher.finish()
    }

    /// `stream`: the helper that plays it, or none for Soloist.
    pub fn to_meta(&self, stream: Stream) -> TrackMeta {
        let (codec, bitrate_kbps) = if stream.is_some() {
            ("Spotify OGG", Some(320))
        } else {
            ("Spotify", None)
        };
        TrackMeta {
            id: self.track_id(),
            source: TrackSource::Spotify {
                uri: self.uri(),
                cover_url: self.cover_url.clone(),
                stream,
            },
            file_name: self.uri(),
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            year: None,
            album_artist: None,
            track_number: None,
            disc_number: None,
            duration_ms: self.duration_ms,
            container: "Spotify".into(),
            codec: codec.into(),
            sample_rate: None,
            channels: None,
            bit_depth: None,
            bitrate_kbps,
            file_size: 0,
            mtime_secs: 0,
            first_seen_secs: 0,
            search_haystack: String::new(),
        }
    }
}

impl SpPlaylist {
    pub fn parse(value: &Value) -> Option<Self> {
        // "tracks" is the older name of "items"
        let songs = [&value["items"]["total"], &value["tracks"]["total"]];
        Some(Self {
            id: valid_id(value["id"].as_str()?)?.to_owned(),
            title: text(&value["name"]),
            author: text(&value["owner"]["display_name"]),
            track_count: songs.iter().find_map(|total| total.as_u64()).unwrap_or(0),
            album: false,
            cover_url: None,
        })
    }

    pub fn parse_album(value: &Value) -> Option<Self> {
        Some(Self {
            id: valid_id(value["id"].as_str()?)?.to_owned(),
            title: text(&value["name"]),
            author: artists(value),
            track_count: value["total_tracks"].as_u64().unwrap_or(0),
            album: true,
            cover_url: cover(&value["images"]),
        })
    }
}

/// Ids go into addresses.
fn valid_id(id: &str) -> Option<&str> {
    let good = (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric());
    good.then_some(id)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Link {
    Track(String),
    Playlist(String),
    Album(String),
}

/// A pasted `https://open.spotify.com/...` address or `spotify:...` name.
pub fn parse_link(pasted: &str) -> Option<Link> {
    let pasted = pasted.trim();
    let parts: Vec<&str> = if let Some(uri) = pasted.strip_prefix("spotify:") {
        uri.split(':').collect()
    } else {
        let address = pasted
            .strip_prefix("https://")
            .or_else(|| pasted.strip_prefix("http://"))?
            .strip_prefix("open.spotify.com/")?;
        let path = address.split(['?', '#']).next()?;
        path.split('/')
            .filter(|part| !part.starts_with("intl-"))
            .collect()
    };
    let id = valid_id(parts.get(1)?)?.to_owned();
    match *parts.first()? {
        "track" => Some(Link::Track(id)),
        "playlist" => Some(Link::Playlist(id)),
        "album" => Some(Link::Album(id)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_names_are_understood() {
        let track = Some(Link::Track("2JRo0gjbX4GrCqBYdRohoo".into()));
        for pasted in [
            "https://open.spotify.com/track/2JRo0gjbX4GrCqBYdRohoo?si=abc",
            " https://open.spotify.com/intl-uk/track/2JRo0gjbX4GrCqBYdRohoo ",
            "spotify:track:2JRo0gjbX4GrCqBYdRohoo",
        ] {
            assert_eq!(parse_link(pasted), track, "{pasted}");
        }
        assert_eq!(
            parse_link("https://open.spotify.com/album/abc"),
            Some(Link::Album("abc".into()))
        );
        for other in [
            "lofi",
            "spotify:track",
            "spotify:track:../me",
            "https://example.com/track/abc",
            "https://open.spotify.com/artist/abc",
        ] {
            assert_eq!(parse_link(other), None, "{other}");
        }
    }

    #[test]
    fn songs_are_read_and_other_things_left_out() {
        let song = json!({
            "id": "abc", "type": "track", "name": "Song", "duration_ms": 200_000,
            "artists": [{"name": "One"}, {"name": "Two"}],
            "album": {"name": "Album", "images": [
                {"url": "big", "width": 640}, {"url": "fits", "width": 300}, {"url": "small", "width": 64}
            ]}
        });
        let track = SpTrack::parse(&song).unwrap();
        assert_eq!(track.artist, "One, Two");
        assert_eq!(track.cover_url.as_deref(), Some("fits"));
        assert_eq!(track.uri(), "spotify:track:abc");
        for (key, value) in [
            ("type", json!("episode")),
            ("is_local", json!(true)),
            ("id", json!(null)),
        ] {
            let mut other = song.clone();
            other[key] = value;
            assert_eq!(SpTrack::parse(&other), None, "{key}");
        }
    }
}
