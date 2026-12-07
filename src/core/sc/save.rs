//! Saving SoundCloud tracks into the music folder with tags and covers.

use super::api::{ResolvedScAudio, ScApi};
use super::model::{ScPlaylist, ScTrackItem};
use crate::core::stream::download_tags::{Tags, front_cover, write_tags};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Hidden folder for half-written files; the library scanner skips it.
pub const STAGING: &str = ".music-cli-partial";
const MAX_COVER: u64 = 8 * 1024 * 1024;

pub enum SaveOutcome {
    Saved(PathBuf),
    AlreadyPresent(PathBuf),
}

impl SaveOutcome {
    pub fn path(&self) -> &Path {
        match self {
            Self::Saved(path) | Self::AlreadyPresent(path) => path,
        }
    }
}

/// `[sc-123]`: the marker that makes a saved file recognisable on the next run.
pub fn marker(item: &ScTrackItem) -> String {
    let digits: String = item.id.chars().filter(char::is_ascii_digit).collect();
    format!("[sc-{}]", if digits.is_empty() { &item.id } else { &digits })
}

pub fn file_stem(item: &ScTrackItem) -> String {
    let base = if item.artist.trim().is_empty() || item.title.contains(" - ") {
        item.title.clone()
    } else {
        format!("{} - {}", item.artist, item.title)
    };
    format!("{} {}", truncate(&sanitize_file_name(&base), 150), marker(item))
}

pub fn sanitize_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').trim();
    if cleaned.is_empty() {
        "untitled".into()
    } else {
        cleaned.to_string()
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect::<String>().trim().to_string()
}

/// Looks for a file carrying `marker` in `dirs`, descending `depth` levels.
pub fn find_existing(dirs: &[PathBuf], marker: &str, depth: usize) -> Option<PathBuf> {
    dirs.iter().find_map(|dir| find_in(dir, marker, depth))
}

fn find_in(dir: &Path, marker: &str, depth: usize) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if entry.file_name() != STAGING {
                subdirs.push(path);
            }
        } else if kind.is_file()
            && entry.file_name().to_string_lossy().contains(marker)
            && crate::core::library::is_supported_audio(&path)
        {
            return Some(path);
        }
    }
    if depth == 0 {
        return None;
    }
    subdirs
        .iter()
        .find_map(|sub| find_in(sub, marker, depth - 1))
}

/// Downloads `item` into `dir` unless a file with its marker already exists in
/// one of `known_dirs` (or `dir`). Tags title/artist/album/track number and
/// embeds the cover. `track` keeps SoundCloud's order (1 = first in the list);
/// an existing file in `dir` gets its track number refreshed.
pub fn save_track(
    api: &mut ScApi,
    item: &ScTrackItem,
    dir: &Path,
    album: &str,
    track: Option<u32>,
    known_dirs: &[PathBuf],
) -> Result<SaveOutcome, String> {
    let marker = marker(item);
    let tags = Tags {
        title: item.title.clone(),
        artist: item.artist.clone(),
        album: album.to_string(),
        year: None,
        track,
        // One album per list in the library, not one per uploader.
        album_artist: Some("SoundCloud".into()),
    };
    if let Some(existing) = find_existing(&[dir.to_path_buf()], &marker, 0) {
        if track.is_some() {
            let _ = write_tags(&existing, &tags, None);
        }
        return Ok(SaveOutcome::AlreadyPresent(existing));
    }
    if let Some(existing) = find_existing(known_dirs, &marker, 4) {
        return Ok(SaveOutcome::AlreadyPresent(existing));
    }
    let resolved = api.resolve_audio(item)?;
    let ext = match &resolved {
        ResolvedScAudio::Stream { ext, .. } | ResolvedScAudio::CachedFile { ext, .. } => {
            ext.clone()
        }
    };
    let name = format!("{}.{ext}", file_stem(item));
    let staging = dir.join(STAGING);
    fs::create_dir_all(&staging).map_err(|_| "Не удалось создать папку для сохранения")?;
    let tmp = staging.join(&name);
    let fetched = match &resolved {
        ResolvedScAudio::Stream { url, .. } => api.download_to_file(url, &tmp),
        ResolvedScAudio::CachedFile { path, .. } => fs::copy(path, &tmp)
            .map(drop)
            .map_err(|_| "Не удалось скопировать трек из кэша".to_string()),
    };
    if let Err(err) = fetched {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    let cover = cover_bytes(api, item.artwork_url.as_deref()).and_then(front_cover);
    if write_tags(&tmp, &tags, cover.clone()).is_err() && ext == "m4a" && remux_m4a(&tmp) {
        // HLS AAC arrives as fragmented MP4; a plain remux makes it taggable.
        let _ = write_tags(&tmp, &tags, cover);
    }

    let final_path = dir.join(&name);
    fs::rename(&tmp, &final_path).map_err(|_| {
        let _ = fs::remove_file(&tmp);
        "Не удалось сохранить трек".to_string()
    })?;
    Ok(SaveOutcome::Saved(final_path))
}

fn cover_bytes(api: &ScApi, url: Option<&str>) -> Option<Vec<u8>> {
    let url = url?;
    api.fetch_bytes(url, MAX_COVER).or_else(|| {
        let large = url.replace("-t500x500.", "-large.");
        (large != url)
            .then(|| api.fetch_bytes(&large, MAX_COVER))
            .flatten()
    })
}

/// Rewrites a fragmented MP4 as a regular one with ffmpeg, if it is installed.
fn remux_m4a(path: &Path) -> bool {
    let out = path.with_extension("remux.m4a");
    let ok = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(path)
        .args(["-map", "0:a", "-c", "copy"])
        .arg(&out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if ok && fs::rename(&out, path).is_ok() {
        return true;
    }
    let _ = fs::remove_file(&out);
    false
}

/// Writes `cover.jpg` (or the image's own format) into a playlist folder once.
pub fn save_folder_cover(api: &ScApi, playlist: &ScPlaylist, first: Option<&ScTrackItem>, dir: &Path) {
    if ["cover.jpg", "cover.png"]
        .iter()
        .any(|name| dir.join(name).is_file())
    {
        return;
    }
    let url = playlist
        .artwork_url
        .as_deref()
        .or_else(|| first.and_then(|item| item.artwork_url.as_deref()));
    let Some(bytes) = cover_bytes(api, url) else {
        return;
    };
    let name = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Png) => "cover.png",
        _ => "cover.jpg",
    };
    let _ = fs::write(dir.join(name), bytes);
}

/// Writes `<name>.m3u8` listing `files` in SoundCloud order (paths relative to `dir`).
pub fn write_ordered_playlist(dir: &Path, name: &str, files: &[(PathBuf, &ScTrackItem)]) {
    let mut text = String::from("#EXTM3U\n");
    for (path, item) in files {
        let Ok(relative) = path.strip_prefix(dir) else {
            continue;
        };
        let seconds = item.duration_ms.map_or(-1, |ms| (ms / 1000) as i64);
        text.push_str(&format!(
            "#EXTINF:{seconds},{} - {}\n{}\n",
            item.artist,
            item.title,
            relative.display()
        ));
    }
    let _ = fs::write(dir.join(format!("{}.m3u8", sanitize_file_name(name))), text);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, artist: &str, title: &str) -> ScTrackItem {
        ScTrackItem {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            duration_ms: None,
            artwork_url: None,
            permalink_url: None,
        }
    }

    #[test]
    fn file_names_are_safe_and_carry_the_track_marker() {
        let track = item("soundcloud:tracks:123", "A/B", "Song: \"live\"?");
        assert_eq!(file_stem(&track), "A_B - Song_ _live__ [sc-123]");
        let titled = item("7", "Uploader", "Artist - Song");
        assert_eq!(file_stem(&titled), "Artist - Song [sc-7]");
        assert_eq!(sanitize_file_name(" .. "), "untitled");
    }

    #[test]
    fn fragmented_m4a_from_hls_gets_tags() {
        let dir = std::env::temp_dir().join(format!("mc-frag-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("frag.m4a");
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=duration=1", "-c:a", "aac"])
            .args(["-movflags", "frag_keyframe+empty_moov+default_base_moof", "-f", "mp4"])
            .arg(&path)
            .status()
            .is_ok_and(|status| status.success());
        if !made {
            eprintln!("ffmpeg missing, skipping");
            return;
        }
        let tags = Tags {
            title: "T".into(),
            artist: "A".into(),
            album: "Likes".into(),
            year: None,
            track: Some(3),
            album_artist: Some("SoundCloud".into()),
        };
        if write_tags(&path, &tags, None).is_err() {
            assert!(remux_m4a(&path));
            write_tags(&path, &tags, None).unwrap();
        }
        let meta = crate::core::library::inspect_file(&path, &Default::default()).unwrap();
        assert_eq!((meta.title.as_str(), meta.album.as_str()), ("T", "Likes"));
        assert_eq!(meta.track_number, Some(3));
        assert_eq!(meta.album_artist.as_deref(), Some("SoundCloud"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ordered_playlist_keeps_soundcloud_order() {
        let dir = std::env::temp_dir().join(format!("mc-m3u-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (newest, older) = (item("2", "B", "Newest"), item("1", "A", "Older"));
        let files: Vec<_> = [&newest, &older]
            .iter()
            .map(|track| {
                let path = dir.join(format!("{}.mp3", file_stem(track)));
                fs::write(&path, crate::core::stream::download_tags::tests::MP3).unwrap();
                (path, *track)
            })
            .collect();
        write_ordered_playlist(&dir, "Likes", &files);
        let entries = crate::core::library::playlists::import(&dir.join("Likes.m3u8")).unwrap();
        let names: Vec<_> = entries
            .iter()
            .map(|entry| entry.playable_path().unwrap().to_path_buf())
            .collect();
        assert_eq!(names, [files[0].0.clone(), files[1].0.clone()]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn existing_saves_are_found_in_nested_folders() {
        let root = std::env::temp_dir().join(format!("mc-save-{}", std::process::id()));
        let nested = root.join("SoundCloud").join("Likes");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("X - Y [sc-42].mp3"), b"x").unwrap();
        let found = find_existing(&[root.clone()], "[sc-42]", 4);
        assert_eq!(found, Some(nested.join("X - Y [sc-42].mp3")));
        assert!(find_existing(&[root.clone()], "[sc-43]", 4).is_none());
        fs::remove_dir_all(&root).unwrap();
    }
}
