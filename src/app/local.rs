use super::App;
use crate::core::library::index::{
    AlbumKey, ArtistKey, FolderNode, LibraryIndex, deduplicated_track_ids, path_label,
};
use crate::core::library::playlists::{self, EntryId, EntrySource, PlaylistEntry};
use crate::core::library::{
    LibraryEvent, ScanUpdate, inspect_file, is_supported_audio, real_directory, regular_file,
    sanitize_text, search_fold, sort_tracks, spawn_library_scan, stable_track_id,
};
use crate::core::types::{SourceTab, TrackId, TrackMeta, TrackSource};
use crate::ui::text_input::TextField;
use crossbeam_channel::bounded;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LocalView {
    #[default]
    Tracks,
    Albums,
    Artists,
    Folders,
}

impl LocalView {
    pub const ALL: [Self; 4] = [Self::Tracks, Self::Albums, Self::Artists, Self::Folders];

    pub fn label(self) -> &'static str {
        match self {
            Self::Tracks => "All tracks",
            Self::Albums => "Albums",
            Self::Artists => "Artists",
            Self::Folders => "Playlists",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LocalLocation {
    Folder(PathBuf),
    Album(AlbumKey),
    Artist(ArtistKey),
    Imported(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalRowKey {
    Back,
    Open(LocalLocation),
    Track(TrackId),
    Entry(EntryId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryStatus {
    Missing,
    Unsupported,
}

pub struct LocalRow {
    pub key: LocalRowKey,
    pub label: String,
    pub track: Option<TrackId>,
    pub status: Option<EntryStatus>,
}

impl LocalRow {
    fn open(location: LocalLocation, label: String) -> Self {
        Self {
            key: LocalRowKey::Open(location),
            label,
            track: None,
            status: None,
        }
    }

    fn track(id: TrackId) -> Self {
        Self {
            key: LocalRowKey::Track(id),
            label: String::new(),
            track: Some(id),
            status: None,
        }
    }
}

fn matches_folded(text: &str, term: &str) -> bool {
    text.contains(term) || (text.contains(' ') && text.replace(' ', "").contains(term))
}

fn track_matches(track: &TrackMeta, terms: &[&str]) -> bool {
    let fields = [
        track.title.as_str(),
        &track.artist,
        track.album_artist.as_deref().unwrap_or(""),
        &track.album,
        &track.file_name,
    ]
    // Cached haystacks can predate the current normalization.
    .map(search_fold);
    terms
        .iter()
        .all(|term| fields.iter().any(|field| matches_folded(field, term)))
}

struct LocalFrame {
    location: LocalLocation,
    search: TextField,
}

#[derive(Default)]
pub struct LocalState {
    pub view: LocalView,
    search: [TextField; 4],
    navigation: Vec<LocalFrame>,
    index: LibraryIndex,
    directories: BTreeSet<PathBuf>,
    playlist_files: BTreeSet<PathBuf>,
    imported: Vec<PlaylistEntry>,
    pub(super) external_tracks: HashMap<TrackId, TrackMeta>,
    scan_ids: HashSet<TrackId>,
    pub(super) recent_downloads: HashSet<TrackId>,
    pub(super) generation: u64,
    pub(super) cache_path: Option<PathBuf>,
    pub(super) download_dir: Option<PathBuf>,
}

impl LocalState {
    pub(super) fn new(view: LocalView) -> Self {
        Self {
            view,
            ..Self::default()
        }
    }

    /// The folders and playlists of the library, for the index.
    pub(super) fn folders(&self) -> (&BTreeSet<PathBuf>, &BTreeSet<PathBuf>) {
        (&self.directories, &self.playlist_files)
    }

    pub(super) fn set_folders(&mut self, (directories, playlists): (BTreeSet<PathBuf>, BTreeSet<PathBuf>)) {
        self.directories = directories;
        self.playlist_files = playlists;
    }

    /// The view, its searches, and the folders entered with theirs.
    pub(super) fn place(&self) -> (LocalView, [&str; 4], Vec<(&LocalLocation, &str)>) {
        let entered = self.navigation.iter();
        (
            self.view,
            self.search.each_ref().map(TextField::as_str),
            entered.map(|frame| (&frame.location, frame.search.as_str())).collect(),
        )
    }

    pub(super) fn go_to(&mut self, (view, search, entered): (LocalView, [String; 4], Vec<(LocalLocation, String)>)) {
        self.view = view;
        for (field, text) in self.search.iter_mut().zip(&search) {
            field.set(text);
        }
        for (location, text) in entered {
            if let LocalLocation::Imported(path) = &location {
                let Ok(entries) = playlists::import(path) else {
                    break;
                };
                self.imported = entries;
            }
            let mut search = TextField::default();
            search.set(&text);
            self.navigation.push(LocalFrame { location, search });
        }
    }

    pub fn location(&self) -> Option<&LocalLocation> {
        self.navigation.last().map(|frame| &frame.location)
    }

    pub fn depth(&self) -> usize {
        self.navigation.len()
    }

    pub fn search(&self) -> &TextField {
        self.navigation
            .last()
            .map_or(&self.search[self.view.index()], |frame| &frame.search)
    }

    pub fn search_mut(&mut self) -> &mut TextField {
        self.navigation
            .last_mut()
            .map_or(&mut self.search[self.view.index()], |frame| {
                &mut frame.search
            })
    }
}

impl App {
    fn scan_roots(&self) -> Vec<PathBuf> {
        let mut roots = self.roots.clone();
        if let Some(downloads) = &self.local.download_dir
            && real_directory(downloads)
        {
            roots.push(downloads.clone());
            return crate::core::library::index::deduplicate_roots(roots);
        }
        roots
    }

    pub(super) fn index_download(&mut self, path: &Path) -> bool {
        if !is_supported_audio(path) {
            return false;
        }
        let path = self
            .scan_roots()
            .iter()
            .filter_map(|root| {
                let canonical = root.canonicalize().ok()?;
                let relative = path.strip_prefix(&canonical).ok()?;
                Some((relative.components().count(), root.join(relative)))
            })
            .min_by_key(|(depth, _)| *depth)
            .map_or_else(|| path.to_path_buf(), |(_, path)| path);
        let Some(mut track) = inspect_file(&path, &HashMap::new()) else {
            return false;
        };
        if let Some(previous) = self.tracks_by_id.get(&track.id) {
            track.first_seen_secs = previous.first_seen_secs;
        }
        self.local.recent_downloads.insert(track.id);
        self.tracks_by_id.insert(track.id, track);
        true
    }

    pub(super) fn reset_local_library(&mut self) {
        self.tracks_by_id
            .retain(|id, _| self.local.recent_downloads.contains(id));
        self.local.directories.clear();
        self.local.playlist_files.clear();
        self.local.navigation.clear();
        self.local.imported.clear();
        self.local_rows.clear();
        self.selected_idx = 0;
        self.list_scroll = 0;
    }

    pub(super) fn start_library_scan(&mut self) {
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.scan_cancel = Arc::new(AtomicBool::new(false));
        self.local.generation += 1;
        self.local.scan_ids.clear();
        self.scanned_count = 0;
        let roots = self.scan_roots();
        self.scanning = !roots.is_empty();
        self.reindex_library();
        if self.scanning {
            let (tx, rx) = bounded(128);
            self.library_rx = rx;
            if let Err(error) = spawn_library_scan(
                roots,
                self.local.generation,
                self.local.cache_path.clone(),
                tx,
                self.scan_cancel.clone(),
            ) {
                self.scanning = false;
                self.set_status(format!("Could not start the scan ({error})"));
            }
        }
    }

    pub(super) fn apply_library_event(&mut self, event: LibraryEvent) -> bool {
        if event.generation != self.local.generation {
            return false;
        }
        match event.update {
            ScanUpdate::CacheLoaded(tracks) => {
                for track in tracks {
                    self.tracks_by_id.entry(track.id).or_insert(track);
                }
            }
            ScanUpdate::Batch(batch) => {
                for track in batch.tracks {
                    self.local.scan_ids.insert(track.id);
                    self.tracks_by_id.insert(track.id, track);
                }
                self.local.directories.extend(batch.directories);
                self.local.playlist_files.extend(batch.playlists);
                self.scanned_count = self.local.scan_ids.len();
            }
            ScanUpdate::Finished { errors, cacheable } => {
                self.tracks_by_id.retain(|id, track| {
                    (self.local.scan_ids.contains(id) || self.local.recent_downloads.contains(id))
                        && matches!(&track.source, TrackSource::Local(path) if regular_file(path))
                });
                self.local.recent_downloads.retain(|id| {
                    self.tracks_by_id.contains_key(id) && !self.local.scan_ids.contains(id)
                });
                self.local.directories.retain(|path| real_directory(path));
                self.local.playlist_files.retain(|path| regular_file(path));
                self.local.scan_ids.clear();
                self.scanned_count = self.tracks_by_id.len();
                self.scanning = false;
                // Only the app can publish the accepted generation to the cache.
                if cacheable && let Some(path) = &self.local.cache_path {
                    crate::core::library::save_cache_at(path, self.tracks_by_id.values().cloned());
                }
                if errors > 0 {
                    self.set_status(format!(
                        "Scan finished: {} tracks ({errors} skipped)",
                        self.scanned_count
                    ));
                }
            }
        }
        true
    }

    pub(super) fn reindex_library(&mut self) {
        let mut roots = self.scan_roots();
        let outside_downloads: BTreeSet<_> = self
            .local
            .recent_downloads
            .iter()
            .filter_map(|id| {
                let TrackSource::Local(path) = &self.tracks_by_id.get(id)?.source else {
                    return None;
                };
                (!roots.iter().any(|root| path.starts_with(root)))
                    .then(|| path.parent().map(Path::to_path_buf))
                    .flatten()
            })
            .collect();
        roots.extend(outside_downloads);
        self.all_tracks = self.tracks_by_id.values().cloned().collect();
        sort_tracks(
            &mut self.all_tracks,
            self.config.sort_field,
            self.config.sort_dir,
        );
        self.local.index = LibraryIndex::build(
            &roots,
            &self.local.directories,
            &self.local.playlist_files,
            &self.all_tracks,
        );
        let unique = deduplicated_track_ids(&roots, &self.all_tracks);
        self.all_tracks.retain(|track| unique.contains(&track.id));
        self.rebuild_library_view();
    }

    pub fn switch_local_view(&mut self, view: LocalView) {
        if view != self.local.view {
            self.local.view = view;
            self.config.local_view = view;
            self.persist_config();
            self.local.navigation.clear();
            self.local.imported.clear();
            self.reset_local_selection();
        }
    }

    /// The whole library, no folder entered and no search.
    pub(super) fn show_all_tracks(&mut self) {
        self.local.navigation.clear();
        self.local.imported.clear();
        self.local.search[LocalView::Tracks.index()].clear();
        if self.local.view == LocalView::Tracks {
            self.reset_local_selection();
        } else {
            self.switch_local_view(LocalView::Tracks);
        }
    }

    fn reset_local_selection(&mut self) {
        self.selected_idx = 0;
        self.list_scroll = 0;
        self.local_rows.clear();
        self.rebuild_library_view();
    }

    pub fn local_track(&self, id: TrackId) -> Option<&TrackMeta> {
        self.tracks_by_id
            .get(&id)
            .or_else(|| self.local.external_tracks.get(&id))
    }

    fn folder_rows(folder: &FolderNode) -> impl Iterator<Item = LocalRow> + '_ {
        folder
            .children
            .iter()
            .map(|path| LocalRow::open(LocalLocation::Folder(path.clone()), path_label(path)))
            .chain(folder.playlists.iter().map(|path| {
                LocalRow::open(LocalLocation::Imported(path.clone()), path_label(path))
            }))
    }

    pub fn rebuild_library_view(&mut self) {
        self.hitboxes.invalidate();
        let selection = self
            .local_rows
            .get(self.selected_idx)
            .map(|row| (row.key.clone(), row.track));
        let index = &self.local.index;
        let mut rows = Vec::new();
        let location = self.local.location().cloned();
        if location.is_some() {
            rows.push(LocalRow {
                key: LocalRowKey::Back,
                label: "..".into(),
                track: None,
                status: None,
            });
        }
        let album_row = |key: &AlbumKey, count: usize| {
            let album = &index.albums[key];
            let label = if album.artist.is_empty() {
                format!("{} · {count} tracks", album.title)
            } else {
                format!("{} — {} · {count} tracks", album.title, album.artist)
            };
            LocalRow::open(LocalLocation::Album(key.clone()), label)
        };
        match location.as_ref() {
            None => match self.local.view {
                LocalView::Tracks => rows.extend(
                    self.all_tracks
                        .iter()
                        .map(|track| LocalRow::track(track.id)),
                ),
                LocalView::Albums => rows.extend(
                    index
                        .albums
                        .iter()
                        .map(|(key, album)| album_row(key, album.tracks.len())),
                ),
                LocalView::Artists => rows.extend(index.artists.iter().map(|(key, artist)| {
                    LocalRow::open(LocalLocation::Artist(key.clone()), artist.name.clone())
                })),
                LocalView::Folders => {
                    if let [root] = index.roots.as_slice() {
                        let folder = &index.folders[root];
                        rows.extend(Self::folder_rows(folder));
                        rows.extend(folder.tracks.iter().copied().map(LocalRow::track));
                    } else {
                        rows.extend(index.roots.iter().map(|path| {
                            LocalRow::open(
                                LocalLocation::Folder(path.clone()),
                                sanitize_text(&path.to_string_lossy()),
                            )
                        }));
                    }
                }
            },
            Some(LocalLocation::Folder(path)) => {
                if let Some(folder) = index.folders.get(path) {
                    rows.extend(Self::folder_rows(folder));
                    rows.extend(folder.tracks.iter().copied().map(LocalRow::track));
                }
            }
            Some(LocalLocation::Album(key)) => {
                let tracks = match self
                    .local
                    .navigation
                    .iter()
                    .rev()
                    .nth(1)
                    .map(|frame| &frame.location)
                {
                    Some(LocalLocation::Artist(artist)) => index
                        .artists
                        .get(artist)
                        .and_then(|artist| artist.albums.get(key)),
                    _ => index.albums.get(key).map(|album| &album.tracks),
                };
                if let Some(tracks) = tracks {
                    rows.extend(tracks.iter().copied().map(LocalRow::track));
                }
            }
            Some(LocalLocation::Artist(key)) => {
                if let Some(artist) = index.artists.get(key) {
                    rows.extend(
                        artist
                            .albums
                            .iter()
                            .map(|(key, tracks)| album_row(key, tracks.len())),
                    );
                    rows.extend(artist.loose.iter().copied().map(LocalRow::track));
                }
            }
            Some(LocalLocation::Imported(_)) => {
                rows.extend(Self::playlist_rows(
                    &self.local.imported,
                    &self.tracks_by_id,
                    &mut self.local.external_tracks,
                ));
            }
        }

        if self.marks.has_top() {
            // Folders and albums keep their place above the songs.
            rows.sort_by_cached_key(|row| match row.key {
                LocalRowKey::Back | LocalRowKey::Open(_) => (0, 0),
                _ => row
                    .track
                    .and_then(|id| self.local_track(id))
                    .and_then(|track| self.marks.rank(&crate::core::marks::song_key(track)))
                    .map_or((2, 0), |rank| (1, rank)),
            });
        }

        let query = search_fold(self.local.search().as_str());
        let terms: Vec<_> = query.split_whitespace().collect();
        if !terms.is_empty() {
            rows.retain(|row| {
                if row.key == LocalRowKey::Back {
                    return true;
                }
                let label = search_fold(&row.label);
                let remaining: Vec<_> = terms
                    .iter()
                    .copied()
                    .filter(|term| !matches_folded(&label, term))
                    .collect();
                if remaining.is_empty() {
                    return true;
                }
                let matches_track = |id| {
                    self.local_track(id)
                        .is_some_and(|track| track_matches(track, &remaining))
                };
                match &row.key {
                    LocalRowKey::Open(LocalLocation::Album(key)) => {
                        let tracks = match &location {
                            Some(LocalLocation::Artist(artist)) => {
                                &index.artists[artist].albums[key]
                            }
                            _ => &index.albums[key].tracks,
                        };
                        tracks.iter().copied().any(matches_track)
                    }
                    LocalRowKey::Open(LocalLocation::Artist(key)) => {
                        let artist = &index.artists[key];
                        artist
                            .loose
                            .iter()
                            .chain(artist.albums.values().flatten())
                            .copied()
                            .any(matches_track)
                    }
                    _ => row.track.is_some_and(matches_track),
                }
            });
        }
        self.visible_ids = rows.iter().filter_map(|row| row.track).collect();
        self.selected_idx = selection
            .and_then(|(key, track)| {
                rows.iter()
                    .position(|row| row.key == key)
                    .or_else(|| self.row_of_song(&rows, track?))
            })
            .unwrap_or_else(|| self.selected_idx.min(rows.len().saturating_sub(1)));
        self.local_rows = rows;
    }

    fn playlist_rows(
        entries: &[PlaylistEntry],
        scanned: &HashMap<TrackId, TrackMeta>,
        external: &mut HashMap<TrackId, TrackMeta>,
    ) -> Vec<LocalRow> {
        let empty_cache = HashMap::new();
        entries
            .iter()
            .map(|entry| {
                let track = entry.playable_path().and_then(|path| {
                    let id = stable_track_id(path);
                    if !scanned.contains_key(&id) && !external.contains_key(&id) {
                        external.insert(id, inspect_file(path, &empty_cache)?);
                    }
                    Some(id)
                });
                let status = match (&entry.source, track) {
                    (EntrySource::Unsupported(_), _) => Some(EntryStatus::Unsupported),
                    (_, None) => Some(EntryStatus::Missing),
                    _ => None,
                };
                LocalRow {
                    key: LocalRowKey::Entry(entry.id),
                    label: entry.label(),
                    track,
                    status,
                }
            })
            .collect()
    }

    pub fn local_breadcrumbs(&self) -> Vec<String> {
        std::iter::once(self.local.view.label().to_owned())
            .chain(self.local.navigation.iter().map(|frame| {
                match &frame.location {
                    LocalLocation::Folder(path) | LocalLocation::Imported(path) => path_label(path),
                    LocalLocation::Album(key) => self
                        .local
                        .index
                        .albums
                        .get(key)
                        .map(|album| album.title.clone())
                        .unwrap_or_default(),
                    LocalLocation::Artist(key) => self
                        .local
                        .index
                        .artists
                        .get(key)
                        .map(|artist| artist.name.clone())
                        .unwrap_or_default(),
                }
            }))
            .collect()
    }

    pub fn go_to_local_depth(&mut self, depth: usize) {
        if depth >= self.local.depth() {
            return;
        }
        let key = LocalRowKey::Open(self.local.navigation[depth].location.clone());
        self.local.navigation.truncate(depth);
        self.local.imported.clear();
        self.reset_local_selection();
        if let Some(idx) = self.local_rows.iter().position(|row| row.key == key) {
            self.selected_idx = idx;
        }
    }

    pub fn go_up_local(&mut self) {
        self.go_to_local_depth(self.local.depth().saturating_sub(1));
    }

    fn enter_local(&mut self, location: LocalLocation) {
        if let LocalLocation::Imported(path) = &location {
            match playlists::import(path) {
                Ok(entries) => self.local.imported = entries,
                Err(error) => {
                    self.set_status(format!("Could not open the playlist ({error})"));
                    return;
                }
            }
        }
        self.local.navigation.push(LocalFrame {
            location,
            search: TextField::default(),
        });
        self.reset_local_selection();
        self.selected_idx = usize::from(self.local_rows.len() > 1);
    }

    pub fn play_selected(&mut self) {
        if self
            .local_rows
            .get(self.selected_idx)
            .is_some_and(|row| matches!(row.key, LocalRowKey::Entry(_)))
        {
            self.rebuild_library_view();
        }
        let Some(row) = self.local_rows.get(self.selected_idx) else {
            return;
        };
        match &row.key {
            LocalRowKey::Back => self.go_up_local(),
            LocalRowKey::Open(location) => self.enter_local(location.clone()),
            LocalRowKey::Track(_) | LocalRowKey::Entry(_) => {
                if row.track.is_some() {
                    let pos = self.local_rows[..self.selected_idx]
                        .iter()
                        .filter(|row| row.track.is_some())
                        .count();
                    self.start_local_queue(self.visible_ids.clone(), Some(pos));
                }
            }
        }
    }

    /// The artist whose list is open, or who is selected in the list of artists.
    fn local_artist(&self) -> Option<&ArtistKey> {
        let location =
            self.local
                .location()
                .or_else(|| match &self.local_rows.get(self.selected_idx)?.key {
                    LocalRowKey::Open(location) => Some(location),
                    _ => None,
                });
        match location {
            Some(LocalLocation::Artist(key)) => Some(key),
            _ => None,
        }
    }

    /// What `F5` plays here, as it is told to the user.
    pub fn local_play_all_label(&self) -> Option<&'static str> {
        match self.local.location() {
            Some(LocalLocation::Folder(_)) => Some("F5 Play folder"),
            _ => self.local_artist().map(|_| "F5 Play artist"),
        }
    }

    /// All songs of the open folder, or of an artist: album by album, then those without one.
    pub fn play_local_folder(&mut self) {
        if self.active_tab != SourceTab::Local {
            return;
        }
        let index = &self.local.index;
        let mut queue = if let Some(LocalLocation::Folder(path)) = self.local.location() {
            index.recursive_queue(path, &self.tracks_by_id)
        } else if let Some(artist) = self.local_artist().and_then(|key| index.artists.get(key)) {
            let albums = artist.albums.values().flatten();
            albums.chain(&artist.loose).copied().collect()
        } else {
            return;
        };
        queue.retain(|id| {
            matches!(&self.tracks_by_id[id].source, TrackSource::Local(path) if regular_file(path))
        });
        if queue.is_empty() {
            self.set_status("No tracks here");
        } else {
            self.start_local_queue(queue, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::library::{ScanBatch, tests::TestLibrary};
    use std::fs;

    fn finish_download(app: &mut App, path: &Path) {
        let (events, receiver) = bounded(1);
        app.savers.events = receiver;
        events
            .send(crate::core::autosave::SaveEvent::Saved(
                path.canonicalize().unwrap(),
            ))
            .unwrap();
        app.tick(0.0);
    }

    #[test]
    fn saved_track_refreshes_the_library_without_leaving_the_current_folder() {
        let fixture = TestLibrary::new();
        let existing = fixture.track("Mix/Existing.mp3");
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.clone()];
        app.tracks_by_id.insert(existing.id, existing.clone());
        app.reindex_library();
        app.switch_local_view(LocalView::Folders);
        app.enter_local(LocalLocation::Folder(fixture.0.join("Mix")));

        app.switch_tab(SourceTab::SoundCloud);
        let downloaded = fixture.track("Downloaded.m4a");
        let also_downloaded = fixture.track("Also downloaded.opus");
        for track in [&downloaded, &also_downloaded] {
            let TrackSource::Local(path) = &track.source else {
                unreachable!()
            };
            finish_download(&mut app, path);
        }
        assert_eq!(app.active_tab, SourceTab::SoundCloud);
        assert!(!app.scanning);
        app.switch_tab(SourceTab::Local);

        assert_eq!(app.local.depth(), 1);
        assert_eq!(app.visible_ids, [existing.id]);
        app.go_up_local();
        assert!(app.visible_ids.contains(&downloaded.id));
        assert!(app.visible_ids.contains(&also_downloaded.id));
    }

    #[test]
    fn download_joins_sorted_filtered_library_without_changing_playback_or_selection() {
        use crate::core::types::{SortDir, SortField, TransportState};
        let fixture = TestLibrary::new();
        let config = AppConfig::default();
        let (mut app, audio, _) = App::for_test(config);
        app.config.sort_field = SortField::Title;
        app.config.sort_dir = SortDir::Desc;
        app.roots = vec![fixture.0.clone()];
        let existing = fixture.track("Mix Alpha.mp3");
        let selected = fixture.track("Mix Beta.mp3");
        app.tracks_by_id
            .extend([&existing, &selected].map(|track| (track.id, track.clone())));
        app.local.search_mut().set("mix");
        app.reindex_library();
        app.play_selected();
        let _ = audio.try_recv().unwrap();
        app.audio.set_test_state(TransportState::Playing);
        let queue = app.queue.track_ids();
        let download = fixture.file("Mix Gamma.m4a", b"");
        finish_download(&mut app, &download);
        assert_eq!(app.active_tab, SourceTab::Local);
        assert_eq!(
            app.visible_ids,
            [stable_track_id(&download), selected.id, existing.id]
        );
        assert_eq!(app.local.search().as_str(), "mix");
        assert_eq!(app.visible_ids[app.selected_idx], selected.id);
        assert_eq!(app.queue.track_ids(), queue);
        assert_eq!(app.snapshot.state, TransportState::Playing);
        assert!(audio.try_recv().is_err());
    }

    #[test]
    fn unscanned_library_keeps_downloads_from_other_folders_after_a_scan_finishes() {
        let fixture = TestLibrary::new();
        let (mut app, _, _) = App::for_test(AppConfig::default());
        let download = fixture.file("new-download-folder/Existing.m4a", b"");
        finish_download(&mut app, &download);
        let id = app.visible_ids[0];
        assert!(app.local_track(id).is_some());
        let selected_folder = fixture.0.join("local-folder");
        fs::create_dir(&selected_folder).unwrap();
        app.set_library_folder(selected_folder);
        while app.scanning {
            let event = app
                .library_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("library scan should finish");
            assert!(app.apply_library_event(event));
            app.reindex_library();
        }
        assert_eq!(app.visible_ids, [id]);
        app.switch_local_view(LocalView::Folders);
        assert!(app.local_rows.iter().any(|row| matches!(
            &row.key,
            LocalRowKey::Open(LocalLocation::Folder(path))
                if path.file_name().is_some_and(|name| name == "new-download-folder")
        )));
    }

    #[test]
    fn all_tracks_deduplication_does_not_hide_folder_playlist_copies() {
        let fixture = TestLibrary::new();
        let root = fixture.track("Song.mp3");
        let copy = fixture.track("Mix/song.mp3");
        let extra = fixture.track("Mix/Extra.flac");
        let nested = fixture.track("Mix/Nested/Song.mp3");
        let mut config = AppConfig::default();
        config.sort_field = crate::core::types::SortField::Title;
        config.sort_dir = crate::core::types::SortDir::Asc;
        config.shuffle = false;
        let (mut app, audio, _) = App::for_test(config);
        app.roots = vec![fixture.0.clone()];
        app.tracks_by_id
            .extend([&root, &copy, &extra, &nested].map(|track| (track.id, track.clone())));
        app.reindex_library();
        assert_eq!(app.visible_ids, [extra.id, root.id]);

        app.local.search_mut().set("sOnG");
        app.rebuild_library_view();
        assert_eq!(app.visible_ids, [root.id]);
        app.play_selected();
        assert_eq!(app.queue.track_ids(), [root.id]);
        assert!(matches!(
            audio.try_recv().unwrap(),
            crate::core::types::AudioCommand::Open { playable, .. } if playable.source == root.source
        ));

        app.switch_local_view(LocalView::Folders);
        assert_eq!(app.local_rows.len(), 2);
        assert_eq!(app.local_rows[0].label, "Mix");
        app.local.search_mut().set("son");
        app.rebuild_library_view();
        assert_eq!(app.visible_ids, [root.id]);
        app.local.search_mut().set("");
        app.rebuild_library_view();
        app.selected_idx = 0;
        app.play_selected();
        assert_eq!(app.visible_ids, [extra.id, copy.id]);
        assert_eq!(app.local_rows[0].key, LocalRowKey::Back);
        assert_eq!(app.local_rows[1].label, "Nested");
        app.play_local_folder();
        assert_eq!(app.queue.track_ids(), [extra.id, nested.id, copy.id]);
        app.selected_idx = 1;
        app.play_selected();
        assert_eq!(app.visible_ids, [nested.id]);
    }

    #[test]
    fn all_songs_of_an_artist_play_from_the_list_and_from_inside() {
        let fixture = TestLibrary::new();
        let make = |path: &str, artist: &str, album: &str| {
            let mut track = fixture.track(path);
            track.artist = artist.into();
            track.album = album.into();
            track
        };
        let single = make("a.mp3", "Nujabes", "");
        let second = make("b.mp3", "Nujabes", "Spiritual State");
        let first = make("c.mp3", "Nujabes", "Modal Soul");
        let other = make("d.mp3", "Aphex Twin", "Drukqs");
        let mut config = AppConfig::default();
        config.shuffle = false;
        let (mut app, _, _) = App::for_test(config);
        app.roots = vec![fixture.0.clone()];
        app.tracks_by_id
            .extend([&single, &second, &first, &other].map(|track| (track.id, track.clone())));
        app.reindex_library();
        assert_eq!(app.local_play_all_label(), None);
        app.play_local_folder();
        assert!(app.queue.track_ids().is_empty());

        app.switch_local_view(LocalView::Artists);
        app.selected_idx = 1;
        assert_eq!(app.local_play_all_label(), Some("F5 Play artist"));
        app.play_local_folder();
        assert_eq!(app.queue.track_ids(), [first.id, second.id, single.id]);

        app.selected_idx = 0;
        app.play_local_folder();
        assert_eq!(app.queue.track_ids(), [other.id]);

        // inside, whatever is selected there
        app.selected_idx = 1;
        app.play_selected();
        for row in 0..app.local_rows.len() {
            app.selected_idx = row;
            app.play_local_folder();
            assert_eq!(app.queue.track_ids(), [first.id, second.id, single.id]);
        }
        // one of the albums: only a folder or an artist is played whole
        app.selected_idx = 1;
        app.play_selected();
        assert_eq!(app.local_play_all_label(), None);
    }

    #[test]
    fn partial_search_uses_track_tags_in_all_local_views_with_old_cache() {
        let fixture = TestLibrary::new();
        let mut track = fixture.track("Мой-микс/live_take.mp3");
        track.title = "Don’t Stop (Ёлка)".into();
        track.artist = "AC/DC".into();
        track.album = "Back–in Black".into();
        track.album_artist = Some("The Band".into());
        track.search_haystack = "obsolete cached text".into();
        let other = fixture.track("Other.flac");
        let playlist = fixture.file("Вечерний_плейлист.m3u", b"");
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.clone()];
        app.local.playlist_files.insert(playlist.clone());
        app.tracks_by_id
            .extend([track.clone(), other].map(|track| (track.id, track)));
        app.reindex_library();

        for query in [
            "don",
            "dont",
            "doN'T",
            "елка",
            "acdc",
            "ac dc",
            "ack-in",
            "live take",
            "the ban",
            "dont acdc елк",
        ] {
            app.local.search_mut().set(query);
            app.rebuild_library_view();
            assert_eq!(app.visible_ids, [track.id], "{query}");
        }

        app.switch_local_view(LocalView::Albums);
        app.local.search_mut().set("dont елк");
        app.rebuild_library_view();
        assert_eq!(app.local_rows.len(), 1);
        assert!(app.local_rows[0].label.starts_with("Back–in Black"));
        app.play_selected();
        assert_eq!(app.visible_ids, [track.id]);

        app.switch_local_view(LocalView::Artists);
        for query in ["back in", "dont елк"] {
            app.local.search_mut().set(query);
            app.rebuild_library_view();
            assert!(
                app.local_rows.iter().any(|row| row.label == "AC/DC"),
                "{query}"
            );
        }
        app.play_selected();
        app.local.search_mut().set("dont");
        app.rebuild_library_view();
        assert!(
            app.local_rows
                .iter()
                .any(|row| row.label.starts_with("Back–in Black"))
        );

        app.switch_local_view(LocalView::Folders);
        app.local.search_mut().set("вечер плей");
        app.rebuild_library_view();
        assert_eq!(app.local_rows.len(), 1);
        assert_eq!(
            app.local_rows[0].key,
            LocalRowKey::Open(LocalLocation::Imported(playlist))
        );
        app.local.search_mut().set("мой мик");
        app.rebuild_library_view();
        assert_eq!(app.local_rows.len(), 1);
        app.play_selected();
        app.local.search_mut().set("stop елк");
        app.rebuild_library_view();
        assert_eq!(app.visible_ids, [track.id]);
    }

    #[test]
    fn finish_prunes_cached_and_midscan_deletions_and_stale_generation_cannot_publish() {
        let fixture = TestLibrary::new();
        let cached = fixture.track("old/cached.mp3");
        let deleted = fixture.track("new/deleted.mp3");
        let retained = fixture.track("new/retained.mp3");
        let (mut app, _, _) = App::for_test(AppConfig::default());
        let cache = fixture.0.join("library_cache.json");
        app.local.cache_path = Some(cache.clone());
        app.set_library_folder(fixture.0.join("old"));
        let obsolete = app.local.generation;
        app.set_library_folder(fixture.0.join("new"));
        let active = app.local.generation;
        assert_ne!(obsolete, active);
        let (tx, rx) = bounded(12);
        app.library_rx = rx;
        tx.send(LibraryEvent {
            generation: active,
            update: ScanUpdate::CacheLoaded(vec![cached.clone()]),
        })
        .unwrap();
        tx.send(LibraryEvent {
            generation: active,
            update: ScanUpdate::Batch(ScanBatch {
                tracks: vec![deleted.clone(), retained.clone()],
                ..ScanBatch::default()
            }),
        })
        .unwrap();
        app.drain_library_events();
        assert_eq!(app.local_rows.len(), 3);

        let TrackSource::Local(deleted_path) = deleted.source else {
            unreachable!()
        };
        fs::remove_file(deleted_path).unwrap();
        let finish = || ScanUpdate::Finished {
            errors: 0,
            cacheable: true,
        };
        for generation in [obsolete, active] {
            tx.send(LibraryEvent {
                generation,
                update: finish(),
            })
            .unwrap();
        }
        app.drain_library_events();
        let saved = fs::read(&cache).unwrap();
        assert_eq!(app.visible_ids, [retained.id]);
        assert!(!app.scanning);
        assert_eq!(app.scanned_count, 1);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&saved).unwrap()["tracks"][0]["id"],
            retained.id
        );
        tx.send(LibraryEvent {
            generation: obsolete,
            update: ScanUpdate::Batch(ScanBatch {
                tracks: vec![cached],
                ..ScanBatch::default()
            }),
        })
        .unwrap();
        tx.send(LibraryEvent {
            generation: obsolete,
            update: finish(),
        })
        .unwrap();
        app.drain_library_events();
        assert_eq!(app.visible_ids, [retained.id]);
        assert_eq!(fs::read(&cache).unwrap(), saved);
    }

    #[test]
    fn jumping_to_the_playing_track_leaves_the_folder_and_search_it_is_not_in() {
        let fixture = TestLibrary::new();
        let playing = fixture.track("A/Playing.mp3");
        let other = fixture.track("B/Other.mp3");
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.clone()];
        for track in [&playing, &other] {
            app.tracks_by_id.insert(track.id, track.clone());
        }
        app.reindex_library();
        app.start_local_queue(vec![playing.id], Some(0));
        app.switch_local_view(LocalView::Folders);
        app.enter_local(LocalLocation::Folder(fixture.0.join("B")));
        app.local.search_mut().set("other");
        app.switch_tab(SourceTab::SoundCloud);
        app.go_to_playing();
        assert_eq!(app.active_tab, SourceTab::Local);
        assert_eq!(app.local.view, LocalView::Tracks);
        assert_eq!(app.local_rows[app.selected_idx].track, Some(playing.id));
    }
}
