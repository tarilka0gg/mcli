//! What the user did to single songs: which were moved to the top of the
//! lists, and which saved SoundCloud songs were deleted here, so that the next
//! sync does not bring them back.

use crate::core::types::{TrackMeta, TrackSource};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const FILE: &str = "song-marks.json";

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Marks {
    /// Song keys, the first one on top.
    top: Vec<String>,
    /// SoundCloud ids.
    deleted: BTreeSet<String>,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl Marks {
    pub fn load(path: PathBuf) -> Self {
        let mut marks: Self = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        marks.path = Some(path);
        marks
    }

    /// Changes the marks as they are on disk: another `music` may have added
    /// its own since they were read.
    fn change(&mut self, change: impl FnOnce(&mut Self)) -> std::io::Result<()> {
        if let Some(path) = self.path.clone().filter(|path| path.is_file()) {
            *self = Self::load(path);
        }
        change(self);
        match &self.path {
            Some(path) => crate::config::atomic_write(path, &serde_json::to_vec_pretty(self)?),
            None => Ok(()),
        }
    }

    pub fn is_first(&self, key: &str) -> bool {
        self.top.first().is_some_and(|first| first == key)
    }

    pub fn rank(&self, key: &str) -> Option<usize> {
        self.top.iter().position(|top| top == key)
    }

    pub fn has_top(&self) -> bool {
        !self.top.is_empty()
    }

    pub fn put_first(&mut self, key: &str) -> std::io::Result<()> {
        self.change(|marks| {
            marks.top.retain(|top| top != key);
            marks.top.insert(0, key.into());
        })
    }

    pub fn unpin(&mut self, key: &str) -> std::io::Result<()> {
        self.change(|marks| marks.top.retain(|top| top != key))
    }

    pub fn is_deleted(&self, sc_id: &str) -> bool {
        self.deleted.contains(sc_id)
    }

    pub fn delete(&mut self, key: &str, sc_id: Option<&str>) -> std::io::Result<()> {
        self.change(|marks| {
            marks.top.retain(|top| top != key);
            marks.deleted.extend(sc_id.map(str::to_owned));
        })
    }

    pub fn restore(&mut self, sc_id: &str) -> std::io::Result<()> {
        if !self.is_deleted(sc_id) {
            return Ok(());
        }
        self.change(|marks| {
            marks.deleted.remove(sc_id);
        })
    }
}

/// The SoundCloud id in a saved file's name (`… [sc-123].m4a`).
pub fn sc_id(file_name: &str) -> Option<&str> {
    let (_, rest) = file_name.rsplit_once("[sc-")?;
    let (id, _) = rest.split_once(']')?;
    (!id.is_empty()).then_some(id)
}

/// Copies of one SoundCloud song (in Likes and in playlists) share a key.
pub fn sc_key(id: &str) -> String {
    format!("sc-{id}")
}

pub fn song_key(track: &TrackMeta) -> String {
    match (&track.source, sc_id(&track.file_name)) {
        (_, Some(id)) => sc_key(id),
        (TrackSource::Local(path), None) => path.to_string_lossy().into_owned(),
        (_, None) => track.file_name.clone(),
    }
}

/// Puts a file in the system's trash.
pub fn discard(path: &Path) -> Result<(), String> {
    #[cfg(any(test, target_os = "android"))]
    return std::fs::remove_file(path).map_err(|error| error.to_string());
    #[cfg(not(any(test, target_os = "android")))]
    trash::delete(path).map_err(|error| error.to_string())
}

/// Takes a deleted file out of the `.m3u8` lists the sync keeps beside it.
pub fn drop_from_lists(path: &Path) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let list = entry.path();
        if list.extension().is_none_or(|ext| ext != "m3u8") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&list) else {
            continue;
        };
        let mut kept: Vec<&str> = Vec::new();
        for line in text.lines() {
            if line != name {
                kept.push(line);
            } else if kept.last().is_some_and(|last| last.starts_with("#EXTINF")) {
                kept.pop();
            }
        }
        if kept.len() != text.lines().count() {
            let _ = std::fs::write(&list, kept.join("\n") + "\n");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_survive_a_restart_and_a_second_player() {
        let dir = std::env::temp_dir().join(format!("mc-marks-{}", std::process::id()));
        let file = dir.join(FILE);
        let mut one = Marks::load(file.clone());
        let mut two = Marks::load(file.clone());
        one.put_first("sc-1").unwrap();
        two.put_first("sc-2").unwrap();
        one.delete("sc-9", Some("9")).unwrap();
        let read = Marks::load(file);
        assert_eq!((read.rank("sc-2"), read.rank("sc-1")), (Some(0), Some(1)));
        assert!(read.is_deleted("9"));
        one.restore("9").unwrap();
        one.unpin("sc-2").unwrap();
        assert!(one.is_first("sc-1") && !one.is_deleted("9"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ids_come_from_the_last_marker() {
        assert_eq!(sc_id("A [sc-1] - B [sc-22].m4a"), Some("22"));
        assert_eq!(sc_id("A - B.mp3"), None);
    }

    #[test]
    fn a_deleted_file_leaves_its_list() {
        let dir = std::env::temp_dir().join(format!("mc-lists-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let list = dir.join("Likes.m3u8");
        std::fs::write(&list, "#EXTM3U\n#EXTINF:1,a\na.mp3\n#EXTINF:2,b\nb.mp3\n").unwrap();
        drop_from_lists(&dir.join("a.mp3"));
        assert_eq!(
            std::fs::read_to_string(&list).unwrap(),
            "#EXTM3U\n#EXTINF:2,b\nb.mp3\n"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
