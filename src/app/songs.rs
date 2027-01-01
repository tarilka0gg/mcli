//! Deleting single songs and moving them to the top, here and on SoundCloud.

use super::App;
use crate::core::autosave::SC_FOLDER;
use crate::core::marks::{discard, drop_from_lists, sc_id, sc_key, song_key};
use crate::core::queue::QueueSource;
use crate::core::sc::edit::{Lists, Place};
use crate::core::sc::model::{ScSection, ScTrackItem};
use crate::core::sc::worker::{ScRequest, SongEdit};
use crate::core::types::{
    PlayerView, SourceTab, TrackId, TrackMeta, TrackSource, TransportState,
};
use crate::ui::icons::{cells, fit_cells};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

enum Song {
    Local(Box<TrackMeta>),
    SoundCloud(ScTrackItem),
}

impl Song {
    fn title(&self) -> &str {
        match self {
            Self::Local(track) => &track.title,
            Self::SoundCloud(item) => &item.title,
        }
    }

    fn sc_id(&self) -> Option<String> {
        match self {
            Self::Local(track) => sc_id(&track.file_name).map(str::to_owned),
            Self::SoundCloud(item) => Some(item.number()),
        }
    }

    fn key(&self) -> String {
        match self {
            Self::Local(track) => song_key(track),
            Self::SoundCloud(item) => sc_key(&item.number()),
        }
    }
}

/// A name short enough to leave the message after it room on the status line.
pub(super) fn short(title: &str) -> String {
    const MAX: u16 = 40;
    if cells(title) <= MAX {
        return title.to_owned();
    }
    format!("{}…", fit_cells(title, MAX - 1).trim_end())
}

/// The SoundCloud playlist folder a saved file lies in.
fn playlist_folder(path: &Path) -> Option<String> {
    let folder = path.parent()?;
    let playlists = folder.parent()?;
    (playlists.file_name()? == "Playlists" && playlists.parent()?.file_name()? == SC_FOLDER)
        .then(|| folder.file_name()?.to_str().map(str::to_owned))
        .flatten()
}

fn in_likes(path: &Path) -> bool {
    path.parent()
        .is_some_and(|dir| dir.ends_with(Path::new(SC_FOLDER).join("Likes")))
}

impl App {
    /// The song under the cursor; in the views without a list, the playing one.
    fn picked_song(&self) -> Option<Song> {
        if self.view_mode != PlayerView::Split {
            let entry = self.queue.current()?;
            return match &entry.source {
                QueueSource::SoundCloud(item) => Some(Song::SoundCloud(item.clone())),
                QueueSource::Spotify(_) | QueueSource::YouTube(_) | QueueSource::Subsonic(_) => None,
                QueueSource::ImportedLocal(track) => Some(Song::Local(Box::new((**track).clone()))),
                QueueSource::Local => {
                    Some(Song::Local(Box::new(self.local_track(entry.track_id)?.clone())))
                }
            };
        }
        match self.active_tab {
            SourceTab::Local => {
                let id = self.local_rows.get(self.selected_idx)?.track?;
                Some(Song::Local(Box::new(self.local_track(id)?.clone())))
            }
            SourceTab::SoundCloud => {
                let item = self.sc.current_tracks()?.get(self.sc.selected)?;
                Some(Song::SoundCloud(item.clone()))
            }
            SourceTab::Spotify | SourceTab::YouTube | SourceTab::Subsonic => None,
        }
    }

    /// The service whose songs are only played here, not saved, sorted or
    /// deleted, if one of them is picked.
    fn picked_service(&self) -> Option<&'static str> {
        let tab = if self.view_mode == PlayerView::Split {
            self.active_tab
        } else {
            match self.queue.current()?.source {
                QueueSource::Spotify(_) => SourceTab::Spotify,
                QueueSource::YouTube(_) => SourceTab::YouTube,
                QueueSource::Subsonic(_) => SourceTab::Subsonic,
                _ => return None,
            }
        };
        match tab {
            SourceTab::Spotify => Some("Spotify"),
            SourceTab::YouTube => Some("YouTube Music"),
            SourceTab::Subsonic => Some("Music server"),
            SourceTab::Local | SourceTab::SoundCloud => None,
        }
    }

    /// The song's files: every saved copy of a SoundCloud song (Likes,
    /// playlists), otherwise the one file.
    fn song_files(&self, song: &Song) -> Vec<(TrackId, PathBuf)> {
        let key = song.key();
        let picked = match song {
            Song::Local(track) => Some(&**track),
            Song::SoundCloud(_) => None,
        };
        let mut seen = HashSet::new();
        self.tracks_by_id
            .values()
            .chain(self.local.external_tracks.values())
            .chain(picked)
            .filter(|track| song_key(track) == key)
            .filter_map(|track| match &track.source {
                TrackSource::Local(path) if seen.insert(path.clone()) => {
                    Some((track.id, path.clone()))
                }
                _ => None,
            })
            .collect()
    }

    fn open_sc_playlist(&self) -> Option<(String, String)> {
        if self.active_tab != SourceTab::SoundCloud
            || self.view_mode != PlayerView::Split
            || self.sc.section != ScSection::Playlists
        {
            return None;
        }
        let (id, title, _) = self.sc.open_playlist.as_ref()?;
        Some((id.clone(), title.clone()))
    }

    /// `Delete`: the files go to the trash. `Ctrl+Delete` (`account`): the
    /// song also leaves the SoundCloud likes and playlists.
    pub fn delete_song(&mut self, account: bool) {
        let Some(song) = self.picked_song() else {
            self.set_status(match self.picked_service() {
                Some(name) => {
                    format!("{name} songs are only played here: remove them in the {name} app")
                }
                None => "Select a song to delete".into(),
            });
            return;
        };
        let title = short(song.title());
        let sc_id = song.sc_id();
        let files = self.song_files(&song);
        let lists = Lists {
            open: self.open_sc_playlist(),
            folders: files
                .iter()
                .filter_map(|(_, path)| playlist_folder(path))
                .collect(),
        };
        let mut gone = HashSet::new();
        let mut error = None;
        for (id, path) in &files {
            match discard(path) {
                Ok(()) => {
                    if path.components().any(|part| part.as_os_str() == SC_FOLDER) {
                        drop_from_lists(path);
                    }
                    gone.insert(*id);
                }
                Err(reason) => error = Some(reason),
            }
        }
        if (!gone.is_empty() || account)
            && let Err(reason) = self.marks.delete(&song.key(), sc_id.as_deref())
        {
            error = Some(reason.to_string());
        }
        self.forget_files(&gone);

        let status = match (&error, gone.len()) {
            (Some(reason), _) => format!("Could not delete '{title}': {reason}"),
            (None, 0) if account => format!("'{title}': no copy on this computer"),
            (None, 0) => format!(
                "'{title}' is not saved on this computer (ctrl+del removes it from SoundCloud)"
            ),
            (None, 1) => format!("'{title}' moved to the trash"),
            (None, count) => format!("'{title}': {count} copies moved to the trash"),
        };
        if !account {
            self.set_status(status);
            return;
        }
        let Some(id) = sc_id else {
            self.set_status(format!("{status}; it is not a SoundCloud song"));
            return;
        };
        self.set_status(format!("{status}; removing it from SoundCloud…"));
        self.edit_sc_song(id, &song, lists, SongEdit::Remove);
    }

    /// Takes deleted files out of the lists and the queue.
    fn forget_files(&mut self, gone: &HashSet<TrackId>) {
        if gone.is_empty() {
            return;
        }
        let is_gone = |entry: &crate::core::queue::QueueEntry| {
            gone.contains(&entry.track_id) && !matches!(entry.source, QueueSource::SoundCloud(_))
        };
        // A deleted song stops playing, if there is another one to go on with.
        if self.snapshot.state == TransportState::Playing
            && self.queue.current().is_some_and(is_gone)
            && self
                .queue
                .next(self.config.repeat, false)
                .and_then(|next| self.queue.entry(next))
                .is_some_and(|next| !is_gone(next))
        {
            self.next_track();
        }
        self.revoke_prime();
        self.queue.forget(is_gone);
        self.reset_queue_requests();

        for id in gone {
            self.tracks_by_id.remove(id);
            self.local.external_tracks.remove(id);
            self.local.recent_downloads.remove(id);
        }
        // The scan writes the cache itself when it ends.
        if !self.scanning && let Some(path) = &self.local.cache_path {
            crate::core::library::save_cache_at(path, self.tracks_by_id.values().cloned());
        }
        // The cursor stays on its song, which is the one that plays now if that
        // was the one deleted, or on the row that takes the place of its own.
        self.reindex_library();
    }

    /// `u`: the song goes to the top of the local lists and of its SoundCloud
    /// list. On a song that is first here already: back to its own place.
    pub fn song_to_top(&mut self) {
        let Some(song) = self.picked_song() else {
            self.set_status(match self.picked_service() {
                Some(name) => format!("{name} lists keep the order they have at {name}"),
                None => "Select a song to move to the top".into(),
            });
            return;
        };
        let (title, key) = (short(song.title()), song.key());
        let from_local = matches!(song, Song::Local(_));
        // Search results have no order of their own to change.
        let searching = !from_local
            && self.view_mode == PlayerView::Split
            && self.sc.section == ScSection::Search;
        if !searching && self.marks.is_first(&key) {
            let result = self.marks.unpin(&key);
            self.after_move(result, format!("'{title}' is back in its place"));
            if !from_local {
                self.sc_refresh();
            }
            return;
        }
        if !searching || !self.song_files(&song).is_empty() {
            let result = self.marks.put_first(&key);
            self.after_move(result, format!("'{title}' moved to the top"));
        }
        let mut lists = Lists::default();
        if let Song::Local(track) = &song {
            let TrackSource::Local(path) = &track.source else {
                return;
            };
            match playlist_folder(path) {
                Some(folder) => lists.folders.push(folder),
                None if in_likes(path) => {}
                // A song that was only played or is not from SoundCloud.
                None => return,
            }
        } else {
            lists.open = self.open_sc_playlist();
        }
        let Some(id) = song.sc_id() else {
            return;
        };
        if !from_local {
            let _ = self.marks.restore(&id);
        }
        self.set_status(format!("'{title}': moving it to the top on SoundCloud…"));
        self.edit_sc_song(id, &song, lists, SongEdit::Top { add: !from_local });
    }

    fn after_move(&mut self, result: std::io::Result<()>, done: String) {
        match result {
            Ok(()) => self.set_status(done),
            Err(error) => self.set_status(format!("Could not save the order: {error}")),
        }
        // The cursor stays where it was, for the next song.
        let selected = self.selected_idx;
        self.rebuild_library_view();
        self.selected_idx = selected;
        self.order_sc_lists();
    }

    /// Songs moved to the top come first in the likes and playlists shown
    /// here, also when SoundCloud did not take the new order.
    pub(super) fn order_sc_lists(&mut self) {
        if !self.marks.has_top() {
            return;
        }
        let rank = |track: &ScTrackItem| {
            self.marks
                .rank(&sc_key(&track.number()))
                .unwrap_or(usize::MAX)
        };
        self.sc.likes_tracks.sort_by_cached_key(rank);
        if let Some((_, _, tracks)) = &mut self.sc.open_playlist {
            tracks.sort_by_cached_key(rank);
        }
        self.hitboxes.invalidate();
    }

    fn edit_sc_song(&mut self, id: String, song: &Song, lists: Lists, edit: SongEdit) {
        self.ensure_sc_session();
        let _ = self.sc_req_tx.send(ScRequest::EditSong {
            id,
            title: short(song.title()),
            item: match song {
                Song::SoundCloud(item) => Some(item.clone()),
                Song::Local(_) => None,
            },
            lists,
            edit,
        });
    }

    pub(super) fn song_edited(
        &mut self,
        id: String,
        title: String,
        item: Option<ScTrackItem>,
        edit: SongEdit,
        places: Vec<Place>,
        result: Result<String, String>,
    ) {
        let change = |tracks: &mut Vec<ScTrackItem>| {
            let at = tracks.iter().position(|track| track.number() == id);
            let known = at.map(|at| tracks.remove(at)).or_else(|| item.clone());
            match (edit, known) {
                (SongEdit::Remove, _) => true,
                (SongEdit::Top { .. }, Some(track)) => {
                    tracks.insert(0, track);
                    true
                }
                (SongEdit::Top { .. }, None) => false,
            }
        };
        let selected = self.sc.selected_song();
        for place in &places {
            match place {
                Place::Likes if self.sc.likes_loaded => {
                    // A liked song that is not in the loaded part of the list.
                    self.sc.likes_loaded = change(&mut self.sc.likes_tracks);
                }
                Place::Likes => {}
                Place::Playlist(list) => {
                    if let Some((open, _, tracks)) = &mut self.sc.open_playlist
                        && open == list
                    {
                        change(tracks);
                    }
                    if edit == SongEdit::Remove
                        && let Some(playlist) =
                            self.sc.playlists.iter_mut().find(|entry| entry.id == *list)
                    {
                        playlist.track_count = playlist.track_count.saturating_sub(1);
                    }
                }
            }
        }
        self.sc.select_song(selected);
        self.hitboxes.invalidate();
        let on_top_here = matches!(edit, SongEdit::Top { .. })
            && self.marks.rank(&sc_key(&id)).is_some();
        self.set_status(match result {
            Ok(text) => format!("'{title}': {text}"),
            Err(error) if on_top_here => format!("'{title}' is on top only here: {error}"),
            Err(error) => format!("SoundCloud, '{title}': {error}"),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::library::tests::TestLibrary;
    use crate::core::types::{SortDir, SortField};
    use crossbeam_channel::Receiver;

    fn app(fixture: &TestLibrary, files: &[&str]) -> (App, Receiver<ScRequest>) {
        let mut config = AppConfig::default();
        config.active_tab = SourceTab::Local;
        config.sort_field = SortField::Title;
        config.sort_dir = SortDir::Asc;
        config.shuffle = false;
        let (mut app, _, _) = App::for_test(config);
        let (tx, rx) = crossbeam_channel::unbounded();
        app.sc_req_tx = tx;
        app.view_mode = PlayerView::Split;
        app.roots = vec![fixture.0.clone()];
        for (index, file) in files.iter().enumerate() {
            let mut track = fixture.track(file);
            track.title = file.rsplit('/').next().unwrap().to_owned();
            // copies are told apart by the library through their size
            track.file_size += index as u64;
            app.tracks_by_id.insert(track.id, track);
        }
        app.reindex_library();
        app.show_all_tracks();
        (app, rx)
    }

    fn titles(app: &App) -> Vec<String> {
        app.local_rows
            .iter()
            .filter_map(|row| Some(app.local_track(row.track?)?.title.clone()))
            .collect()
    }

    #[test]
    fn u_moves_a_song_up_and_back_whatever_the_sort() {
        let fixture = TestLibrary::new();
        let (mut app, requests) = app(&fixture, &["a.mp3", "b.mp3", "c.mp3"]);
        app.selected_idx = 2;
        app.song_to_top();
        assert_eq!(titles(&app), ["c.mp3", "a.mp3", "b.mp3"]);
        assert_eq!(app.selected_idx, 2, "the cursor stays for the next song");
        app.song_to_top();
        assert_eq!(titles(&app), ["b.mp3", "c.mp3", "a.mp3"]);
        app.cycle_sort(true);
        assert_eq!(titles(&app)[..2], ["b.mp3", "c.mp3"]);
        app.cycle_sort(true);
        app.selected_idx = 0;
        app.song_to_top();
        assert_eq!(titles(&app), ["c.mp3", "a.mp3", "b.mp3"]);
        assert!(requests.try_recv().is_err(), "not SoundCloud songs");
    }

    #[test]
    fn delete_takes_every_copy_and_the_queue_entry_but_not_the_account() {
        let fixture = TestLibrary::new();
        let files = [
            "SoundCloud/Likes/x [sc-7].mp3",
            "SoundCloud/Playlists/Mix/x [sc-7].mp3",
            "y.mp3",
        ];
        let (mut app, requests) = app(&fixture, &files);
        let order = app.visible_ids.clone();
        let last = titles(&app).iter().position(|t| t == "y.mp3").unwrap();
        app.start_local_queue(order, Some(last));
        app.selected_idx = titles(&app).iter().position(|t| t != "y.mp3").unwrap();
        app.delete_song(false);
        assert_eq!(titles(&app), ["y.mp3"]);
        assert!(!fixture.0.join(files[0]).exists() && !fixture.0.join(files[1]).exists());
        assert!(fixture.0.join(files[2]).exists());
        assert_eq!(app.queue.track_ids().len(), 1);
        assert_eq!(app.queue.position(), Some(0));
        assert!(app.marks.is_deleted("7"));
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn ctrl_delete_asks_for_the_likes_and_the_playlists_it_was_saved_from() {
        let fixture = TestLibrary::new();
        let (mut app, requests) = app(&fixture, &["SoundCloud/Playlists/Mix/x [sc-7].mp3"]);
        app.delete_song(true);
        assert!(app.local_rows.is_empty());
        assert!(matches!(requests.try_recv(), Ok(ScRequest::LoadSession)));
        let Ok(ScRequest::EditSong { id, lists, edit, .. }) = requests.try_recv() else {
            panic!("no request")
        };
        assert_eq!((id.as_str(), edit), ("7", SongEdit::Remove));
        assert_eq!(lists.folders, ["Mix"]);
    }

    #[test]
    fn u_orders_the_soundcloud_lists_shown_here_too() {
        let fixture = TestLibrary::new();
        let (mut app, requests) = app(&fixture, &[]);
        app.active_tab = SourceTab::SoundCloud;
        app.view_mode = PlayerView::Split;
        app.sc.section = ScSection::Likes;
        app.sc.likes_loaded = true;
        app.sc.likes_tracks = ["1", "2", "3"]
            .map(|id| ScTrackItem {
                id: id.into(),
                title: id.into(),
                artist: String::new(),
                duration_ms: None,
                artwork_url: None,
                permalink_url: None,
                locked: false,
            })
            .into();
        app.sc.selected = 2;
        app.song_to_top();
        let ids: Vec<_> = app.sc.likes_tracks.iter().map(|t| &*t.id).collect();
        assert_eq!(ids, ["3", "1", "2"]);
        assert!(matches!(requests.try_recv(), Ok(ScRequest::LoadSession)));
        assert!(matches!(
            requests.try_recv(),
            Ok(ScRequest::EditSong { edit: SongEdit::Top { add: true }, .. })
        ));
        let error = Err("refused".into());
        app.song_edited("3".into(), "3".into(), None, SongEdit::Top { add: true }, vec![], error);
        assert_eq!(app.status_msg.as_ref().unwrap().0, "'3' is on top only here: refused");
        app.sc.selected = 0;
        app.song_to_top();
        assert!(!app.marks.has_top(), "again: back in its place");
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn answers_from_soundcloud_change_the_lists_shown() {
        let fixture = TestLibrary::new();
        let (mut app, _) = app(&fixture, &[]);
        let item = |id: &str| ScTrackItem {
            id: id.into(),
            title: id.into(),
            artist: String::new(),
            duration_ms: None,
            artwork_url: None,
            permalink_url: None,
            locked: false,
        };
        app.sc.likes_loaded = true;
        app.sc.likes_tracks = vec![item("1"), item("2"), item("3")];
        let ids = |app: &App| {
            app.sc.likes_tracks.iter().map(|t| t.id.clone()).collect::<Vec<_>>()
        };
        let top = SongEdit::Top { add: true };
        app.song_edited("3".into(), "3".into(), None, top, vec![Place::Likes], Ok("".into()));
        assert_eq!(ids(&app), ["3", "1", "2"]);
        let new = Some(item("9"));
        app.song_edited("9".into(), "9".into(), new, top, vec![Place::Likes], Ok("".into()));
        assert_eq!(ids(&app), ["9", "3", "1", "2"]);
        let remove = SongEdit::Remove;
        app.song_edited("1".into(), "1".into(), None, remove, vec![Place::Likes], Ok("".into()));
        assert_eq!(ids(&app), ["9", "3", "2"]);
        app.song_edited("2".into(), "2".into(), None, remove, vec![], Err("offline".into()));
        assert_eq!(ids(&app), ["9", "3", "2"], "nothing changed there, nothing here");
    }

    fn sc_item(id: &str) -> ScTrackItem {
        ScTrackItem {
            id: id.into(),
            title: id.into(),
            artist: String::new(),
            duration_ms: None,
            artwork_url: None,
            permalink_url: None,
            locked: false,
        }
    }

    fn selected_track(app: &App) -> Option<TrackId> {
        app.local_rows.get(app.selected_idx)?.track
    }

    #[test]
    fn after_deleting_the_playing_song_the_cursor_is_on_the_next_one() {
        // shuffled: the next song is anywhere in the list
        let names: Vec<String> = (0..30).map(|n| format!("{n:02}.mp3")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let fixture = TestLibrary::new();
        let (mut app, _requests) = app(&fixture, &names);
        app.config.shuffle = true;
        app.start_local_queue(app.visible_ids.clone(), Some(10));
        for _ in 0..20 {
            app.snapshot.state = TransportState::Playing;
            let playing = app.queue.current().unwrap().track_id;
            assert_eq!(selected_track(&app), Some(playing));
            app.delete_song(false);
            assert!(app.local_track(playing).is_none(), "the playing one is gone");
            assert_eq!(selected_track(&app), Some(app.queue.current().unwrap().track_id));
        }
    }

    #[test]
    fn deleting_another_song_leaves_the_cursor_in_its_place() {
        let fixture = TestLibrary::new();
        let (mut app, _requests) = app(&fixture, &["a.mp3", "b.mp3", "c.mp3", "d.mp3"]);
        app.start_local_queue(app.visible_ids.clone(), Some(0));
        app.snapshot.state = TransportState::Playing;
        app.selected_idx = 2;
        app.delete_song(false);
        assert_eq!(titles(&app), ["a.mp3", "b.mp3", "d.mp3"]);
        assert_eq!(app.selected_idx, 2);
    }

    #[test]
    fn the_cursor_finds_the_copy_that_is_in_the_list() {
        let fixture = TestLibrary::new();
        let files = [
            "SoundCloud/Likes/x [sc-7].mp3",
            "SoundCloud/Playlists/Mix/x [sc-7].mp3",
            "a.mp3",
        ];
        let (mut app, _requests) = app(&fixture, &files);
        let size = app.tracks_by_id.values().map(|track| track.file_size).min().unwrap();
        for track in app.tracks_by_id.values_mut() {
            track.file_size = size; // the same file twice is listed once
        }
        app.reindex_library();
        let shown = app.visible_ids.clone();
        let other = *app.tracks_by_id.iter()
            .find(|(id, track)| !shown.contains(id) && track.title.starts_with('x'))
            .expect("one copy is left out of the list").0;
        let a = shown.iter().position(|id| app.local_track(*id).unwrap().title == "a.mp3");
        app.selected_idx = a.unwrap();
        app.start_local_queue(vec![other], Some(0));
        let picked = app.local_track(selected_track(&app).unwrap()).unwrap();
        assert_eq!(picked.title, "x [sc-7].mp3");
    }

    #[test]
    fn the_cursor_follows_the_songs_of_soundcloud_too() {
        let fixture = TestLibrary::new();
        let (mut app, _requests) = app(&fixture, &[]);
        app.active_tab = SourceTab::SoundCloud;
        app.sc.section = ScSection::Likes;
        app.sc.likes_loaded = true;
        app.sc.likes_tracks = ["1", "2", "3", "4"].map(sc_item).into();
        app.sc.selected = 1;
        app.sc_activate();
        app.next_track();
        assert_eq!(app.sc.selected, 2);
        // a song above it goes: still the same one
        let remove = SongEdit::Remove;
        app.song_edited("1".into(), "1".into(), None, remove, vec![Place::Likes], Ok("".into()));
        assert_eq!(app.sc.likes_tracks[app.sc.selected].id, "3");
        // the selected one goes: the one that takes its place
        app.song_edited("3".into(), "3".into(), None, remove, vec![Place::Likes], Ok("".into()));
        assert_eq!(app.sc.likes_tracks[app.sc.selected].id, "4");
    }
}
