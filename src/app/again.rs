//! What a player has, for the version that takes its place (see hot.rs), and
//! that version going on with it.
//!
//! Both may be of different versions: each piece stands for itself, and one
//! that cannot be read is left out.

use super::App;
use super::local::{LocalLocation, LocalView};
use super::spotify::SpList;
use super::transport::OpenIntent;
use crate::core::queue::QueueSource;
use crate::core::types::{PlayerView, SourceTab};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// The piece of this name, if it is there and still means the same.
fn piece<T: DeserializeOwned>(state: &Value, name: &str) -> Option<T> {
    T::deserialize(state.get(name)?).ok()
}

/// Puts the piece in its place, or leaves what is there.
fn put<T: DeserializeOwned>(place: &mut T, state: &Value, name: &str) {
    if let Some(value) = piece(state, name) {
        *place = value;
    }
}

fn kept<T: Serialize>(list: &SpList<T>) -> Value {
    json!(list.complete())
}

fn put_list<T: DeserializeOwned>(place: &mut SpList<T>, state: &Value, name: &str) {
    if let Some(Some(items)) = piece::<Option<Vec<T>>>(state, name) {
        *place = SpList::of(items);
    }
}

impl App {
    /// Why the player cannot be replaced at this moment.
    pub fn busy_with(&self) -> Option<&'static str> {
        if self.playlists.job.is_some() {
            Some("when the import is done")
        } else if self.savers.saving() {
            Some("when the song is saved")
        } else if self.show_folder_picker
            || self.sc.auth_dialog.is_some()
            || self.spotify.dialog.is_some()
            || self.yt.dialog.is_some()
            || self.sub.dialog.is_some()
            || self.playlists.screen.is_some()
            || self.lyrics_attachment.is_some()
        {
            Some("when this window is closed")
        } else {
            None
        }
    }

    pub fn state_for_next(&self) -> Value {
        let row = self.local_rows.get(self.selected_idx);
        json!({
            "queue": self.queue,
            "loop_from": self.loop_from,
            "tab": self.active_tab,
            "view": self.view_mode,
            "zen_hands": self.zen_hands,
            "searching": self.search_focused,
            "syncing": self.savers.syncing(),
            "local": {
                "roots": self.roots,
                "tracks": self.tracks_by_id.values().collect::<Vec<_>>(),
                "outside": self.local.external_tracks.values().collect::<Vec<_>>(),
                "downloads": self.local.recent_downloads,
                "folders": self.local.folders(),
                "place": self.local.place(),
                "track": row.and_then(|row| row.track),
                "row": self.selected_idx,
                "scroll": self.list_scroll,
            },
            "soundcloud": {
                "account": self.sc.account,
                "section": self.sc.section,
                "search": self.sc.search.as_str(),
                "found": self.sc.search_tracks,
                "likes": self.sc.likes_loaded.then_some(&self.sc.likes_tracks),
                "playlists": self.sc.playlists_loaded.then_some(&self.sc.playlists),
                "open": (!self.sc.playlist_tracks_busy).then_some(&self.sc.open_playlist),
                "row": self.sc.selected,
                "scroll": self.sc.scroll,
            },
            "spotify": {
                "section": self.spotify.section,
                "search": self.spotify.search.as_str(),
                "found": kept(&self.spotify.found),
                "likes": kept(&self.spotify.likes),
                "playlists": kept(&self.spotify.playlists),
                "open": self.spotify.open.as_ref().map(|(list, songs)| (list, songs.complete())),
                "row": self.spotify.selected,
                "scroll": self.spotify.scroll,
            },
            "youtube": {
                "section": self.yt.section,
                "search": self.yt.search.as_str(),
                "found": kept(&self.yt.found),
                "likes": kept(&self.yt.likes),
                "playlists": kept(&self.yt.playlists),
                "open": self.yt.open.as_ref().map(|(list, songs)| (list, songs.complete())),
                "row": self.yt.selected,
                "scroll": self.yt.scroll,
            },
            "subsonic": {
                "section": self.sub.section,
                "search": self.sub.search.as_str(),
                "places": self.sub.places(),
                "listening": self.sub.listening,
            },
        })
    }

    /// Where the song is now: asked for last, right before the sound stops.
    pub fn song_for_next(&mut self) -> Value {
        self.snapshot = self.player_snapshot();
        self.follow_song();
        json!(self.song_now())
    }

    /// The song first, for the shortest silence, then the rest.
    pub(super) fn go_on_with(&mut self, state: &Value) {
        let local = &state["local"];
        for track in piece::<Vec<crate::core::types::TrackMeta>>(local, "tracks")
            .into_iter()
            .flatten()
        {
            self.tracks_by_id.insert(track.id, track);
        }
        for track in piece::<Vec<crate::core::types::TrackMeta>>(local, "outside")
            .into_iter()
            .flatten()
        {
            self.local.external_tracks.insert(track.id, track);
        }
        put(&mut self.local.recent_downloads, local, "downloads");
        put(&mut self.loop_from, state, "loop_from");
        put(&mut self.queue, state, "queue");
        put(&mut self.sc.account, &state["soundcloud"], "account");
        self.set_player_revision(self.queue.revision);
        if let Some(Some((position_ms, paused))) = piece::<Option<(u64, bool)>>(state, "song") {
            if matches!(
                self.queue.current().map(|entry| &entry.source),
                Some(QueueSource::SoundCloud(_))
            ) {
                self.ensure_sc_session();
            }
            self.open_current_with(OpenIntent {
                autoplay: !paused,
                resume_ms: Some(position_ms),
            });
        }

        if let Some(tab) = piece::<SourceTab>(state, "tab").filter(|tab| self.tabs().contains(tab))
        {
            self.active_tab = tab;
        }
        if let Some(view) = piece::<PlayerView>(state, "view") {
            self.view_mode = view;
        }
        put(&mut self.zen_hands, state, "zen_hands");
        put(&mut self.search_focused, state, "searching");

        self.go_on_with_library(local);
        self.go_on_with_soundcloud(&state["soundcloud"]);
        let from = &state["spotify"];
        put(&mut self.spotify.section, from, "section");
        self.spotify
            .search
            .set(&piece::<String>(from, "search").unwrap_or_default());
        put_list(&mut self.spotify.found, from, "found");
        put_list(&mut self.spotify.likes, from, "likes");
        put_list(&mut self.spotify.playlists, from, "playlists");
        if let Some(Some((list, Some(songs)))) = piece::<Option<(_, Option<Vec<_>>)>>(from, "open")
        {
            self.spotify.open = Some((list, SpList::of(songs)));
        }
        put(&mut self.spotify.selected, from, "row");
        put(&mut self.spotify.scroll, from, "scroll");
        self.spotify.selected = self
            .spotify
            .selected
            .min(self.spotify.visible_len().saturating_sub(1));
        let from = &state["youtube"];
        put(&mut self.yt.section, from, "section");
        self.yt
            .search
            .set(&piece::<String>(from, "search").unwrap_or_default());
        put_list(&mut self.yt.found, from, "found");
        put_list(&mut self.yt.likes, from, "likes");
        put_list(&mut self.yt.playlists, from, "playlists");
        if let Some(Some((list, Some(songs)))) = piece::<Option<(_, Option<Vec<_>>)>>(from, "open")
        {
            self.yt.open = Some((list, SpList::of(songs)));
        }
        put(&mut self.yt.selected, from, "row");
        put(&mut self.yt.scroll, from, "scroll");
        self.yt.selected = self
            .yt
            .selected
            .min(self.yt.visible_len().saturating_sub(1));

        let from = &state["subsonic"];
        put(&mut self.sub.section, from, "section");
        self.sub.search.set(&piece::<String>(from, "search").unwrap_or_default());
        if let Some(places) = piece(from, "places") {
            self.sub.go_to(places);
        }
        put(&mut self.sub.listening, from, "listening");

        if piece(state, "syncing") == Some(true) {
            self.sync_soundcloud();
        }
        self.set_status(format!("Now version {}", env!("CARGO_PKG_VERSION")));
    }

    fn go_on_with_library(&mut self, from: &Value) {
        let Some(roots) =
            piece::<Vec<std::path::PathBuf>>(from, "roots").filter(|roots| !roots.is_empty())
        else {
            return;
        };
        self.roots = roots;
        if let Some(folders) = piece(from, "folders") {
            self.local.set_folders(folders);
        }
        if let Some(place) =
            piece::<(LocalView, [String; 4], Vec<(LocalLocation, String)>)>(from, "place")
        {
            self.local.go_to(place);
        }
        // Lists what is here, and looks for what is new.
        self.start_library_scan();
        put(&mut self.selected_idx, from, "row");
        put(&mut self.list_scroll, from, "scroll");
        let track: Option<u64> = piece(from, "track").flatten();
        let found = |app: &App| {
            track.and_then(|id| app.local_rows.iter().position(|row| row.track == Some(id)))
        };
        self.selected_idx = found(self)
            .unwrap_or(self.selected_idx)
            .min(self.local_rows.len().saturating_sub(1));
    }

    fn go_on_with_soundcloud(&mut self, from: &Value) {
        put(&mut self.sc.section, from, "section");
        self.sc
            .search
            .set(&piece::<String>(from, "search").unwrap_or_default());
        put(&mut self.sc.search_tracks, from, "found");
        if let Some(Some(likes)) = piece(from, "likes") {
            self.sc.likes_tracks = likes;
            self.sc.likes_loaded = true;
        }
        if let Some(Some(playlists)) = piece(from, "playlists") {
            self.sc.playlists = playlists;
            self.sc.playlists_loaded = true;
        }
        if let Some(Some(open)) = piece(from, "open") {
            self.sc.open_playlist = open;
        }
        put(&mut self.sc.selected, from, "row");
        put(&mut self.sc.scroll, from, "scroll");
        self.sc.clamp_selection();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::library::tests::TestLibrary;
    use crate::core::sc::model::{ScSection, ScTrackItem};
    use crate::core::types::{AudioCommand, TransportState};

    fn songs(app: &App) -> Vec<Option<u64>> {
        app.local_rows.iter().map(|row| row.track).collect()
    }

    fn player() -> (App, crossbeam_channel::Receiver<AudioCommand>, TestLibrary) {
        let fixture = TestLibrary::new();
        let mut config = AppConfig::default();
        config.shuffle = true;
        config.active_tab = SourceTab::Local;
        let (mut app, commands, _) = App::for_test(config);
        app.view_mode = PlayerView::Split;
        app.roots = vec![fixture.0.clone()];
        for n in 0..12 {
            let mut track = fixture.track(&format!("Mix/{n:02}.mp3"));
            track.title = format!("{n:02}");
            track.file_size = 100 + n;
            app.tracks_by_id.insert(track.id, track);
        }
        app.local
            .set_folders(([fixture.0.join("Mix")].into(), Default::default()));
        app.reindex_library();
        app.switch_local_view(LocalView::Folders);
        app.local.go_to((
            LocalView::Folders,
            Default::default(),
            vec![(LocalLocation::Folder(fixture.0.join("Mix")), "0".into())],
        ));
        app.rebuild_library_view();
        (app, commands, fixture)
    }

    /// As the next program reads it.
    fn over(app: &mut App) -> Value {
        let mut state = app.state_for_next();
        state["song"] = app.song_for_next();
        serde_json::from_str(&state.to_string()).unwrap()
    }

    fn next(state: &Value) -> (App, crossbeam_channel::Receiver<AudioCommand>) {
        let mut config = AppConfig::default();
        config.shuffle = true;
        let (mut app, commands, _) = App::for_test(config);
        app.go_on_with(state);
        (app, commands)
    }

    #[test]
    fn the_next_version_goes_on_with_song_queue_and_place() {
        let (mut app, _commands, _fixture) = player();
        let listed = songs(&app);
        assert_eq!(
            listed.iter().flatten().count(),
            11,
            "the search in the folder: all with a 0"
        );
        app.start_local_queue(app.visible_ids.clone(), Some(3));
        app.next_track();
        app.next_track();
        app.open_current_with(OpenIntent {
            autoplay: false,
            resume_ms: Some(61_234),
        });
        app.selected_idx = 5;
        app.list_scroll = 2;
        app.sc.section = ScSection::Search;
        app.sc.search.set("phonk");
        app.sc.search_tracks = vec![ScTrackItem {
            id: "7".into(),
            title: "x".into(),
            artist: String::new(),
            duration_ms: None,
            artwork_url: None,
            permalink_url: None,
            locked: false,
        }];
        let tube = json!({"id": "yt", "title": "t", "artist": "", "duration_ms": 5000, "cover_url": "c"});
        app.yt.found = SpList::of(vec![serde_json::from_value(tube).unwrap()]);
        let state = over(&mut app);
        let (new, commands) = next(&state);
        let opened = commands.try_iter().find_map(|command| match command {
            AudioCommand::Open {
                playable,
                autoplay,
                resume_ms,
                ..
            } => Some((playable.track_id, autoplay, resume_ms)),
            _ => None,
        });
        let playing = app.queue.current().unwrap();
        assert_eq!(opened, Some((playing.track_id, false, Some(61_234))));
        assert_eq!(
            new.queue.track_ids(),
            app.queue.track_ids(),
            "the same random order"
        );
        assert_eq!(new.queue.position(), Some(2));
        assert_eq!(new.queue.current().unwrap().id, playing.id);
        assert_eq!(songs(&new).len(), listed.len());
        assert_eq!(new.local.depth(), 1);
        assert_eq!(new.local.search().as_str(), "0");
        assert_eq!(new.local_rows[new.selected_idx].track, listed[5]);
        assert_eq!(
            (new.active_tab, new.view_mode, new.list_scroll),
            (SourceTab::Local, PlayerView::Split, 2)
        );
        assert_eq!(
            (new.sc.search.as_str(), new.sc.search_tracks.len()),
            ("phonk", 1)
        );
        assert_eq!(new.yt.found.complete(), app.yt.found.complete());
        assert_eq!(new.yt.found.items[0].duration_ms, Some(5000));
        assert_eq!(new.tracks_by_id.len(), 12);
        // again before the first sound: nothing is lost
        let mut new = new;
        assert_eq!(over(&mut new)["song"], json!([61_234, true]));
    }

    #[test]
    fn a_stopped_player_stays_silent() {
        let (mut app, _commands, _fixture) = player();
        assert_eq!(app.snapshot.state, TransportState::Stopped);
        let (_, commands) = next(&over(&mut app));
        assert!(
            !commands
                .try_iter()
                .any(|command| matches!(command, AudioCommand::Open { .. }))
        );
    }

    #[test]
    fn what_the_next_version_does_not_know_is_left_out() {
        let (mut app, _commands, _fixture) = player();
        app.start_local_queue(app.visible_ids.clone(), Some(1));
        let mut state = over(&mut app);
        state["queue"] = json!({"entries": 5});
        state["new thing"] = json!([1]);
        state["local"]["place"] = json!("elsewhere");
        let (new, commands) = next(&state);
        assert!(new.queue.current().is_none());
        assert!(
            !commands
                .try_iter()
                .any(|command| matches!(command, AudioCommand::Open { .. }))
        );
        assert_eq!(new.tracks_by_id.len(), 12);
        next(&Value::Null);
    }
}
