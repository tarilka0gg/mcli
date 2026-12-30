use super::{is_supported_audio, regular_file, sanitize_text};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

pub type EntryId = u64;

#[derive(Debug, PartialEq, Eq)]
pub enum EntrySource {
    Local(PathBuf),
    Unsupported(String),
}

#[derive(Debug)]
pub struct PlaylistEntry {
    pub id: EntryId,
    pub source: EntrySource,
    pub title: Option<String>,
    pub duration_ms: Option<u64>,
}

impl PlaylistEntry {
    pub fn playable_path(&self) -> Option<&Path> {
        match &self.source {
            EntrySource::Local(path)
                if path.is_absolute() && is_supported_audio(path) && regular_file(path) =>
            {
                Some(path)
            }
            _ => None,
        }
    }

    pub fn label(&self) -> String {
        self.title.clone().unwrap_or_else(|| match &self.source {
            EntrySource::Local(path) => super::index::path_label(path),
            EntrySource::Unsupported(text) => sanitize_text(text),
        })
    }
}

pub fn is_playlist(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("m3u") || ext.eq_ignore_ascii_case("m3u8"))
}

pub fn import(path: &Path) -> io::Result<Vec<PlaylistEntry>> {
    parse(path, &fs::read_to_string(path)?)
}

pub(super) fn parse(path: &Path, raw: &str) -> io::Result<Vec<PlaylistEntry>> {
    let path = std::path::absolute(path)?;
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut entries = Vec::new();
    let mut title = None;
    let mut duration_ms = None;
    for line in raw.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some(info) = line.strip_prefix("#EXTINF:") {
            (duration_ms, title) = info
                .split_once(',')
                .map_or((None, None), |(seconds, label)| {
                    let duration = seconds
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .and_then(|seconds| std::time::Duration::try_from_secs_f64(seconds).ok())
                        .and_then(|duration| u64::try_from(duration.as_millis()).ok());
                    let label = sanitize_text(label);
                    (
                        duration.filter(|&ms| ms > 0),
                        (!label.is_empty()).then_some(label),
                    )
                });
        } else if !line.starts_with('#') {
            entries.push(PlaylistEntry {
                id: entries.len() as EntryId + 1,
                source: entry_source(parent, line),
                title: title.take(),
                duration_ms: duration_ms.take(),
            });
        }
    }
    Ok(entries)
}

fn entry_source(parent: &Path, text: &str) -> EntrySource {
    let path = Path::new(text);
    let scheme = text.split_once(':').is_some_and(|(prefix, _)| {
        prefix.starts_with(|ch: char| ch.is_ascii_alphabetic())
            && prefix
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || b"+.-".contains(&ch))
    });
    let unsupported = || EntrySource::Unsupported(text.to_owned());
    if (scheme && !path.is_absolute())
        || text.starts_with("//")
        || text.starts_with(r"\\")
        || text.chars().any(char::is_control)
        || is_playlist(path)
        || !is_supported_audio(path)
        || (!path.is_absolute()
            && (path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_)))))
    {
        return unsupported();
    }
    let full = parent.join(path);
    let mut normalized = PathBuf::new();
    for component in full.components() {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            _ => normalized.push(component.as_os_str()),
        }
    }
    // Preserve filesystem resolution (including relative parent segments) for existing paths.
    if full != normalized && regular_file(&full) {
        let canonical = full.canonicalize().unwrap_or(full);
        return EntrySource::Local(canonical);
    }
    // Retain the original path when it cannot be validated yet.
    EntrySource::Local(full)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::library::tests::TestLibrary;

    #[test]
    fn utf8_import_preserves_duplicate_occurrences() {
        let fixture = TestLibrary::new();
        let track = fixture.file("Музыка/песня.flac", b"");
        let list = fixture.file("Музыка/порядок.m3u8", format!(
            "\u{feff}#EXTM3U\r\n#EXTINF:42,Первый, заголовок\r\nпесня.flac\r\n#EXTINF:-1,Повтор\r\n{}\r\nнет.flac\r\nhttps://example.com/song.flac\r\nftp://example.com/song.mp3\r\nвложенный.m3u\r\n",
            track.display()
        ).as_bytes());
        let entries = import(&list).unwrap();
        assert_eq!(entries.len(), 6);
        assert_eq!(entries[0].title.as_deref(), Some("Первый, заголовок"));
        assert_eq!(entries[1].title.as_deref(), Some("Повтор"));
        assert_eq!(entries[0].source, EntrySource::Local(track.clone()));
        assert_eq!(entries[1].source, entries[0].source);
        assert_eq!(
            entries[2].source,
            EntrySource::Local(fixture.0.join("Музыка/нет.flac"))
        );
        assert!(
            entries[3..]
                .iter()
                .all(|entry| matches!(entry.source, EntrySource::Unsupported(_)))
        );
        assert_eq!(
            entries
                .iter()
                .filter_map(PlaylistEntry::playable_path)
                .collect::<Vec<_>>(),
            [track.as_path(), track.as_path()]
        );
        assert_eq!(entries[2].title, None);
    }
}
