pub mod imported;
pub mod index;
pub mod playlists;

use crate::config::atomic_write;
use crate::core::types::{SortDir, SortField, TrackId, TrackMeta, TrackSource};
use crossbeam_channel::Sender;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, DirEntry, Metadata};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CACHE_VERSION: u32 = 3;

const SUPPORTED_EXTS: &[&str] = &[
    "flac", "wav", "mp3", "ogg", "oga", "opus", "m4a", "aac", "alac", "webm", "mka",
];

#[derive(Debug, Clone)]
pub struct LibraryEvent {
    pub generation: u64,
    pub update: ScanUpdate,
}

#[derive(Debug, Clone)]
pub enum ScanUpdate {
    CacheLoaded(Vec<TrackMeta>),
    Batch(ScanBatch),
    Finished { errors: usize, cacheable: bool },
}

#[derive(Debug, Clone, Default)]
pub struct ScanBatch {
    pub tracks: Vec<TrackMeta>,
    pub directories: Vec<PathBuf>,
    pub playlists: Vec<PathBuf>,
}

impl ScanBatch {
    fn len(&self) -> usize {
        self.tracks.len() + self.directories.len() + self.playlists.len()
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct LibraryCacheFile {
    version: u32,
    tracks: Vec<TrackMeta>,
}

pub fn is_supported_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            let lower = ext.to_ascii_lowercase();
            SUPPORTED_EXTS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioProbe {
    Found,
    Empty,
    Inconclusive,
}

enum LibraryEntry {
    Directory(PathBuf),
    Audio(PathBuf),
    Playlist(PathBuf),
    Skip,
}

fn classify_entry(entry: DirEntry) -> std::io::Result<LibraryEntry> {
    let path = entry.path();
    #[cfg(windows)]
    let kind = {
        let metadata = fs::symlink_metadata(&path)?;
        if is_link(&metadata) {
            return Ok(LibraryEntry::Skip);
        }
        metadata.file_type()
    };
    #[cfg(not(windows))]
    let kind = entry.file_type()?;
    Ok(if kind.is_symlink() {
        LibraryEntry::Skip
    } else if kind.is_dir() {
        if entry.file_name() == crate::core::sc::save::STAGING {
            LibraryEntry::Skip
        } else {
            LibraryEntry::Directory(path)
        }
    } else if kind.is_file() && is_supported_audio(&path) {
        LibraryEntry::Audio(path)
    } else if kind.is_file() && playlists::is_playlist(&path) {
        LibraryEntry::Playlist(path)
    } else {
        LibraryEntry::Skip
    })
}

pub(crate) fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

pub fn regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|md| md.is_file() && !is_link(&md))
}

pub fn real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|md| md.is_dir() && !is_link(&md))
}

pub fn dir_contains_audio(dir: &Path) -> AudioProbe {
    let deadline = Instant::now() + Duration::from_millis(150);
    probe_audio(dir, 4096, || Instant::now() >= deadline)
}

fn probe_audio(dir: &Path, mut budget: usize, cancelled: impl Fn() -> bool) -> AudioProbe {
    let mut stack = vec![dir.to_path_buf()];
    let mut result = AudioProbe::Empty;
    let mut step = || {
        if budget == 0 || cancelled() {
            return false;
        }
        budget -= 1;
        true
    };
    while let Some(dir) = stack.pop() {
        if !step() {
            return AudioProbe::Inconclusive;
        }
        if !real_directory(&dir) {
            continue;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            result = AudioProbe::Inconclusive;
            continue;
        };
        for entry in entries {
            if !step() {
                return AudioProbe::Inconclusive;
            }
            match entry.and_then(classify_entry) {
                Ok(LibraryEntry::Directory(path)) => stack.push(path),
                Ok(LibraryEntry::Audio(_)) => return AudioProbe::Found,
                Ok(LibraryEntry::Skip | LibraryEntry::Playlist(_)) => {}
                Err(_) => result = AudioProbe::Inconclusive,
            }
        }
    }
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::AtomicU64;

    pub(crate) struct TestLibrary(pub PathBuf);

    impl TestLibrary {
        pub(crate) fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join(format!("library-test-{}-{stamp}-{id}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub(crate) fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }

        pub(crate) fn track(&self, name: &str) -> TrackMeta {
            inspect_file(&self.file(name, b""), &HashMap::new()).unwrap()
        }
    }

    impl Drop for TestLibrary {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn probe_can_abort_before_walking_the_tree() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(probe_audio(&cwd, 0, || false), AudioProbe::Inconclusive);
        assert_eq!(
            probe_audio(&cwd, usize::MAX, || true),
            AudioProbe::Inconclusive
        );
    }

    #[test]
    fn legacy_cache_loads_fast_then_refreshes_tags_once_and_preserves_first_seen() {
        use lofty::config::WriteOptions;
        use lofty::tag::{Tag, TagExt, TagType};

        let fixture = TestLibrary::new();
        let wav = fixture.file("music/track.wav", b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\0");
        let mut tag = Tag::new(TagType::Id3v2);
        tag.insert_text(ItemKey::AlbumArtist, "Various Artists".to_owned());
        tag.save_to_path(&wav, WriteOptions::default()).unwrap();
        let inspected = inspect_file(&wav, &HashMap::new()).unwrap();
        assert_eq!(inspected.album_artist.as_deref(), Some("Various Artists"));

        let cache = fixture.0.join("library_cache.json");
        let mut legacy = serde_json::to_value(inspected).unwrap();
        legacy.as_object_mut().unwrap().remove("album_artist");
        legacy["first_seen_secs"] = serde_json::json!(42);
        legacy["title"] = serde_json::json!("cached title");
        fs::write(
            &cache,
            serde_json::to_vec(&serde_json::json!({
                "version": 1, "tracks": [legacy],
            }))
            .unwrap(),
        )
        .unwrap();

        let scan = || {
            let mut updates = Vec::new();
            run_scan(
                vec![fixture.0.join("music")],
                Some(&cache),
                |event| {
                    updates.push(event);
                    true
                },
                || false,
            );
            updates
        };
        let updates = scan();
        let ScanUpdate::CacheLoaded(cached) = &updates[0] else {
            panic!("missing fast cache load")
        };
        assert_eq!(cached[0].title, "cached title");
        assert_eq!(cached[0].album_artist, None);
        let ScanUpdate::Batch(batch) = &updates[1] else {
            panic!("missing scanned tracks")
        };
        let mut refreshed = batch.tracks[0].clone();
        assert_eq!(refreshed.album_artist.as_deref(), Some("Various Artists"));
        assert_eq!(refreshed.first_seen_secs, 42);
        assert_eq!(refreshed.title, "track");

        // A current cache entry with matching size and mtime must bypass tag inspection.
        refreshed.title = "current cache hit".into();
        save_cache_at(&cache, [refreshed]);
        let updates = scan();
        let ScanUpdate::Batch(batch) = &updates[1] else {
            panic!("missing scanned tracks")
        };
        assert_eq!(batch.tracks[0].title, "current cache hit");
        assert_eq!(batch.tracks[0].first_seen_secs, 42);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_name_that_is_not_utf8_is_shown_and_does_not_lose_the_cache() {
        use std::os::unix::ffi::OsStrExt;
        let fixture = TestLibrary::new();
        let plain = fixture.track("plain.mp3");
        let odd_path = fixture
            .0
            .join(std::ffi::OsStr::from_bytes(b"caf\xe9.mp3"));
        fs::write(&odd_path, b"").unwrap();
        let odd = inspect_file(&odd_path, &HashMap::new()).unwrap();
        assert_eq!(odd.title, "caf\u{fffd}");
        let cache = fixture.0.join("library_cache.json");
        save_cache_at(&cache, [plain.clone(), odd]);
        let loaded = load_cache(&cache);
        assert_eq!(loaded.tracks.len(), 1);
        let TrackSource::Local(path) = &plain.source else {
            unreachable!()
        };
        assert!(loaded.tracks.contains_key(path));
    }

    #[test]
    fn scanner_discovers_empty_directories_and_playlists_and_skips_cyclic_links() {
        let fixture = TestLibrary::new();
        let root = fixture.0.join("music");
        let directory = root.join("child");
        let empty = directory.join("empty");
        fs::create_dir_all(&empty).unwrap();
        let track = fixture.track("music/child/track.mp3");
        let playlist = fixture.file("music/child/list.M3U8", b"#EXTM3U");
        let link = directory.join("loop");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&root, &link).unwrap();
        #[cfg(windows)]
        {
            // Create the junction on the local build volume when the workspace is a share.
            let args = format!("mklink /J \"{}\" \"{}\"", link.display(), root.display());
            use std::os::windows::process::CommandExt;
            let result = std::process::Command::new("cmd.exe")
                .args(["/D", "/S", "/C"])
                .raw_arg(format!("\"{args}\""))
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        assert!(!real_directory(&link));
        let mut tracks = Vec::new();
        let mut directories = Vec::new();
        let mut playlists = Vec::new();
        let mut finished = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        run_scan(
            vec![root.clone()],
            Some(&fixture.0.join("cache.json")),
            |event| {
                match event {
                    ScanUpdate::Batch(batch) => {
                        tracks.extend(batch.tracks.into_iter().map(|track| track.id));
                        directories.extend(batch.directories);
                        playlists.extend(batch.playlists);
                    }
                    ScanUpdate::Finished { errors, .. } => {
                        assert_eq!(errors, 0);
                        finished = true;
                    }
                    ScanUpdate::CacheLoaded(_) => unreachable!(),
                }
                true
            },
            || Instant::now() >= deadline,
        );
        #[cfg(unix)]
        fs::remove_file(&link).unwrap();
        #[cfg(windows)]
        fs::remove_dir(&link).unwrap();
        assert!(finished);
        assert_eq!(directories, [root, directory, empty]);
        assert_eq!(tracks, [track.id]);
        assert_eq!(playlists, [playlist]);
    }
}

pub fn stable_track_id(path: &Path) -> TrackId {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    #[cfg(windows)]
    path.components()
        .collect::<PathBuf>()
        .to_string_lossy()
        .to_lowercase()
        .hash(&mut hasher);
    #[cfg(not(windows))]
    path.hash(&mut hasher);
    hasher.finish()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Default)]
struct LibraryCache {
    current: bool,
    tracks: HashMap<PathBuf, TrackMeta>,
}

fn load_cache(path: &Path) -> LibraryCache {
    let Ok(bytes) = fs::read(path) else {
        return LibraryCache::default();
    };
    let Ok(cache) = serde_json::from_slice::<LibraryCacheFile>(&bytes) else {
        return LibraryCache::default();
    };
    if !(1..=CACHE_VERSION).contains(&cache.version) {
        return LibraryCache::default();
    }
    LibraryCache {
        current: cache.version == CACHE_VERSION,
        tracks: cache
            .tracks
            .into_iter()
            .filter_map(|mut track| {
                let TrackSource::Local(path) = &track.source else {
                    return None;
                };
                track.id = stable_track_id(path);
                Some((path.clone(), track))
            })
            .collect(),
    }
}

pub(crate) fn save_cache_at(path: &Path, tracks: impl IntoIterator<Item = TrackMeta>) {
    // JSON holds no other names: one such file must not cost everyone the
    // cache, so it is just read again next time.
    let file = LibraryCacheFile {
        version: CACHE_VERSION,
        tracks: tracks
            .into_iter()
            .filter(|track| !matches!(&track.source, TrackSource::Local(path) if path.to_str().is_none()))
            .collect(),
    };
    if let Ok(bytes) = serde_json::to_vec(&file) {
        let _ = atomic_write(path, &bytes);
    }
}

pub fn spawn_library_scan(
    roots: Vec<PathBuf>,
    generation: u64,
    cache_path: Option<PathBuf>,
    tx: Sender<LibraryEvent>,
    cancel: Arc<AtomicBool>,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("library-scanner".into())
        .spawn(move || {
            run_scan(
                roots,
                cache_path.as_deref(),
                |update| {
                    !cancel.load(Ordering::Relaxed)
                        && tx.send(LibraryEvent { generation, update }).is_ok()
                },
                || cancel.load(Ordering::Relaxed),
            );
        })
        .map(|_| ())
}

fn run_scan(
    roots: Vec<PathBuf>,
    cache_path: Option<&Path>,
    mut emit: impl FnMut(ScanUpdate) -> bool,
    cancelled: impl Fn() -> bool,
) {
    let cache = cache_path.map(load_cache).unwrap_or_default();
    let cached: Vec<_> = cache
        .tracks
        .values()
        .filter(|track| {
            let TrackSource::Local(path) = &track.source else {
                return false;
            };
            roots
                .iter()
                .any(|root| path.starts_with(root) && (root == path || real_directory(root)))
                && regular_file(path)
        })
        .cloned()
        .collect();
    if !cached.is_empty() && !emit(ScanUpdate::CacheLoaded(cached)) {
        return;
    }

    let mut batch = ScanBatch::default();
    let mut errors = 0;
    let mut cacheable = true;
    let mut stack = Vec::new();
    for root in roots {
        if regular_file(&root) {
            cacheable = false;
            if is_supported_audio(&root) {
                match inspect_cached(&root, &cache.tracks, cache.current) {
                    Some(track) => batch.tracks.push(track),
                    None => errors += 1,
                }
            }
        } else if real_directory(&root) {
            stack.push(root);
        } else {
            errors += 1;
        }
    }
    while let Some(dir) = stack.pop() {
        if cancelled() {
            return;
        }
        if !real_directory(&dir) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            errors += 1;
            continue;
        };
        batch.directories.push(dir);
        for entry in entries {
            if cancelled() {
                return;
            }
            match entry.and_then(classify_entry) {
                Ok(LibraryEntry::Directory(path)) => stack.push(path),
                Ok(LibraryEntry::Playlist(path)) => batch.playlists.push(path),
                Ok(LibraryEntry::Audio(path)) => {
                    match inspect_cached(&path, &cache.tracks, cache.current) {
                        Some(track) => batch.tracks.push(track),
                        None => errors += 1,
                    }
                }
                Ok(LibraryEntry::Skip) => {}
                Err(_) => errors += 1,
            }
            if batch.len() >= 48 && !emit(ScanUpdate::Batch(std::mem::take(&mut batch))) {
                return;
            }
        }
        if batch.len() >= 48 && !emit(ScanUpdate::Batch(std::mem::take(&mut batch))) {
            return;
        }
    }
    if batch.len() > 0 && !emit(ScanUpdate::Batch(batch)) {
        return;
    }
    emit(ScanUpdate::Finished { errors, cacheable });
}

pub fn inspect_file(path: &Path, cache: &HashMap<PathBuf, TrackMeta>) -> Option<TrackMeta> {
    inspect_cached(path, cache, true)
}

fn inspect_cached(
    path: &Path,
    cache: &HashMap<PathBuf, TrackMeta>,
    current: bool,
) -> Option<TrackMeta> {
    let md = fs::symlink_metadata(path).ok()?;
    if !md.is_file() || is_link(&md) {
        return None;
    }
    let file_size = md.len();
    let mtime_secs = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    if current
        && let Some(existing) = cache.get(path)
        && existing.file_size == file_size
        && existing.mtime_secs == mtime_secs
    {
        return Some(existing.clone());
    }

    let file_name = path
        .file_stem()
        .map_or_else(|| "Unknown".into(), |s| s.to_string_lossy().into_owned());

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut title = String::new();
    let mut artist = String::new();
    let mut album = String::new();
    let mut year = None;
    let mut album_artist = None;
    let mut track_number = None;
    let mut disc_number = None;
    let mut duration_ms = None;
    let mut sample_rate = None;
    let mut channels = None;
    let mut bit_depth = None;
    let mut bitrate_kbps = None;

    if let Ok(tagged) = Probe::open(path).and_then(|p| p.read()) {
        let props = tagged.properties();
        let dur = props.duration();
        if !dur.is_zero() {
            duration_ms = Some(dur.as_millis() as u64);
        }
        sample_rate = props.sample_rate();
        channels = props.channels().map(|c| c as u16);
        bit_depth = props.bit_depth();
        bitrate_kbps = props.audio_bitrate().or_else(|| props.overall_bitrate());

        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            if let Some(t) = tag.title() {
                title = sanitize_text(&t);
            }
            if let Some(a) = tag.artist() {
                artist = sanitize_text(&a);
            }
            if let Some(al) = tag.album() {
                album = sanitize_text(&al);
            }
            year = tag.date().map(|date| date.year);
            album_artist = tag
                .get_string(ItemKey::AlbumArtist)
                .map(sanitize_text)
                .filter(|s| !s.is_empty());
            track_number = tag.track();
            disc_number = tag.disk();
        }
    }

    // Fallback: parse "Artist - Title" from filename if tags are missing
    if title.is_empty() {
        if let Some((a, t)) = file_name.split_once(" - ") {
            if artist.is_empty() {
                artist = sanitize_text(a);
            }
            title = sanitize_text(t);
        } else {
            title = sanitize_text(&file_name);
        }
    }
    if artist.is_empty() {
        artist = index::UNKNOWN_ARTIST.to_owned();
    }

    let codec = match ext.as_str() {
        "flac" => "FLAC",
        "wav" => "WAV",
        "mp3" => "MP3",
        "ogg" | "oga" => "OGG",
        "opus" => "OPUS",
        "m4a" | "aac" => "AAC",
        "alac" => "ALAC",
        "webm" | "mka" => "WEBM",
        _ => "AUDIO",
    }
    .to_string();

    let search_haystack = search_fold(
        &[
            &artist,
            album_artist.as_deref().unwrap_or(""),
            &title,
            &album,
            &file_name,
        ]
        .join(" "),
    );

    let first_seen_secs = cache
        .get(path)
        .map(|old| old.first_seen_secs)
        .unwrap_or_else(now_secs);

    Some(TrackMeta {
        id: stable_track_id(path),
        source: TrackSource::Local(path.to_path_buf()),
        file_name,
        title,
        artist,
        album,
        year,
        album_artist,
        track_number,
        disc_number,
        duration_ms,
        container: ext,
        codec,
        sample_rate,
        channels,
        bit_depth,
        bitrate_kbps,
        file_size,
        mtime_secs,
        first_seen_secs,
        search_haystack,
    })
}

pub fn search_fold(text: &str) -> String {
    let lowercase = text.to_lowercase();
    let mut chars = lowercase.chars().peekable();
    let mut folded = String::with_capacity(lowercase.len());
    let mut previous_alphanumeric = false;
    let mut separator = false;
    while let Some(c) = chars.next() {
        if matches!(c, '\'' | '’')
            && previous_alphanumeric
            && chars.peek().is_some_and(|c| c.is_alphanumeric())
        {
            continue;
        }
        previous_alphanumeric = c.is_alphanumeric();
        if c.is_whitespace()
            || c.is_ascii_punctuation()
            || matches!(c, '’' | '–' | '—' | '‘' | '“' | '”' | '«' | '»' | '·')
        {
            separator = !folded.is_empty();
        } else {
            if separator {
                folded.push(' ');
            }
            folded.push(if c == 'ё' { 'е' } else { c });
            separator = false;
        }
    }
    folded
}

pub fn sanitize_text(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn sort_tracks(tracks: &mut [TrackMeta], field: SortField, dir: SortDir) {
    tracks.sort_by(|a, b| {
        let ord = match field {
            SortField::Title => a
                .title
                .to_lowercase()
                .cmp(&b.title.to_lowercase())
                .then_with(|| a.artist.to_lowercase().cmp(&b.artist.to_lowercase())),
            SortField::Artist => a
                .artist
                .to_lowercase()
                .cmp(&b.artist.to_lowercase())
                .then_with(|| a.album.to_lowercase().cmp(&b.album.to_lowercase()))
                .then_with(|| {
                    a.disc_number
                        .unwrap_or(u32::MAX)
                        .cmp(&b.disc_number.unwrap_or(u32::MAX))
                })
                .then_with(|| {
                    a.track_number
                        .unwrap_or(u32::MAX)
                        .cmp(&b.track_number.unwrap_or(u32::MAX))
                })
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
            SortField::Album => a
                .album
                .to_lowercase()
                .cmp(&b.album.to_lowercase())
                .then_with(|| {
                    a.disc_number
                        .unwrap_or(u32::MAX)
                        .cmp(&b.disc_number.unwrap_or(u32::MAX))
                })
                .then_with(|| {
                    a.track_number
                        .unwrap_or(u32::MAX)
                        .cmp(&b.track_number.unwrap_or(u32::MAX))
                })
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
            SortField::DateAdded => a
                .mtime_secs
                .cmp(&b.mtime_secs)
                .then_with(|| a.first_seen_secs.cmp(&b.first_seen_secs)),
            SortField::Duration => a
                .duration_ms
                .unwrap_or(u64::MAX)
                .cmp(&b.duration_ms.unwrap_or(u64::MAX)),
            SortField::Quality => a.quality_score().cmp(&b.quality_score()),
        };

        let directed = match dir {
            SortDir::Asc => ord,
            SortDir::Desc => ord.reverse(),
        };
        directed.then_with(|| a.id.cmp(&b.id))
    });
}
