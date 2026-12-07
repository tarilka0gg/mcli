mod sources;

use super::{inspect_file, is_supported_audio, regular_file, sanitize_text};
use crate::config::{atomic_write, lock_atomic_write};
use crate::core::diagnostics::redact;
use crate::core::stream::CancelOnDrop;
use crate::core::types::{TrackMeta, TrackSource};
use crossbeam_channel::{Receiver, bounded};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};


const MAX_STORE_BYTES: u64 = 32 * 1024 * 1024;
const VERSION: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct OriginalTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: Option<u64>,
    pub path: Option<PathBuf>,
}

impl OriginalTrack {
    pub fn clean(&mut self) {
        self.title = sanitize_text(&self.title);
        self.artist = sanitize_text(&self.artist);
        self.album = sanitize_text(&self.album);
        self.duration_ms = self.duration_ms.filter(|&ms| ms > 0);
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Resolution {
    Local(PathBuf),
    /// Matched to YouTube Music by an older release; no longer playable.
    YouTube(serde_json::Value),
    Missed(String),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ImportedEntry {
    pub original: OriginalTrack,
    pub resolution: Resolution,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ImportedPlaylist {
    pub name: String,
    pub entries: Vec<ImportedEntry>,
    #[serde(default)]
    pub note: Option<String>,
}

impl ImportedPlaylist {
    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for entry in &self.entries {
            counts.record(&entry.resolution);
        }
        counts
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub local: usize,
    pub missed: usize,
}

impl Counts {
    fn record(&mut self, resolution: &Resolution) {
        match resolution {
            Resolution::Local(_) => self.local += 1,
            Resolution::YouTube(_) | Resolution::Missed(_) => self.missed += 1,
        }
    }

    pub fn total(self) -> usize {
        self.local + self.missed
    }
}

#[derive(Deserialize, Serialize)]
#[serde(default)]
pub struct Store {
    version: u32,
    pub playlists: Vec<ImportedPlaylist>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            version: VERSION,
            playlists: Vec::new(),
        }
    }
}

impl Store {
    pub fn load(path: &Path) -> io::Result<Self> {
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let mut data = Vec::new();
        file.take(MAX_STORE_BYTES + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX_STORE_BYTES {
            return Err(io::Error::other("Файл плейлистов слишком большой"));
        }
        let store: Self = serde_json::from_slice(&data)?;
        if store.version > VERSION {
            return Err(io::Error::other(
                "Нужна новая версия плеера для чтения плейлистов",
            ));
        }
        Ok(store)
    }

    fn append(
        path: &Path,
        playlist: ImportedPlaylist,
        cancelled: &AtomicBool,
    ) -> io::Result<Option<Self>> {
        let _lock = lock_atomic_write(path)?;
        if cancelled.load(Ordering::Acquire) {
            return Ok(None);
        }
        // Reload under the lock so imports from two player instances cannot overwrite each other.
        let mut store = Self::load(path)?;
        store.version = VERSION;
        store.playlists.push(playlist);
        let bytes = serde_json::to_vec(&store)?;
        if bytes.len() as u64 > MAX_STORE_BYTES {
            return Err(io::Error::other(
                "Достигнут предел размера файла плейлистов",
            ));
        }
        if cancelled.load(Ordering::Acquire) {
            return Ok(None);
        }
        atomic_write(path, &bytes)?;
        Ok(Some(store))
    }
}

#[derive(Clone, Default)]
pub struct Progress {
    pub name: String,
    pub total: usize,
    pub counts: Counts,
}

pub enum Outcome {
    Saved(Store),
    Cancelled,
    Failed(String),
}

pub struct ImportJob {
    pub result: Receiver<Outcome>,
    pub progress: Arc<Mutex<Progress>>,
    cancel: CancelOnDrop,
}

impl ImportJob {
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

pub fn spawn(input: String, local: Vec<TrackMeta>, path: PathBuf) -> io::Result<ImportJob> {
    let (sender, result) = bounded(1);
    let cancel = CancelOnDrop::default();
    let flag = cancel.flag();
    let progress = Arc::new(Mutex::new(Progress::default()));
    let feedback = Arc::clone(&progress);
    std::thread::Builder::new()
        .name("playlist-import".into())
        .spawn(move || {
            let outcome = run(&input, &local, &path, &flag, &feedback);
            let _ = sender.send(outcome);
        })?;
    Ok(ImportJob {
        result,
        progress,
        cancel,
    })
}

fn run(
    input: &str,
    local: &[TrackMeta],
    path: &Path,
    cancelled: &AtomicBool,
    progress: &Mutex<Progress>,
) -> Outcome {
    let source = sources::read(input);
    if cancelled.load(Ordering::Acquire) {
        return Outcome::Cancelled;
    }
    let source = match source {
        Ok(source) => source,
        Err(message) => return Outcome::Failed(message),
    };
    *progress.lock().unwrap() = Progress {
        name: source.name.clone(),
        total: source.tracks.len(),
        ..Progress::default()
    };

    let index = LocalMatches::new(local);
    let mut entries = Vec::with_capacity(source.tracks.len());
    for (original, skip) in source.tracks {
        if cancelled.load(Ordering::Acquire) {
            return Outcome::Cancelled;
        }
        let resolution = resolve(&original, skip, &index, |_| {
            Some(Resolution::Missed("Not found in the local library".into()))
        });
        let Some(resolution) = resolution else {
            return Outcome::Cancelled;
        };
        progress.lock().unwrap().counts.record(&resolution);
        entries.push(ImportedEntry {
            original,
            resolution,
        });
    }
    let playlist = ImportedPlaylist {
        name: source.name,
        entries,
        note: source.note,
    };
    match Store::append(path, playlist, cancelled) {
        Ok(Some(store)) => Outcome::Saved(store),
        Ok(None) => Outcome::Cancelled,
        Err(error) => Outcome::Failed(format!(
            "Не удалось сохранить плейлист · {}",
            redact(&error.to_string())
        )),
    }
}

fn normalized(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .filter(|ch| ch.is_alphanumeric())
        .collect()
}

fn primary_artist(text: &str) -> String {
    normalized(text.split([',', ';']).next().unwrap_or(text))
}

fn artist_score(expected: &str, actual: &str) -> Option<i32> {
    let artist = normalized(expected);
    if artist.is_empty() {
        return Some(0);
    }
    if artist == normalized(actual) {
        return Some(30);
    }
    let primary = primary_artist(expected);
    (!primary.is_empty() && primary == primary_artist(actual)).then_some(20)
}

struct LocalMatches<'a> {
    by_title: HashMap<String, Vec<(&'a TrackMeta, &'a Path)>>,
}

impl<'a> LocalMatches<'a> {
    fn new(local: &'a [TrackMeta]) -> Self {
        let mut by_title = HashMap::<_, Vec<_>>::new();
        for track in local {
            if let TrackSource::Local(path) = &track.source {
                by_title
                    .entry(normalized(&track.title))
                    .or_default()
                    .push((track, path.as_path()));
            }
        }
        Self { by_title }
    }

    fn find(&self, track: &OriginalTrack) -> Option<PathBuf> {
        if let Some(path) = &track.path
            && path.is_absolute()
            && is_supported_audio(path)
            && regular_file(path)
        {
            return Some(path.clone());
        }

        let title = normalized(&track.title);
        if title.is_empty() {
            return None;
        }
        let artist_missing = normalized(&track.artist).is_empty();
        let candidates = self.by_title.get(&title)?;
        let album = normalized(&track.album);
        let mut best = None::<((i32, bool, u64), &TrackMeta, &Path)>;
        let mut ambiguous = false;
        for &(candidate, path) in candidates {
            let Some(artist) = artist_score(&track.artist, &candidate.artist) else {
                continue;
            };
            let album_match = !album.is_empty() && album == normalized(&candidate.album);
            let score = (artist, album_match, candidate.quality_score());
            if !regular_file(path) {
                continue;
            }
            if let Some((previous, previous_track, _)) = best {
                if artist_missing
                    && album_match == previous.1
                    && normalized(&previous_track.artist) != normalized(&candidate.artist)
                {
                    ambiguous = true;
                } else if album_match && !previous.1 {
                    ambiguous = false;
                }
                if score <= previous {
                    continue;
                }
            }
            best = Some((score, candidate, path));
        }
        best.filter(|_| !ambiguous)
            .map(|(_, _, path)| path.to_path_buf())
    }
}

fn resolve(
    track: &OriginalTrack,
    skip: Option<String>,
    local: &LocalMatches<'_>,
    search: impl FnOnce(&OriginalTrack) -> Option<Resolution>,
) -> Option<Resolution> {
    if let Some(reason) = skip {
        return Some(Resolution::Missed(reason));
    }
    if let Some(path) = local.find(track) {
        return Some(Resolution::Local(path));
    }
    if track.title.is_empty() {
        return Some(Resolution::Missed(
            "Локальный файл не найден, название трека отсутствует".into(),
        ));
    }
    search(track)
}

pub fn local_metadata(path: &Path) -> Option<TrackMeta> {
    is_supported_audio(path)
        .then(|| inspect_file(path, &HashMap::new()))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::library::tests::TestLibrary;

    fn original(artist: &str, title: &str) -> OriginalTrack {
        OriginalTrack {
            artist: artist.into(),
            title: title.into(),
            album: "My Album".into(),
            duration_ms: Some(180_000),
            path: None,
        }
    }

    #[test]
    fn local_path_precedes_normalized_tags_and_title_only_avoids_ambiguity() {
        let fixture = TestLibrary::new();
        let by_name = fixture.track("Queen - Under Pressure.flac");
        let by_path = fixture.file("another/track.opus", b"");
        let other_artist = fixture.track("Covers - Under Pressure.mp3");
        let items = [by_name.clone(), other_artist];
        let index = LocalMatches::new(&items);
        let query = original("  QUEEN ", "Under... PrEsSuRe");
        let resolution =
            resolve(&query, None, &index, |_| panic!("unexpected fallback")).unwrap();
        assert!(
            matches!(resolution, Resolution::Local(path) if by_name.source == TrackSource::Local(path.clone()))
        );
        let query = OriginalTrack {
            path: Some(by_path.clone()),
            ..query
        };
        let resolution =
            resolve(&query, None, &index, |_| panic!("unexpected fallback")).unwrap();
        assert!(matches!(resolution, Resolution::Local(path) if by_path == path));
        assert!(index.find(&original("", "Under Pressure")).is_none());
    }

    #[test]
    fn skipped_tracks_keep_their_reason() {
        let original = original("Artist, Guest", "Song!");
        let preserved = resolve(
            &original,
            Some("Пропуск источника".into()),
            &LocalMatches::new(&[]),
            |_| panic!("unexpected search"),
        )
        .unwrap();
        assert!(matches!(preserved, Resolution::Missed(reason) if reason == "Пропуск источника"));
    }

    fn playlist(name: &str, track: &Path) -> ImportedPlaylist {
        ImportedPlaylist {
            name: name.into(),
            entries: vec![
                ImportedEntry {
                    original: original("A", "B"),
                    resolution: Resolution::Local(track.to_path_buf()),
                },
                ImportedEntry {
                    original: original("Artist", "Song"),
                    resolution: Resolution::YouTube(serde_json::json!({"id": "ExampleId01"})),
                },
                ImportedEntry {
                    original: original("Original", "Not found"),
                    resolution: Resolution::Missed("Нет совпадения".into()),
                },
            ],
            note: Some("Примечание источника".into()),
        }
    }

    #[test]
    fn playlist_store_round_trips_and_appends_atomically_across_instances() {
        let fixture = TestLibrary::new();
        let local = fixture.file("Аудио.flac", b"");
        let path = fixture.0.join("app/playlist-store.json");
        assert!(Store::load(&path).unwrap().playlists.is_empty());
        std::thread::scope(|scope| {
            for name in ["Первая подборка", "Вторая подборка"] {
                let (path, local) = (&path, &local);
                scope.spawn(move || {
                    Store::append(path, playlist(name, local), &AtomicBool::new(false)).unwrap();
                });
            }
        });
        let result = Store::load(&path).unwrap();
        assert_eq!(result.playlists.len(), 2);
        for playlist in result.playlists {
            assert_eq!(
                playlist.counts(),
                Counts {
                    local: 1,
                    missed: 2
                }
            );
            assert!(
                matches!(&playlist.entries[0].resolution, Resolution::Local(saved) if saved == &local)
            );
            assert!(
                matches!(&playlist.entries[1].resolution, Resolution::YouTube(item) if item["id"] == "ExampleId01")
            );
            assert!(
                matches!(&playlist.entries[2].resolution, Resolution::Missed(reason) if reason == "Нет совпадения")
            );
            assert_eq!(playlist.entries[2].original.album, "My Album");
        }
        let before = std::fs::read(&path).unwrap();
        assert!(
            Store::append(&path, playlist("Cancelled", &local), &AtomicBool::new(true))
                .unwrap()
                .is_none()
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(path.parent().unwrap().read_dir().unwrap().count(), 2);
    }

    #[test]
    fn older_store_loads_and_unrecognized_versions_are_preserved() {
        let fixture = TestLibrary::new();
        let path = fixture.file(
            "older.json",
            br#"{"playlists":[{"name":"Old","entries":[]}]}"#,
        );
        assert_eq!(Store::load(&path).unwrap().playlists[0].name, "Old");
        let data = br#"{"version":99,"playlists":[]}"#;
        let future = fixture.file("future.json", data);
        assert!(Store::append(&future, playlist("Song", &path), &AtomicBool::new(false)).is_err());
        assert_eq!(std::fs::read(future).unwrap(), data);
    }
}
