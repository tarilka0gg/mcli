use crate::config::atomic_write;
use crate::core::types::{TrackId, TrackSource};
use crossbeam_channel::{Receiver, Sender, bounded};
use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use lofty::tag::ItemKey;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricLine {
    pub time_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub enum LyricsState {
    #[default]
    Idle,
    Loading,
    Synced {
        lines: Vec<LyricLine>,
        source: String,
    },
    Plain {
        lines: Vec<String>,
        source: String,
    },
    Instrumental,
    Unavailable,
}

impl LyricsState {
    /// Binary search for the active synced line at `pos_ms`.
    pub fn active_synced_index(&self, pos_ms: u64) -> Option<usize> {
        let Self::Synced { lines, .. } = self else {
            return None;
        };
        if lines.is_empty() {
            return None;
        }
        let idx = lines.partition_point(|l| l.time_ms <= pos_ms);
        if idx == 0 { None } else { Some(idx - 1) }
    }
}

#[derive(Debug, Clone)]
pub struct LyricsRequest {
    pub revision: u64,
    pub track_id: TrackId,
    pub source: TrackSource,
    pub artist: String,
    pub title: String,
    pub album: String,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct LyricsLoaded {
    pub revision: u64,
    pub track_id: TrackId,
    pub state: LyricsState,
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedLyrics {
    kind: String, // "synced" | "plain" | "instrumental" | "miss"
    source: String,
    synced: Vec<LyricLine>,
    plain: Vec<String>,
    /// Unix seconds of the lookup; misses are looked up again after a week.
    #[serde(default)]
    checked_at: u64,
}

const MISS_RECHECK_SECS: u64 = 7 * 24 * 3600;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibResponse {
    track_name: Option<String>,
    artist_name: Option<String>,
    instrumental: Option<bool>,
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
    duration: Option<f64>,
}

pub fn spawn_lyrics_worker() -> (Sender<LyricsRequest>, Receiver<LyricsLoaded>) {
    let (req_tx, req_rx) = bounded::<LyricsRequest>(16);
    let (res_tx, res_rx) = bounded::<LyricsLoaded>(16);

    std::thread::Builder::new()
        .name("lyrics-worker".into())
        .spawn(move || {
            let agent = ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(7)))
                .user_agent("term-player/0.1 (https://github.com/local/term-player)")
                .build()
                .new_agent();

            while let Ok(mut req) = req_rx.recv() {
                // Always prioritize the most recent track if user skipped rapidly
                while let Ok(newer) = req_rx.try_recv() {
                    req = newer;
                }
                let state = resolve_lyrics(&agent, &req);
                let _ = res_tx.send(LyricsLoaded {
                    revision: req.revision,
                    track_id: req.track_id,
                    state,
                });
            }
        })
        .ok();

    (req_tx, res_rx)
}

fn resolve_lyrics(agent: &ureq::Agent, req: &LyricsRequest) -> LyricsState {
    if let TrackSource::Local(ref path) = req.source {
        if let Some(state) =
            load_local_lyrics(path, req.track_id, &crate::config::lyrics_cache_dir())
        {
            return state;
        }
        // 2. Embedded lyrics tags (USLT / LYRICS / Vorbis / MP4)
        if let Some(state) = load_embedded_lyrics(path) {
            return state;
        }
    }

    // 3. Local LRCLIB disk cache
    if let Some(state) = load_cached_lyrics(req.track_id) {
        return state;
    }

    // 4. Online: LRCLIB, then cleaned-up titles on LRCLIB and Kugou
    if let Some(state) = fetch_online(agent, req) {
        save_cached_lyrics(req.track_id, &state);
        return state;
    }

    LyricsState::Unavailable
}

const MAX_ATTACHMENT_BYTES: u64 = 512 * 1024;
const SIDECAR_EXTENSIONS: [&str; 2] = ["lrc", "txt"];

pub enum AttachmentInput {
    File(PathBuf),
    Text(String),
}

pub struct SavedAttachment {
    pub path: PathBuf,
    pub state: LyricsState,
}

pub fn attach_lyrics(
    audio_path: &Path,
    track_id: TrackId,
    input: AttachmentInput,
) -> io::Result<SavedAttachment> {
    attach_lyrics_at(
        audio_path,
        track_id,
        input,
        &crate::config::lyrics_cache_dir(),
        write_new_file,
    )
}

fn attach_lyrics_at(
    audio_path: &Path,
    track_id: TrackId,
    input: AttachmentInput,
    cache: &Path,
    write: impl Fn(&Path, &[u8]) -> io::Result<()>,
) -> io::Result<SavedAttachment> {
    let (raw, extension) = match input {
        AttachmentInput::File(path) => {
            let extension = SIDECAR_EXTENSIONS
                .into_iter()
                .find(|extension| {
                    path.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
                })
                .ok_or_else(|| io::Error::other("Choose an .lrc or .txt file"))?;
            (read_lyrics_file(&path)?, extension)
        }
        AttachmentInput::Text(raw) => {
            let extension = if parse_lrc(&raw).is_empty() {
                "txt"
            } else {
                "lrc"
            };
            (raw, extension)
        }
    };
    let normalized = raw
        .trim_start_matches('\u{FEFF}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let clean: String = normalized
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect();
    let clean = clean.trim_end();
    if clean.len() as u64 >= MAX_ATTACHMENT_BYTES || clean.trim().is_empty() {
        return Err(io::Error::other("Lyrics must be non-empty and up to 512 KB"));
    }

    let sidecar = audio_path.with_extension(extension);
    let attached = attached_cache_path(cache, track_id, extension);
    for extension in SIDECAR_EXTENSIONS {
        for path in [
            audio_path.with_extension(extension),
            attached_cache_path(cache, track_id, extension),
        ] {
            match fs::symlink_metadata(&path) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("Lyrics already exist · {}", path.display()),
                    ));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                    ) => {}
                Err(error) => return Err(error),
            }
        }
    }

    let contents = format!("{clean}\n");
    let (path, in_cache) = match write(&sidecar, contents.as_bytes()) {
        Ok(()) => (sidecar, false),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            if let Some(parent) = attached.parent() {
                fs::create_dir_all(parent)?;
            }
            write(&attached, contents.as_bytes())?;
            (attached, true)
        }
        Err(error) => return Err(error),
    };
    let state = parse_attachment(&contents, extension, in_cache)
        .ok_or_else(|| io::Error::other("The lyrics contain no lines"))?;
    Ok(SavedAttachment { path, state })
}

fn attached_cache_path(cache: &Path, track_id: TrackId, extension: &str) -> PathBuf {
    cache
        .join("attached")
        .join(format!("{track_id:016x}.{extension}"))
}

fn read_lyrics_file(path: &Path) -> io::Result<String> {
    let mut raw = Vec::new();
    File::open(path)?
        .take(MAX_ATTACHMENT_BYTES + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_ATTACHMENT_BYTES {
        return Err(io::Error::other("The lyrics file is larger than 512 KB"));
    }
    String::from_utf8(raw).map_err(|_| io::Error::other("The lyrics file must be UTF-8"))
}

fn write_new_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    if let Err(error) = file.write_all(bytes) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

fn load_local_lyrics(audio_path: &Path, track_id: TrackId, cache: &Path) -> Option<LyricsState> {
    for in_cache in [false, true] {
        for extension in SIDECAR_EXTENSIONS {
            let path = if in_cache {
                attached_cache_path(cache, track_id, extension)
            } else {
                audio_path.with_extension(extension)
            };
            if let Ok(raw) = fs::read_to_string(&path)
                && let Some(state) = parse_attachment(&raw, extension, in_cache)
            {
                return Some(state);
            }
        }
    }
    None
}

fn parse_attachment(raw: &str, extension: &str, in_cache: bool) -> Option<LyricsState> {
    let source = if in_cache {
        format!("cache · .{extension}")
    } else {
        format!(".{extension}")
    };
    if extension == "lrc" {
        let lines = parse_lrc(raw);
        if !lines.is_empty() {
            return Some(LyricsState::Synced { lines, source });
        }
    }
    let lines = split_plain_lines(raw);
    lines
        .iter()
        .any(|line| !line.is_empty())
        .then_some(LyricsState::Plain { lines, source })
}

fn load_embedded_lyrics(audio_path: &Path) -> Option<LyricsState> {
    let tagged = Probe::open(audio_path).ok()?.read().ok()?;
    for tag in tagged.tags() {
        if let Some(text) = tag.get_string(ItemKey::Lyrics) {
            let parsed = parse_lrc(text);
            if !parsed.is_empty() {
                return Some(LyricsState::Synced {
                    lines: parsed,
                    source: "tags".to_string(),
                });
            }
            let plain = split_plain_lines(text);
            if !plain.is_empty() {
                return Some(LyricsState::Plain {
                    lines: plain,
                    source: "tags".to_string(),
                });
            }
        }
    }
    None
}

fn cache_file_for(track_id: TrackId) -> PathBuf {
    crate::config::lyrics_cache_dir().join(format!("{track_id:016x}.json"))
}

fn load_cached_lyrics(track_id: TrackId) -> Option<LyricsState> {
    let raw = fs::read_to_string(cache_file_for(track_id)).ok()?;
    let cached: CachedLyrics = serde_json::from_str(&raw).ok()?;
    match cached.kind.as_str() {
        "synced" if !cached.synced.is_empty() => Some(LyricsState::Synced {
            lines: cached.synced,
            source: cached.source,
        }),
        "plain" if !cached.plain.is_empty() => Some(LyricsState::Plain {
            lines: cached.plain,
            source: cached.source,
        }),
        "instrumental" => Some(LyricsState::Instrumental),
        // Misses from before the extra sources, or older than a week, get another look.
        "miss"
            if cached.source != MISS_SOURCES
                || unix_now().saturating_sub(cached.checked_at) > MISS_RECHECK_SECS =>
        {
            None
        }
        "miss" => Some(LyricsState::Unavailable),
        _ => None,
    }
}

fn save_cached_lyrics(track_id: TrackId, state: &LyricsState) {
    let cached = match state {
        LyricsState::Synced { lines, source } => CachedLyrics {
            kind: "synced".to_string(),
            source: source.clone(),
            synced: lines.clone(),
            plain: Vec::new(),
            checked_at: unix_now(),
        },
        LyricsState::Plain { lines, source } => CachedLyrics {
            kind: "plain".to_string(),
            source: source.clone(),
            synced: Vec::new(),
            plain: lines.clone(),
            checked_at: unix_now(),
        },
        LyricsState::Instrumental => CachedLyrics {
            kind: "instrumental".to_string(),
            source: "lrclib".to_string(),
            synced: Vec::new(),
            plain: Vec::new(),
            checked_at: unix_now(),
        },
        LyricsState::Unavailable => CachedLyrics {
            kind: "miss".to_string(),
            source: MISS_SOURCES.to_string(),
            synced: Vec::new(),
            plain: Vec::new(),
            checked_at: unix_now(),
        },
        _ => return,
    };
    if let Ok(bytes) = serde_json::to_vec(&cached) {
        let _ = atomic_write(&cache_file_for(track_id), &bytes);
    }
}

/// Which sources a cached miss was checked against.
const MISS_SOURCES: &str = "lrclib+kugou+length";

/// Online lookup across sources. `None` when no source could be reached,
/// so a network hiccup is retried later instead of cached as "no lyrics".
fn fetch_online(agent: &ureq::Agent, req: &LyricsRequest) -> Option<LyricsState> {
    use crate::core::lyrics_online::{kugou, queries};
    // Only LRCLIB answering counts: if it was unreachable, a Kugou miss alone
    // must not be cached as "no lyrics".
    let mut reached = false;
    match fetch_lrclib(agent, req) {
        Some(LyricsState::Unavailable) => reached = true,
        Some(state) => return Some(state),
        None => {}
    }
    let duration_s = req.duration_ms.map(|ms| ms as f64 / 1000.0);
    for query in queries(&req.artist, &req.title) {
        let same_as_raw = query.artist == req.artist.trim() && query.title == req.title.trim();
        if !same_as_raw {
            match lrclib_matched(agent, &query) {
                Ok(Some(found)) => return Some(found_to_state(found, duration_s, "lrclib")),
                Ok(None) => reached = true,
                Err(()) => {}
            }
        }
        if let Ok(Some(found)) = kugou(agent, &query) {
            return Some(found_to_state(found, duration_s, "kugou"));
        }
    }
    // Re-uploads: the tag artist is the uploader, not the singer. Accept an
    // exact title whose recording has the same length (within 2 s).
    if let Some(track_s) = duration_s {
        let mut tried = Vec::new();
        for query in queries(&req.artist, &req.title) {
            if tried.contains(&query.title) {
                continue;
            }
            match lrclib_same_recording(agent, &query.title, track_s) {
                Ok(Some(found)) => return Some(found_to_state(found, duration_s, "lrclib")),
                Ok(None) => reached = true,
                Err(()) => {}
            }
            tried.push(query.title);
        }
    }
    reached.then_some(LyricsState::Unavailable)
}

/// LRCLIB search by title alone; only an exact title with the same length counts.
fn lrclib_same_recording(
    agent: &ureq::Agent,
    title: &str,
    track_s: f64,
) -> Result<Option<crate::core::lyrics_online::Found>, ()> {
    use crate::core::lyrics_online::{Found, same_title};
    let mut url = Url::parse("https://lrclib.net/api/search").map_err(drop)?;
    url.query_pairs_mut().append_pair("track_name", title.trim());
    let items: Vec<LrclibResponse> = agent
        .get(url.as_str())
        .call()
        .map_err(drop)?
        .body_mut()
        .read_json()
        .map_err(drop)?;
    let best = items
        .into_iter()
        .filter(|it| {
            same_title(title, it.track_name.as_deref().unwrap_or_default())
                && it.duration.is_some_and(|d| (d - track_s).abs() <= 2.0)
        })
        .filter_map(|it| {
            let synced = it.synced_lyrics.filter(|s| !s.trim().is_empty());
            let plain = it.plain_lyrics.filter(|s| !s.trim().is_empty());
            let has_synced = synced.is_some();
            synced.or(plain).map(|lrc| (has_synced, lrc, it.duration))
        })
        .max_by_key(|(has_synced, ..)| *has_synced);
    Ok(best.map(|(_, lrc, duration_s)| Found { lrc, duration_s }))
}

/// LRCLIB search for a cleaned-up name; results must match artist and title.
fn lrclib_matched(
    agent: &ureq::Agent,
    query: &crate::core::lyrics_online::Query,
) -> Result<Option<crate::core::lyrics_online::Found>, ()> {
    use crate::core::lyrics_online::{Found, matches};
    let mut url = Url::parse("https://lrclib.net/api/search").map_err(drop)?;
    url.query_pairs_mut()
        .append_pair("q", format!("{} {}", query.artist, query.title).trim());
    let items: Vec<LrclibResponse> = agent
        .get(url.as_str())
        .call()
        .map_err(drop)?
        .body_mut()
        .read_json()
        .map_err(drop)?;
    let best = items
        .into_iter()
        .filter(|it| {
            matches(
                query,
                it.artist_name.as_deref().unwrap_or_default(),
                it.track_name.as_deref().unwrap_or_default(),
            )
        })
        .filter_map(|it| {
            let synced = it.synced_lyrics.filter(|s| !s.trim().is_empty());
            let plain = it.plain_lyrics.filter(|s| !s.trim().is_empty());
            let has_synced = synced.is_some();
            synced.or(plain).map(|lrc| (has_synced, lrc, it.duration))
        })
        .max_by_key(|(has_synced, ..)| *has_synced);
    Ok(best.map(|(_, lrc, duration_s)| Found { lrc, duration_s }))
}

/// Synced lyrics only line up with the same recording; for a sped-up,
/// slowed or remixed upload (length off by more than 5 s) show them as text.
fn found_to_state(
    found: crate::core::lyrics_online::Found,
    track_s: Option<f64>,
    source: &str,
) -> LyricsState {
    let synced = parse_lrc(&found.lrc);
    let same_length = match (track_s, found.duration_s) {
        (Some(track), Some(lyrics)) => (track - lyrics).abs() <= 5.0,
        _ => true,
    };
    if !synced.is_empty() && same_length {
        return LyricsState::Synced {
            lines: synced,
            source: source.to_string(),
        };
    }
    let lines = if synced.is_empty() {
        split_plain_lines(&found.lrc)
    } else {
        synced.into_iter().map(|line| line.text).collect()
    };
    LyricsState::Plain {
        lines,
        source: source.to_string(),
    }
}

fn fetch_lrclib(agent: &ureq::Agent, req: &LyricsRequest) -> Option<LyricsState> {
    if req.title.trim().is_empty() {
        return None;
    }

    // 1. Exact /api/get lookup
    let mut url = Url::parse("https://lrclib.net/api/get").ok()?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("track_name", req.title.trim());
        if !req.artist.trim().is_empty() && req.artist != crate::core::library::index::UNKNOWN_ARTIST {
            q.append_pair("artist_name", req.artist.trim());
        }
        if !req.album.trim().is_empty() {
            q.append_pair("album_name", req.album.trim());
        }
        if let Some(dur_ms) = req.duration_ms {
            q.append_pair("duration", &(dur_ms / 1000).to_string());
        }
    }

    if let Ok(mut resp) = agent.get(url.as_str()).call()
        && let Ok(item) = resp.body_mut().read_json::<LrclibResponse>()
        && let Some(state) = convert_lrclib_item(item)
    {
        return Some(state);
    }

    // 2. Fallback /api/search if exact match missed (e.g. album tag differed)
    let mut search_url = Url::parse("https://lrclib.net/api/search").ok()?;
    {
        let mut q = search_url.query_pairs_mut();
        let query = if req.artist == crate::core::library::index::UNKNOWN_ARTIST || req.artist.trim().is_empty()
        {
            req.title.trim().to_string()
        } else {
            format!("{} {}", req.artist.trim(), req.title.trim())
        };
        q.append_pair("q", &query);
    }

    let mut resp = agent.get(search_url.as_str()).call().ok()?;
    let items: Vec<LrclibResponse> = resp.body_mut().read_json().ok()?;
    let target_secs = req.duration_ms.map(|ms| ms as f64 / 1000.0);

    // Prefer synced result matching duration within +-5 seconds
    let best = items
        .into_iter()
        .filter(|it| match (target_secs, it.duration) {
            (Some(t), Some(d)) => (t - d).abs() <= 5.0,
            _ => true,
        })
        .max_by_key(|it| {
            let has_synced = it
                .synced_lyrics
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty()) as u8;
            let has_plain = it
                .plain_lyrics
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty()) as u8;
            has_synced * 2 + has_plain
        });

    match best {
        Some(item) => convert_lrclib_item(item),
        None => Some(LyricsState::Unavailable),
    }
}

fn convert_lrclib_item(item: LrclibResponse) -> Option<LyricsState> {
    if item.instrumental == Some(true) {
        return Some(LyricsState::Instrumental);
    }
    if let Some(ref synced) = item.synced_lyrics {
        let lines = parse_lrc(synced);
        if !lines.is_empty() {
            return Some(LyricsState::Synced {
                lines,
                source: "lrclib".to_string(),
            });
        }
    }
    if let Some(ref plain) = item.plain_lyrics {
        let lines = split_plain_lines(plain);
        if !lines.is_empty() {
            return Some(LyricsState::Plain {
                lines,
                source: "lrclib".to_string(),
            });
        }
    }
    None
}

/// Parses standard & extended LRC (supports UTF-8 BOM, [offset:±ms], multi-tag lines, unsorted tags).
pub fn parse_lrc(raw: &str) -> Vec<LyricLine> {
    let content = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let mut offset_ms: i64 = 0;
    let mut out: Vec<LyricLine> = Vec::new();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("[offset:")
            .and_then(|s| s.strip_suffix(']'))
        {
            if let Ok(val) = rest.trim().parse::<i64>() {
                offset_ms = val;
            }
            continue;
        }

        let mut timestamps = Vec::new();
        let mut cursor = trimmed;
        while cursor.starts_with('[') {
            let Some(close) = cursor.find(']') else {
                break;
            };
            let tag = &cursor[1..close];
            if let Some(ms) = parse_timestamp(tag) {
                timestamps.push(ms);
                cursor = &cursor[(close + 1)..];
            } else {
                break;
            }
        }

        if timestamps.is_empty() {
            continue;
        }

        let text = cursor.trim().to_string();
        for ts in timestamps {
            let adjusted = (ts as i64 - offset_ms).max(0) as u64;
            out.push(LyricLine {
                time_ms: adjusted,
                text: text.clone(),
            });
        }
    }

    out.sort_by_key(|l| l.time_ms);
    out
}

fn parse_timestamp(tag: &str) -> Option<u64> {
    let (min_str, sec_part) = tag.split_once(':')?;
    let mins: u64 = min_str.trim().parse().ok()?;
    let (sec_str, frac_str) = match sec_part
        .split_once('.')
        .or_else(|| sec_part.split_once(':'))
    {
        Some((s, f)) => (s, Some(f)),
        None => (sec_part, None),
    };
    let secs: u64 = sec_str.trim().parse().ok()?;
    let millis: u64 = match frac_str {
        Some(f) => {
            let digits: String = f.chars().take(3).collect();
            let v: u64 = digits.parse().ok()?;
            match digits.len() {
                1 => v * 100,
                2 => v * 10,
                3 => v,
                _ => 0,
            }
        }
        None => 0,
    };
    Some(mins * 60_000 + secs * 1000 + millis)
}

fn split_plain_lines(raw: &str) -> Vec<String> {
    raw.strip_prefix('\u{FEFF}')
        .unwrap_or(raw)
        .lines()
        .map(|l| l.trim().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct AttachmentDir(PathBuf);

    impl AttachmentDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "term-player-lyrics-{}-{:x}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for AttachmentDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn copies_and_reloads_synced_lyrics_without_overwriting_either_sidecar() {
        let dir = AttachmentDir::new();
        let audio = dir.0.join("Песня.mp3");
        let input = dir.0.join("source.LRC");
        let cache = dir.0.join("cache");
        let lyrics = "[00:02.30]Первая строка\n[00:04.25]Вторая строка\n";
        fs::write(&input, lyrics).unwrap();
        let saved = attach_lyrics_at(
            &audio,
            7,
            AttachmentInput::File(input),
            &cache,
            write_new_file,
        )
        .unwrap();
        assert_eq!(saved.path, audio.with_extension("lrc"));
        assert_eq!(fs::read_to_string(&saved.path).unwrap(), lyrics);
        assert_eq!(saved.state.active_synced_index(2_500), Some(0));
        assert_eq!(
            load_local_lyrics(&audio, 7, &cache)
                .unwrap()
                .active_synced_index(4_300),
            Some(1)
        );

        assert_eq!(
            attach_lyrics_at(
                &audio,
                7,
                AttachmentInput::Text("Replacement".into()),
                &cache,
                write_new_file
            )
            .err()
            .unwrap()
            .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_to_string(saved.path).unwrap(), lyrics);
        assert!(!audio.with_extension("txt").exists());
    }

    #[test]
    fn saves_pasted_multiline_text_and_keeps_stanzas_on_reload() {
        let dir = AttachmentDir::new();
        let audio = dir.0.join("song.mp3");
        let cache = dir.0.join("cache");
        let input = AttachmentInput::Text("\u{FEFF}Строка один\r\n\r\nСтрока два  ".into());
        let saved = attach_lyrics_at(&audio, 7, input, &cache, write_new_file).unwrap();
        assert_eq!(saved.path, audio.with_extension("txt"));
        assert_eq!(
            fs::read_to_string(saved.path).unwrap(),
            "Строка один\n\nСтрока два\n"
        );
        let Some(LyricsState::Plain { lines, source }) = load_local_lyrics(&audio, 7, &cache)
        else {
            panic!("expected plain lyrics");
        };
        assert_eq!(lines, ["Строка один", "", "Строка два"]);
        assert_eq!(source, ".txt");
    }

    #[test]
    fn read_only_directory_uses_separate_cache_without_overwriting_online_results() {
        let dir = AttachmentDir::new();
        let audio = dir.0.join("song.flac");
        let cache = dir.0.join("cache");
        let existing_cache = cache.join("0000000000000007.json");
        fs::create_dir(&cache).unwrap();
        fs::write(&existing_cache, b"online cache").unwrap();
        let input = AttachmentInput::Text("[00:05]Уже звучит".into());
        let saved = attach_lyrics_at(&audio, 7, input, &cache, |path, bytes| {
            if path.starts_with(&cache) {
                write_new_file(path, bytes)
            } else {
                Err(io::ErrorKind::ReadOnlyFilesystem.into())
            }
        })
        .unwrap();
        assert_eq!(saved.path, attached_cache_path(&cache, 7, "lrc"));
        assert!(
            matches!(load_local_lyrics(&audio, 7, &cache), Some(LyricsState::Synced { source, .. }) if source == "cache · .lrc")
        );
        assert!(!audio.with_extension("lrc").exists());
        assert_eq!(fs::read(existing_cache).unwrap(), b"online cache");
    }

    #[test]
    fn parses_lrc_with_bom_offset_and_multi_timestamps() {
        let lrc = "\u{FEFF}[offset:500]\n[00:10.00][00:25.50]Припев\n[00:05.250]Первая строка\n";
        let lines = parse_lrc(lrc);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].time_ms, 4_750);
        assert_eq!(lines[0].text, "Первая строка");
        assert_eq!(lines[1].time_ms, 9_500);
        assert_eq!(lines[1].text, "Припев");
        assert_eq!(lines[2].time_ms, 25_000);

        let state = LyricsState::Synced {
            lines,
            source: "test".into(),
        };
        assert_eq!(state.active_synced_index(4_000), None);
        assert_eq!(state.active_synced_index(5_000), Some(0));
        assert_eq!(state.active_synced_index(12_000), Some(1));
        assert_eq!(state.active_synced_index(30_000), Some(2));
    }
}

#[cfg(test)]
mod online_check {
    use super::*;
    use lofty::file::AudioFile;
    use lofty::tag::Accessor;

    /// MCLI_LYRICS_DIR=<folder> cargo test --release online_check -- --ignored --nocapture
    #[test]
    #[ignore]
    fn compare_old_and_new_lookup_on_real_files() {
        let Ok(dir) = std::env::var("MCLI_LYRICS_DIR") else { return };
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(7)))
            .build()
            .new_agent();
        let mut files: Vec<_> = fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
        files.sort();
        let step = (files.len() / 60).max(1);
        let (mut old, mut new, mut total) = (0, 0, 0);
        for path in files.iter().step_by(step).take(60) {
            let Ok(tagged) = Probe::open(path).and_then(|p| p.read()) else { continue };
            let Some(tag) = tagged.primary_tag() else { continue };
            let req = LyricsRequest {
                revision: 0,
                track_id: 0,
                source: TrackSource::Local(path.clone()),
                artist: tag.artist().unwrap_or_default().to_string(),
                title: tag.title().unwrap_or_default().to_string(),
                album: String::new(),
                duration_ms: Some(tagged.properties().duration().as_millis() as u64).filter(|&ms| ms > 0),
            };
            total += 1;
            let was = matches!(fetch_lrclib(&agent, &req), Some(LyricsState::Synced { .. } | LyricsState::Plain { .. }));
            let now = fetch_online(&agent, &req);
            let label = match &now {
                Some(LyricsState::Synced { source, lines }) => format!("synced/{source} {}", lines.get(lines.len() / 2).map(|l| l.text.as_str()).unwrap_or("")),
                Some(LyricsState::Plain { source, lines }) => format!("plain/{source} {}", lines.get(lines.len() / 2).map(String::as_str).unwrap_or("")),
                Some(LyricsState::Instrumental) => "instrumental".into(),
                Some(_) => "miss".into(),
                None => "UNREACHABLE".into(),
            };
            let is = matches!(now, Some(LyricsState::Synced { .. } | LyricsState::Plain { .. }));
            old += was as usize;
            new += is as usize;
            eprintln!("{}{} | {} - {} => {}", if was { "O" } else { "." }, if is { "N" } else { "." }, req.artist, req.title, label);
        }
        eprintln!("old {old}/{total}, new {new}/{total}");
    }
}
