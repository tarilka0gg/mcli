//! What plays next: the queue as a list to look at, jump in and change.

use super::App;
use super::transport::OpenIntent;
use crate::core::queue::{QueueEntryId, QueueSource, QueueEntry};

#[derive(Default)]
pub struct UpNext {
    pub open: bool,
    /// The song the cursor was put on. `None`: it is on the next one, and goes
    /// on with the music.
    picked: Option<QueueEntryId>,
}

/// Of a queued song, for its row.
pub struct Label<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    pub duration_ms: Option<u64>,
}

impl App {
    pub fn toggle_up_next(&mut self) {
        self.up_next = UpNext {
            open: !self.up_next.open,
            picked: None,
        };
        self.hitboxes.invalidate();
    }

    /// The place of the cursor in the queue.
    pub fn up_next_row(&self) -> usize {
        let last = self.queue.entries().len().saturating_sub(1);
        self.up_next
            .picked
            .and_then(|id| self.queue.place_of(id))
            .unwrap_or_else(|| self.queue.position().map_or(0, |now| now + 1).min(last))
    }

    pub fn move_up_next(&mut self, delta: isize) {
        let last = self.queue.entries().len().saturating_sub(1);
        self.pick_up_next(self.up_next_row().saturating_add_signed(delta).min(last));
    }

    fn pick_up_next(&mut self, row: usize) {
        self.up_next.picked = self.queue.entry(row).map(|entry| entry.id);
        self.hitboxes.invalidate();
    }

    fn picked_entry(&self) -> Option<QueueEntryId> {
        self.queue.entry(self.up_next_row()).map(|entry| entry.id)
    }

    /// Plays the song under the cursor now, and goes on in the queue from there.
    pub fn jump_up_next(&mut self) {
        if let Some(id) = self.picked_entry() {
            self.jump_to(id);
        }
    }

    pub fn jump_to(&mut self, id: QueueEntryId) {
        self.revoke_prime();
        if !self.queue.jump_to(id) {
            return;
        }
        self.queue.revision += 1;
        self.set_player_revision(self.queue.revision);
        self.up_next.open = false;
        self.hitboxes.invalidate();
        self.open_current_with(OpenIntent {
            autoplay: true,
            resume_ms: None,
        });
    }

    /// Out of the queue only: the file, the list and the likes stay.
    pub fn take_out_up_next(&mut self) {
        let (row, picked) = (self.up_next_row(), self.picked_entry());
        // The last song may end just now, and the next one be the one to go.
        self.revoke_prime();
        if picked.is_some() && picked == self.queue.current().map(|entry| entry.id) {
            self.set_status("This song plays now: N goes on to the next one");
        } else if let Some(id) = picked {
            self.queue.forget(|entry| entry.id == id);
            // on the song that came after it
            let row = row.min(self.queue.entries().len().saturating_sub(1));
            self.pick_up_next(row);
            self.set_status("Taken out of the queue (the song itself is not deleted)");
        }
        self.reset_queue_requests();
    }

    /// The song under the cursor comes right after the one that plays.
    pub fn play_after_this(&mut self) {
        let picked = self.picked_entry();
        self.revoke_prime();
        if let Some(id) = picked
            && self.queue.play_after_current(id)
        {
            self.set_status("Plays next");
        }
        self.up_next.picked = picked;
        self.hitboxes.invalidate();
        self.reset_queue_requests();
    }

    pub fn queued_label<'a>(&'a self, entry: &'a QueueEntry) -> Label<'a> {
        let (title, artist, duration_ms) = match &entry.source {
            QueueSource::SoundCloud(song) => (&song.title, &song.artist, song.duration_ms),
            QueueSource::Spotify(song) => (&song.title, &song.artist, song.duration_ms),
            QueueSource::YouTube(song) => (&song.title, &song.artist, song.duration_ms),
            QueueSource::Subsonic(song) => (&song.title, &song.artist, song.duration_ms),
            QueueSource::Local | QueueSource::ImportedLocal(_) => match self.queued_local(entry) {
                Some(track) => (&track.title, &track.artist, track.duration_ms),
                None => {
                    return Label {
                        title: "Missing file",
                        artist: "",
                        duration_ms: None,
                    };
                }
            },
        };
        Label {
            title,
            artist,
            duration_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::types::{AudioCommand, TrackId};
    use crate::ui::input::handle_event;
    use crossbeam_channel::Receiver;
    use crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::{Terminal, backend::TestBackend};

    fn press(app: &mut App, code: KeyCode) {
        handle_event(app, Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    /// Twelve songs, the third one plays.
    fn player(shuffle: bool) -> (App, Receiver<AudioCommand>, crate::core::library::tests::TestLibrary) {
        let fixture = crate::core::library::tests::TestLibrary::new();
        let mut config = AppConfig::default();
        config.shuffle = shuffle;
        let (mut app, audio, _) = App::for_test(config);
        let mut ids = Vec::new();
        for n in 1..=12 {
            let mut track = fixture.track(&format!("{n:02}.mp3"));
            track.title = format!("Song {n:02}");
            track.artist = format!("Artist {n:02}");
            track.duration_ms = Some(60_000 + n * 1000);
            ids.push(track.id);
            app.tracks_by_id.insert(track.id, track);
        }
        app.start_local_queue(ids, Some(2));
        opened(&mut app, &audio);
        (app, audio, fixture)
    }

    fn opened(app: &mut App, audio: &Receiver<AudioCommand>) -> TrackId {
        let opened = audio.try_iter().find_map(|command| match command {
            AudioCommand::Open {
                request_id,
                playable,
                ..
            } => Some((request_id, playable.track_id)),
            _ => None,
        });
        let (request_id, track_id) = opened.expect("a song is opened");
        app.handle_opened(request_id);
        track_id
    }

    fn screen(app: &mut App) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(110, 34)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..34)
            .map(|y| (0..110).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    fn row(screen: &[String], text: &str) -> usize {
        let found = screen.iter().position(|line| line.contains(text));
        found.unwrap_or_else(|| panic!("no {text} in {screen:#?}"))
    }

    fn primed(audio: &Receiver<AudioCommand>) -> Option<TrackId> {
        audio
            .try_iter()
            .filter_map(|command| match command {
                AudioCommand::PrimeNext { playable, .. } => Some(playable.map(|song| song.track_id)),
                _ => None,
            })
            .last()
            .flatten()
    }

    #[test]
    fn it_shows_the_order_that_is_played_also_with_shuffle() {
        let (mut app, audio, _fixture) = player(true);
        press(&mut app, KeyCode::Char('w'));
        let shown = screen(&mut app);
        let mut lines: Vec<(usize, TrackId)> = app
            .queue
            .track_ids()
            .into_iter()
            .map(|id| (row(&shown, &app.local_track(id).unwrap().title), id))
            .collect();
        lines.sort_unstable();
        let mut heard = vec![app.queue.current().unwrap().track_id];
        while app.queue.next(app.config.repeat, false).is_some() {
            press(&mut app, KeyCode::Char('n'));
            heard.push(opened(&mut app, &audio));
        }
        assert_eq!(lines.into_iter().map(|(_, id)| id).collect::<Vec<_>>(), heard);
        assert!(app.up_next.open, "N does not close it");
        assert_eq!(app.up_next_row(), 11);
    }

    #[test]
    fn enter_and_a_click_jump_to_a_song_and_go_on_from_there() {
        let (mut app, audio, _fixture) = player(false);
        let ids = app.queue.track_ids();
        press(&mut app, KeyCode::Char('ц'));
        assert_eq!(app.up_next_row(), 3, "on the next song");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(!app.up_next.open);
        assert_eq!(opened(&mut app, &audio), ids[5]);
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(opened(&mut app, &audio), ids[6]);

        press(&mut app, KeyCode::Char('w'));
        let y = row(&screen(&mut app), "Song 02") as u16;
        handle_event(
            &mut app,
            Event::Mouse(MouseEvent {
                column: 30,
                row: y,
                kind: MouseEventKind::Down(MouseButton::Left),
                modifiers: KeyModifiers::NONE,
            }),
        );
        assert_eq!(opened(&mut app, &audio), ids[1]);
        assert_eq!(app.queue.track_ids(), ids, "the order stays");
    }

    #[test]
    fn a_shuffled_queue_stays_as_shown_after_a_jump_from_its_end() {
        use crate::core::types::RepeatMode;
        for _ in 0..20 {
            let (mut app, audio, _fixture) = player(true);
            app.config.repeat = RepeatMode::All;
            let order = app.queue.track_ids();
            for at in [11, 0, 11, 3, 11, 5] {
                let id = app.queue.entry(at).unwrap().id;
                app.jump_to(id);
                assert_eq!(opened(&mut app, &audio), order[at]);
                assert_eq!(app.queue.track_ids(), order);
                assert_eq!(app.queue.position(), Some(at));
            }
        }
    }

    #[test]
    fn songs_are_taken_out_and_put_next_and_the_player_is_told() {
        let (mut app, audio, _fixture) = player(false);
        let ids = app.queue.track_ids();
        press(&mut app, KeyCode::Char('w'));
        // the next song goes, its file does not
        press(&mut app, KeyCode::Delete);
        assert_eq!(primed(&audio), Some(ids[4]));
        assert_eq!(app.queue.track_ids().len(), 11);
        assert!(app.tracks_by_id.contains_key(&ids[3]));
        assert_eq!(app.up_next_row(), 3, "the cursor is on the one after it");

        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Char('u'));
        assert_eq!(primed(&audio), Some(ids[11]));
        assert_eq!(app.up_next_row(), 3, "the cursor goes with the song");
        // one that was played before
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Char('u'));
        assert_eq!(primed(&audio), Some(ids[0]));
        assert_eq!(app.queue.track_ids()[..5], [ids[1], ids[2], ids[0], ids[11], ids[4]]);
        assert_eq!(app.queue.current().unwrap().track_id, ids[2]);

        // not the one that plays
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Char('u'));
        press(&mut app, KeyCode::Delete);
        assert_eq!(app.queue.track_ids().len(), 11);
        assert_eq!(app.queue.current().unwrap().track_id, ids[2]);
        // shuffle on and off: the list's own order, without the one taken out,
        // and the two that were put next still are
        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::Char('x'));
        let next = [ids[1], ids[2], ids[0], ids[11]].into_iter();
        let left: Vec<_> = next.chain(ids[4..11].iter().copied()).collect();
        assert_eq!(app.queue.track_ids(), left);
    }

    #[test]
    fn an_empty_queue_and_other_keys_do_no_harm() {
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        press(&mut app, KeyCode::Char('w'));
        row(&screen(&mut app), "Nothing is queued");
        for code in [
            KeyCode::Enter,
            KeyCode::Delete,
            KeyCode::Char('u'),
            KeyCode::Down,
            KeyCode::End,
            KeyCode::Char('d'),
            KeyCode::Char('/'),
        ] {
            press(&mut app, code);
        }
        assert!(audio.try_recv().is_err());
        assert!(app.up_next.open && !app.search_focused);
        press(&mut app, KeyCode::Esc);
        assert!(!app.up_next.open && !app.has_modal());
    }
}
