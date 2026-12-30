//! Songs SoundCloud keeps to itself (Go+, encrypted, not in this country)
//! are looked for on YouTube, where most are free to hear.

use crate::core::sc::api::{Refusal, ResolvedScAudio, ScApi};
use crate::core::sc::model::ScTrackItem;
use super::api::{Client, Kind};
use super::matching::{VIDEO_LENGTH_MS, Wanted};
use super::model::YtTrack;
use super::streams::{PAUSE, Stream, Streams};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Where a SoundCloud song may come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Version {
    SoundCloudOnly,
    /// From YouTube if SoundCloud does not play it.
    Any,
    /// From YouTube, but not the video with this id.
    Another(String),
}

/// A song ready to play.
pub enum Opened {
    SoundCloud(ResolvedScAudio),
    YouTube {
        song: YtTrack,
        stream: Stream,
        /// Why SoundCloud did not.
        why: String,
    },
}

pub const NOT_FOUND: &str = "not found on YouTube either";
/// So many uploads are tried before giving up on a song.
const TRIES: usize = 3;
const PAUSE_LENGTH: Duration = Duration::from_secs(300);

/// What was found for one song.
#[derive(Default)]
struct Versions {
    found: Vec<YtTrack>,
    /// Only for who asks for another version: their length is less close.
    others: Vec<YtTrack>,
    /// The videos were looked through too.
    all: bool,
}

/// The songs found before, or picked by the user, by SoundCloud's number for
/// them: nothing is searched for twice.
#[derive(Default)]
struct Known {
    path: Option<PathBuf>,
    songs: BTreeMap<String, YtTrack>,
}

impl Known {
    fn load(path: PathBuf) -> Self {
        let bytes = std::fs::read(&path).unwrap_or_default();
        Self {
            songs: serde_json::from_slice(&bytes).unwrap_or_default(),
            path: Some(path),
        }
    }

    fn set(&mut self, song: &str, track: &YtTrack) {
        if self.songs.get(song).is_some_and(|known| known.id == track.id) {
            return;
        }
        self.songs.insert(song.to_owned(), track.clone());
        if let Some(path) = &self.path
            && let Ok(bytes) = serde_json::to_vec(&self.songs)
        {
            let _ = crate::config::atomic_write(path, &bytes);
        }
    }
}

pub struct Finder {
    client: Client,
    streams: Streams,
    versions: HashMap<String, Versions>,
    known: Known,
    /// YouTube wants to be left alone until then.
    pause: Option<Instant>,
}

impl Finder {
    /// `known`: the file that keeps what was found.
    pub fn new(known: PathBuf) -> Self {
        Self::with(Client::default(), Streams::default(), known)
    }

    pub fn with(client: Client, streams: Streams, known: PathBuf) -> Self {
        Self {
            client,
            streams,
            versions: HashMap::new(),
            known: Known::load(known),
            pause: None,
        }
    }

    pub fn open(
        &mut self,
        api: &mut ScApi,
        item: &ScTrackItem,
        version: &Version,
    ) -> Result<Opened, String> {
        let (why, wanted) = match api.open_song(item) {
            Ok(audio) => return Ok(Opened::SoundCloud(audio)),
            Err(Refusal {
                message,
                wanted: Some(wanted),
            }) if *version != Version::SoundCloudOnly => (message, wanted),
            Err(refusal) => return Err(refusal.message),
        };
        let number = item.number();
        let found = match version {
            Version::Another(current) => self.another(&number, &wanted, current),
            _ => self.find(&number, &wanted),
        };
        let (song, stream) = found.map_err(|error| match version {
            Version::Another(_) => error,
            _ => format!("{why} · {error}"),
        })?;
        self.known.set(&number, &song);
        Ok(Opened::YouTube { song, stream, why })
    }

    /// The song with this number, ready to play. `wanted` tells it apart.
    fn find(&mut self, number: &str, wanted: &Wanted) -> Result<(YtTrack, Stream), String> {
        if let Some(track) = self.known.songs.get(number).cloned()
            && let Ok(stream) = self.streams.open(&track.id)
        {
            return Ok((track, stream));
        }
        if !self.versions.contains_key(number) {
            let versions = self.look(wanted)?;
            self.versions.insert(number.to_owned(), versions);
        }
        let mut found = self.versions[number].found.clone();
        found.truncate(TRIES);
        self.first_that_plays(found)
    }

    /// Another version than `current`; the one after it, and after the last
    /// the first again.
    fn another(
        &mut self,
        number: &str,
        wanted: &Wanted,
        current: &str,
    ) -> Result<(YtTrack, Stream), String> {
        let mut versions = match self.versions.remove(number) {
            Some(versions) => versions,
            None => self.look(wanted)?,
        };
        let last = versions.found.last().is_none_or(|track| track.id == current);
        if last && !versions.all {
            let videos = match self.search(Kind::Videos, &wanted.query()) {
                Ok(videos) => videos,
                Err(error) => {
                    self.versions.insert(number.to_owned(), versions);
                    return Err(error);
                }
            };
            versions.all = true;
            versions.others.extend(wanted.pick(videos, Some(VIDEO_LENGTH_MS)));
            for track in std::mem::take(&mut versions.others) {
                if versions.found.iter().all(|known| known.id != track.id) {
                    versions.found.push(track);
                }
            }
        }
        let mut others = versions.found.clone();
        self.versions.insert(number.to_owned(), versions);
        if let Some(at) = others.iter().position(|track| track.id == current) {
            others.rotate_left(at);
            others.remove(0);
        }
        if others.is_empty() {
            return Err("YouTube has no other version of this song".into());
        }
        self.first_that_plays(others)
    }

    /// The label's uploads first, by name and then by the recording's number;
    /// other people's videos only if there are none.
    fn look(&mut self, wanted: &Wanted) -> Result<Versions, String> {
        let songs = self.search(Kind::Songs, &wanted.query())?;
        let others = wanted.pick(songs.clone(), Some(VIDEO_LENGTH_MS));
        let mut found = wanted.pick(songs, None);
        if found.is_empty()
            && let Some(isrc) = &wanted.isrc
        {
            found = wanted.pick(self.search(Kind::Songs, isrc)?, None);
        }
        let all = found.is_empty();
        if all {
            found = wanted.pick(self.search(Kind::Videos, &wanted.query())?, None);
        }
        Ok(Versions { found, others, all })
    }

    fn search(&mut self, kind: Kind, query: &str) -> Result<Vec<YtTrack>, String> {
        if self.pause.is_some_and(|until| Instant::now() < until) {
            return Err(PAUSE.into());
        }
        let page = self.client.search(kind, query, YtTrack::parse);
        let wait = page.as_ref().is_err_and(|error| error == PAUSE);
        self.pause = wait.then(|| Instant::now() + PAUSE_LENGTH);
        Ok(page?.items)
    }

    fn first_that_plays(&mut self, found: Vec<YtTrack>) -> Result<(YtTrack, Stream), String> {
        let mut error = NOT_FOUND.to_owned();
        for track in found {
            match self.streams.open(&track.id) {
                Ok(stream) => return Ok((track, stream)),
                Err(message) => error = message,
            }
        }
        Err(error)
    }
}
