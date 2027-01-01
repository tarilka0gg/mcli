//! `a`: the song under the cursor, in whatever list, plays after the current one.

use super::App;
use super::playlists::Screen;
use super::songs::short;
use super::spotify::Shown;
use super::youtube::YtShown;
use crate::core::marks::{sc_key, song_key};
use crate::core::queue::{PlayNext, QueueEntry, QueueSource};
use crate::core::types::{PlayerView, RepeatMode, SourceTab, TrackId};

impl App {
    /// The same for every copy of a song.
    pub(super) fn queue_key(&self, entry: &QueueEntry) -> String {
        self.source_key(entry.track_id, &entry.source)
    }

    fn source_key(&self, id: TrackId, source: &QueueSource) -> String {
        let local = match source {
            QueueSource::SoundCloud(item) => return sc_key(&item.number()),
            QueueSource::Spotify(song) => return song.uri(),
            QueueSource::YouTube(song) => return format!("youtube:{}", song.id),
            QueueSource::Subsonic(song) => return format!("subsonic:{}:{}", song.server, song.id),
            QueueSource::Local => self.local_track(id),
            QueueSource::ImportedLocal(track) => Some(&**track),
        };
        local.map_or_else(|| id.to_string(), song_key)
    }

    fn song_under_cursor(&self) -> Option<(TrackId, QueueSource)> {
        if self.view_mode != PlayerView::Split {
            return None;
        }
        match self.active_tab {
            SourceTab::Local => {
                let id = self.local_rows.get(self.selected_idx)?.track?;
                Some((id, QueueSource::Local))
            }
            SourceTab::SoundCloud => {
                let song = self.sc.current_tracks()?.get(self.sc.selected)?;
                Some((song.track_id(), QueueSource::SoundCloud(song.clone())))
            }
            SourceTab::Spotify => match self.spotify.shown() {
                Shown::Songs(list) => {
                    let song = list.items.get(self.spotify.selected)?;
                    Some((song.track_id(), QueueSource::Spotify(song.clone())))
                }
                Shown::Playlists(_) => None,
            },
            SourceTab::YouTube => match self.yt.shown() {
                YtShown::Songs(list) => {
                    let song = list.items.get(self.yt.selected)?;
                    Some((song.track_id(), QueueSource::YouTube(song.clone())))
                }
                YtShown::Playlists(_) => None,
            },
            SourceTab::Subsonic => {
                let song = self.sub.song_under_cursor()?;
                Some((song.track_id(), QueueSource::Subsonic(song.clone())))
            }
        }
    }

    pub fn play_selected_next(&mut self) {
        let message = match self.song_under_cursor() {
            Some((id, source)) => self.play_next(id, source),
            None if self.view_mode != PlayerView::Split => {
                "Select a song in a list to play it next (Tab shows the list)".into()
            }
            None => "Select a song to play it next".into(),
        };
        self.set_status(message);
    }

    /// The same in the window with the imported playlists.
    pub fn play_imported_next(&mut self) {
        let Some(Screen::Details(index)) = self.playlists.screen else {
            return;
        };
        let song = self
            .playlists
            .store
            .playlists
            .get(index)
            .and_then(|playlist| self.imported_song(playlist.entries.get(self.playlists.entry)?));
        self.playlists.message = Some(match song {
            Some((id, source)) => self.play_next(id, source),
            None => "No playable audio for the selected entry".into(),
        });
    }

    /// Songs chosen one after another play in that order. One that is queued
    /// already is moved, not played twice. Says what was done.
    fn play_next(&mut self, id: TrackId, source: QueueSource) -> String {
        let title = match &source {
            QueueSource::SoundCloud(song) => &song.title,
            QueueSource::Spotify(song) => &song.title,
            QueueSource::YouTube(song) => &song.title,
            QueueSource::Subsonic(song) => &song.title,
            QueueSource::ImportedLocal(track) => &track.title,
            QueueSource::Local => match self.local_track(id) {
                Some(track) => &track.title,
                None => return "This file is missing".into(),
            },
        };
        let title = short(title);
        // The song may end just now, and the next one be the one after which it goes.
        self.revoke_prime();
        if self.queue.current().is_none() {
            self.start_queue(vec![(id, source)], Some(0));
            return format!("'{title}' plays now: nothing else did");
        }
        let key = self.source_key(id, &source);
        let mut queue = std::mem::take(&mut self.queue);
        let done = queue.play_next(id, source, |entry| self.queue_key(entry) == key);
        self.queue = queue;
        self.hitboxes.invalidate();
        let silent = self.song_now().is_none();
        if silent && let Some(place) = self.queue.position() {
            let place = place + usize::from(done != PlayNext::Playing);
            self.advance_to(place);
            return format!("'{title}' plays now: nothing else did");
        }
        self.reset_queue_requests();
        match done {
            PlayNext::Playing => format!("'{title}' is the song that plays"),
            _ if self.config.repeat == RepeatMode::One => {
                format!("'{title}' plays next, once this song no longer repeats")
            }
            PlayNext::After(0) => format!("'{title}' plays next"),
            PlayNext::After(1) => format!("'{title}' plays next, after 1 other you chose"),
            PlayNext::After(others) => {
                format!("'{title}' plays next, after {others} others you chose")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::library::tests::TestLibrary;
    use crate::core::sc::model::{ScSection, ScTrackItem};
    use crate::app::spotify::SpList;
    use crate::core::spotify::model::SpTrack;
    use crate::core::types::{AudioCommand, TransportState};
    use crate::core::yt::model::YtTrack;
    use crate::ui::input::handle_event;
    use crossbeam_channel::Receiver;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    fn press(app: &mut App, code: KeyCode) {
        handle_event(app, Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    /// Eight songs in the list, none plays.
    fn player(shuffle: bool) -> (App, Receiver<AudioCommand>, TestLibrary) {
        let fixture = TestLibrary::new();
        let mut config = AppConfig::default();
        config.shuffle = shuffle;
        config.active_tab = SourceTab::Local;
        let (mut app, audio, _) = App::for_test(config);
        app.view_mode = PlayerView::Split;
        for n in 1..=8 {
            let mut track = fixture.track(&format!("{n}.mp3"));
            track.title = format!("{n}");
            track.file_size = 100 + n;
            app.tracks_by_id.insert(track.id, track);
        }
        app.reindex_library();
        (app, audio, fixture)
    }

    fn put_cursor(app: &mut App, title: &str) {
        let at = app.local_rows.iter().position(|row| {
            row.track.is_some_and(|id| app.local_track(id).unwrap().title == title)
        });
        app.selected_idx = at.unwrap();
    }

    fn titles(app: &App) -> Vec<String> {
        let entries = app.queue.entries().iter();
        entries.map(|entry| app.queued_label(entry).title.to_owned()).collect()
    }

    fn opened(audio: &Receiver<AudioCommand>) -> Option<TrackId> {
        let opened = audio.try_iter().filter_map(|command| match command {
            AudioCommand::Open { playable, .. } => Some(playable.track_id),
            _ => None,
        });
        opened.last()
    }

    fn status(app: &App) -> &str {
        &app.status_msg.as_ref().unwrap().0
    }

    #[test]
    fn songs_chosen_in_a_list_play_next_in_that_order() {
        let (mut app, audio, _fixture) = player(false);
        put_cursor(&mut app, "3");
        press(&mut app, KeyCode::Enter);
        for (key, title) in [('a', "7"), ('A', "1"), ('ф', "5")] {
            put_cursor(&mut app, title);
            press(&mut app, KeyCode::Char(key));
        }
        assert_eq!(status(&app), "'5' plays next, after 2 others you chose");
        assert_eq!(titles(&app), ["2", "3", "7", "1", "5", "4", "6", "8"]);
        // shuffle leaves them where they are, on and off
        for _ in 0..10 {
            press(&mut app, KeyCode::Char('x'));
            let order = titles(&app);
            let now = app.queue.position().unwrap();
            assert_eq!(order[now..now + 4], ["3", "7", "1", "5"]);
            assert_eq!(order.len(), 8);
        }
        assert_eq!(titles(&app)[4..], ["5", "4", "6", "8"], "then the list goes on");
        // one of them plays: another comes after those still to come
        press(&mut app, KeyCode::Char('n'));
        put_cursor(&mut app, "8");
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(titles(&app)[2..], ["7", "1", "5", "8", "4", "6"]);
        // the last one once more is the first again
        opened(&audio);
        put_cursor(&mut app, "7");
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(status(&app), "'7' is the song that plays");
        assert_eq!(app.queue.entries().len(), 8);
        assert_eq!(opened(&audio), None, "the song goes on");
    }

    #[test]
    fn songs_of_every_service_join_the_queue_once() {
        let (mut app, _audio, _fixture) = player(false);
        put_cursor(&mut app, "2");
        press(&mut app, KeyCode::Enter);
        app.sc.section = ScSection::Search;
        app.sc.search_tracks = vec![ScTrackItem {
            id: "7".into(),
            title: "cloud".into(),
            artist: String::new(),
            duration_ms: None,
            artwork_url: None,
            permalink_url: None,
            locked: false,
        }];
        let spot = SpTrack {
            id: "sp".into(),
            title: "spot".into(),
            artist: String::new(),
            album: String::new(),
            duration_ms: None,
            cover_url: None,
        };
        app.spotify.section = ScSection::Search;
        app.spotify.found = SpList::of(vec![spot]);
        let tube = serde_json::json!({"id": "yt", "title": "tube", "artist": ""});
        app.yt.section = ScSection::Search;
        app.yt.found = SpList::of(vec![serde_json::from_value::<YtTrack>(tube).unwrap()]);
        for tab in [SourceTab::SoundCloud, SourceTab::Spotify, SourceTab::YouTube] {
            app.active_tab = tab;
            for _ in 0..2 {
                app.play_selected_next();
            }
        }
        assert_eq!(titles(&app)[..6], ["1", "2", "cloud", "spot", "tube", "3"]);
        assert_eq!(app.queue.entries().len(), 11);
        // the list's own order comes back around them
        app.toggle_shuffle();
        app.toggle_shuffle();
        assert_eq!(titles(&app)[..6], ["1", "2", "cloud", "spot", "tube", "3"]);
    }

    #[test]
    fn a_song_of_an_imported_playlist_plays_next() {
        use crate::core::types::TrackSource;
        let (mut app, _audio, _fixture) = player(false);
        put_cursor(&mut app, "1");
        press(&mut app, KeyCode::Enter);
        let six = app.tracks_by_id.values().find(|track| track.title == "6");
        let TrackSource::Local(path) = &six.unwrap().source else {
            panic!("a file");
        };
        let playlist = serde_json::json!({"name": "list", "entries": [
            {"original": {}, "resolution": {"Missed": "gone"}},
            {"original": {}, "resolution": {"Local": path}},
        ]});
        let playlist = serde_json::from_value(playlist).unwrap();
        app.playlists.store.playlists.push(playlist);
        app.playlists.screen = Some(Screen::Details(0));
        press(&mut app, KeyCode::Char('a'));
        let message = |app: &App| app.playlists.message.clone().unwrap();
        assert_eq!(message(&app), "No playable audio for the selected entry");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(message(&app), "'6' plays next");
        assert_eq!(titles(&app), ["1", "6", "2", "3", "4", "5", "7", "8"]);
        assert!(app.playlists.screen.is_some(), "for the next song");
    }

    #[test]
    fn with_no_music_the_song_plays_at_once() {
        let (mut app, audio, _fixture) = player(false);
        put_cursor(&mut app, "4");
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(titles(&app), ["4"]);
        assert_eq!(opened(&audio), app.local_rows[app.selected_idx].track);
        // the queue came to its end
        app.stop_from_media();
        assert_eq!(app.snapshot.state, TransportState::Stopped);
        put_cursor(&mut app, "6");
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(titles(&app), ["4", "6"]);
        assert_eq!(opened(&audio), app.local_rows[app.selected_idx].track);
        assert_eq!(app.queue.position(), Some(1));
    }

    #[test]
    fn without_a_song_under_the_cursor_nothing_changes() {
        let (mut app, audio, _fixture) = player(true);
        press(&mut app, KeyCode::Enter);
        opened(&audio);
        let order = titles(&app);
        app.view_mode = PlayerView::CoverOnly;
        press(&mut app, KeyCode::Char('a'));
        assert!(status(&app).contains("Tab shows the list"));
        app.view_mode = PlayerView::Split;
        app.local_rows.clear();
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(status(&app), "Select a song to play it next");
        assert_eq!(titles(&app), order);
        assert_eq!(opened(&audio), None);
    }
}
