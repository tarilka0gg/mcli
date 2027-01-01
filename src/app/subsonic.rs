//! The tab of the user's own music server, and its login.

use super::App;
use super::spotify::SpList;
use super::transport::OpenIntent;
use crate::core::queue::{QueueEntry, QueueEntryId, QueueSource};
use crate::core::subsonic::api::Place;
use crate::core::subsonic::login::{Login, Store};
use crate::core::subsonic::model::{Kind, SubList, SubRow, SubSong};
use crate::core::subsonic::worker::{self, SubRequest, SubResponse};
use crate::core::types::{Playable, SourceTab, TransportState};
use crate::ui::text_input::TextField;
use crossbeam_channel::{Receiver, Sender};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Section {
    #[default]
    Search,
    Starred,
    Playlists,
    Albums,
    Artists,
}

impl Section {
    pub const ALL: [Self; 5] =
        [Self::Search, Self::Starred, Self::Playlists, Self::Albums, Self::Artists];

    /// Its F key: F5 refreshes, in every tab.
    pub fn key(self) -> u8 {
        [1, 2, 3, 4, 6][self as usize]
    }

    pub fn label(self) -> &'static str {
        ["Search", "Starred", "Playlists", "Albums", "Artists"][self as usize]
    }

    fn place(self) -> Place {
        match self {
            Self::Search => Place::Search(String::new()),
            Self::Starred => Place::Starred,
            Self::Playlists => Place::Playlists,
            Self::Albums => Place::Albums,
            Self::Artists => Place::Artists,
        }
    }
}

/// Server, user, password.
pub const FIELDS: usize = 3;

pub enum SubDialog {
    SignIn {
        fields: [TextField; FIELDS],
        focus: usize,
        busy: bool,
        error: Option<String>,
    },
    Account,
}

/// A list, and where the cursor was in it.
pub struct SubPlace {
    pub place: Place,
    pub rows: SpList<SubRow>,
    pub selected: usize,
    pub scroll: usize,
}

impl SubPlace {
    fn new(place: Place) -> Self {
        Self { place, rows: SpList::default(), selected: 0, scroll: 0 }
    }
}

/// How much of a song has been heard, for the server's history.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Listening {
    entry: QueueEntryId,
    /// In milliseconds since 1970.
    since: u64,
    at_ms: u64,
    heard_ms: u64,
    told: bool,
}

/// A song counts as played after half of it, or four minutes.
const ENOUGH_MS: u64 = 4 * 60 * 1000;

pub struct SubState {
    /// Without a login the tab is not shown.
    pub login: Option<Login>,
    pub dialog: Option<SubDialog>,
    pub section: Section,
    pub search: TextField,
    pub error: Option<String>,
    /// Of each section the way from its list to the one shown.
    paths: [Vec<SubPlace>; 5],
    pub(super) listening: Option<Listening>,

    requests: Sender<SubRequest>,
    responses: Receiver<SubResponse>,
}

fn roots() -> [Vec<SubPlace>; 5] {
    Section::ALL.map(|section| vec![SubPlace::new(section.place())])
}

impl SubState {
    pub fn new(dir: PathBuf) -> Self {
        let (requests, responses) = worker::spawn(dir);
        Self::over(requests, responses)
    }

    pub fn over(requests: Sender<SubRequest>, responses: Receiver<SubResponse>) -> Self {
        Self {
            login: None,
            dialog: None,
            section: Section::default(),
            search: TextField::default(),
            error: None,
            paths: roots(),
            listening: None,
            requests,
            responses,
        }
    }

    /// Who is signed in, from an earlier run.
    pub fn saved_login(dir: &Path) -> Option<Login> {
        Store::new(dir).load()
    }

    fn path(&self) -> &[SubPlace] {
        &self.paths[self.section as usize]
    }

    /// What the tab lists at the moment.
    pub fn shown(&self) -> &SubPlace {
        self.path().last().expect("never without its first list")
    }

    pub fn shown_mut(&mut self) -> &mut SubPlace {
        self.paths[self.section as usize].last_mut().expect("never without its first list")
    }

    /// The album, artist or playlist that is open.
    pub fn open(&self) -> Option<&SubList> {
        match &self.shown().place {
            Place::In(list) => Some(list),
            _ => None,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.shown().rows.busy
    }

    pub fn visible_len(&self) -> usize {
        self.shown().rows.items.len()
    }

    pub fn song_under_cursor(&self) -> Option<&SubSong> {
        let shown = self.shown();
        match shown.rows.items.get(shown.selected)? {
            SubRow::Song(song) => Some(song),
            SubRow::List(_) => None,
        }
    }

    /// For the version that takes this one's place.
    pub(super) fn places(&self) -> serde_json::Value {
        let place = |place: &SubPlace| {
            serde_json::json!((&place.place, place.rows.complete(), place.selected, place.scroll))
        };
        let paths = self.paths.iter().map(|path| path.iter().map(place).collect::<Vec<_>>());
        serde_json::json!(paths.collect::<Vec<_>>())
    }

    pub(super) fn go_to(&mut self, places: Vec<Vec<KeptPlace>>) {
        for (path, kept) in self.paths.iter_mut().zip(places) {
            if kept.is_empty() {
                continue;
            }
            *path = kept
                .into_iter()
                .map(|(place, rows, selected, scroll)| {
                    let rows = rows.map_or_else(SpList::default, SpList::of);
                    let selected = selected.min(rows.items.len().saturating_sub(1));
                    SubPlace { place, rows, selected, scroll }
                })
                .collect();
        }
    }
}

pub(super) type KeptPlace = (Place, Option<Vec<SubRow>>, usize, usize);

impl App {
    /// Loads the list that is shown.
    fn ask_subsonic(&mut self) {
        let request_id = self.alloc_req();
        let shown = self.sub.shown_mut();
        shown.rows.begin(request_id);
        let place = shown.place.clone();
        self.sub.error = None;
        let _ = self.sub.requests.send(SubRequest::List { request_id, place });
    }

    /// The key of the section that is open leads back to its first list.
    pub fn set_subsonic_section(&mut self, section: Section) {
        if self.sub.section == section {
            self.sub.paths[section as usize].truncate(1);
        }
        self.sub.section = section;
        self.sub.error = None;
        self.load_subsonic_section();
    }

    pub(super) fn load_subsonic_section(&mut self) {
        let nothing = Place::Search(String::new());
        let shown = self.sub.shown();
        if shown.rows.missing() && shown.place != nothing && self.sub.login.is_some() {
            self.ask_subsonic();
        }
    }

    pub fn subsonic_refresh(&mut self) {
        if self.sub.section == Section::Search && self.sub.open().is_none() {
            self.submit_subsonic_search();
        } else {
            self.ask_subsonic();
        }
    }

    pub fn submit_subsonic_search(&mut self) {
        let query = self.sub.search.as_str().trim().to_owned();
        if query.is_empty() {
            return;
        }
        self.sub.section = Section::Search;
        self.sub.paths[Section::Search as usize] = vec![SubPlace::new(Place::Search(query))];
        self.ask_subsonic();
    }

    /// `false`: there is nothing to go back from.
    pub fn subsonic_back(&mut self) -> bool {
        let path = &mut self.sub.paths[self.sub.section as usize];
        if path.len() < 2 {
            return false;
        }
        path.pop();
        self.sub.error = None;
        self.load_subsonic_section();
        true
    }

    pub fn move_subsonic_selection(&mut self, delta: isize) {
        let shown = self.sub.shown_mut();
        let last = shown.rows.items.len().saturating_sub(1);
        shown.selected = shown.selected.saturating_add_signed(delta).min(last);
    }

    pub fn subsonic_activate(&mut self) {
        let shown = self.sub.shown();
        match shown.rows.items.get(shown.selected) {
            Some(SubRow::List(list)) => {
                let place = SubPlace::new(Place::In(list.clone()));
                self.sub.paths[self.sub.section as usize].push(place);
                self.ask_subsonic();
            }
            Some(SubRow::Song(_)) => {
                let is_song = |row: &&SubRow| matches!(row, SubRow::Song(_));
                let start = shown.rows.items[..shown.selected].iter().filter(is_song).count();
                let songs = shown.rows.items.iter().filter_map(|row| match row {
                    SubRow::Song(song) => {
                        Some((song.track_id(), QueueSource::Subsonic(song.clone())))
                    }
                    SubRow::List(_) => None,
                });
                self.start_queue(songs.collect(), Some(start));
            }
            None => {}
        }
    }

    /// Whose login the song is played with.
    fn login_for(&self, song: &SubSong) -> Result<&Login, String> {
        match &self.sub.login {
            Some(login) if login.server == song.server => Ok(login),
            Some(_) => Err(format!("'{}' is on another music server", song.title)),
            None => Err(format!("'{}' is on your music server: sign in to it in O", song.title)),
        }
    }

    pub(super) fn open_subsonic_song(
        &mut self,
        entry: &QueueEntry,
        song: &SubSong,
        intent: OpenIntent,
    ) {
        match self.login_for(song) {
            Ok(login) => {
                let meta = song.to_meta(login);
                let playable = Playable::from(&meta);
                self.pending_stream_meta = Some(meta);
                self.send_playable(entry, playable, intent);
            }
            Err(message) => self.song_has_no_sound(message),
        }
    }

    /// The song, if it can be opened before its turn: the server would stop
    /// waiting for a listener to a song it converts.
    pub(super) fn subsonic_ahead(&self, song: &SubSong) -> Option<Playable> {
        let login = self.login_for(song).ok().filter(|_| !song.converted())?;
        Some(Playable::from(&song.to_meta(login)))
    }

    pub(super) fn subsonic_plays(&mut self, song: &SubSong) {
        self.stream_now_playing = self.login_for(song).ok().map(|login| song.to_meta(login));
    }

    /// Once a tick: tells the server what plays, and what has been played.
    pub(super) fn follow_listening(&mut self) {
        let Some(entry) = self.media_entry() else { return };
        let QueueSource::Subsonic(song) = &entry.source else { return };
        if !self.config.subsonic_scrobble || self.login_for(song).is_err() {
            return;
        }
        let at_ms = self.snapshot.position_ms;
        let tell = |at| {
            let _ = self.sub.requests.send(SubRequest::Played { song: song.id.clone(), at });
        };
        let playing = self.snapshot.state == TransportState::Playing;
        let new = match &self.sub.listening {
            Some(listening) if listening.entry == entry.id => {
                let mut listening = listening.clone();
                // less than a jump
                if let Some(step) = at_ms.checked_sub(listening.at_ms).filter(|step| *step < 5_000) {
                    listening.heard_ms += step;
                }
                listening.at_ms = at_ms;
                let length = self.snapshot.duration_ms.or(song.duration_ms);
                let enough = length.map_or(ENOUGH_MS, |length| (length / 2).min(ENOUGH_MS));
                if !listening.told && listening.heard_ms >= enough {
                    listening.told = true;
                    tell(Some(listening.since));
                }
                listening
            }
            _ if playing => {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
                tell(None);
                Listening {
                    entry: entry.id,
                    since: now.map_or(0, |since| since.as_millis() as u64),
                    at_ms,
                    heard_ms: 0,
                    told: false,
                }
            }
            _ => return,
        };
        self.sub.listening = Some(new);
    }

    pub fn toggle_subsonic_scrobble(&mut self) {
        self.config.subsonic_scrobble = !self.config.subsonic_scrobble;
        self.persist_config();
    }

    pub fn open_subsonic_dialog(&mut self) {
        self.hitboxes.invalidate();
        self.search_focused = false;
        self.sub.dialog = Some(if self.sub.login.is_some() {
            SubDialog::Account
        } else {
            SubDialog::SignIn {
                fields: Default::default(),
                focus: 0,
                busy: false,
                error: None,
            }
        });
    }

    pub fn close_subsonic_dialog(&mut self) {
        self.sub.dialog = None;
        self.hitboxes.invalidate();
    }

    /// Enter: to the next field, and after the last one in.
    pub fn submit_subsonic_dialog(&mut self) {
        let Some(SubDialog::SignIn { fields, focus, busy, error }) = &mut self.sub.dialog else {
            self.close_subsonic_dialog();
            return;
        };
        if *busy {
            return;
        }
        *error = None;
        if *focus + 1 < FIELDS {
            *focus += 1;
            return;
        }
        let [server, user, password] = fields.each_ref().map(|field| field.as_str().to_owned());
        if server.trim().is_empty() || password.is_empty() {
            *focus = if password.is_empty() { 2 } else { 0 };
            *error = Some("Server and password are needed".into());
            return;
        }
        *busy = true;
        let _ = self.sub.requests.send(SubRequest::SignIn { server, user, password });
    }

    pub fn sign_out_of_subsonic(&mut self) {
        let _ = self.sub.requests.send(SubRequest::SignOut);
        let playing = |entry: &QueueEntry| matches!(entry.source, QueueSource::Subsonic(_));
        if self.queue.current().is_some_and(playing) {
            self.stop_from_media();
            self.queue.replace(Vec::new(), 0);
            self.set_player_revision(self.queue.revision);
            self.stream_now_playing = None;
        }
        let state = &mut self.sub;
        state.login = None;
        state.paths = roots();
        state.search.clear();
        state.error = None;
        state.listening = None;
        if self.active_tab == SourceTab::Subsonic {
            self.switch_tab(SourceTab::Local);
        }
        self.close_subsonic_dialog();
        self.set_status("Signed out of the music server");
    }

    pub(super) fn poll_subsonic(&mut self) {
        while let Ok(response) = self.sub.responses.try_recv() {
            self.hitboxes.invalidate();
            match response {
                SubResponse::SignedIn(result) => {
                    let Some(SubDialog::SignIn { busy, error, .. }) = &mut self.sub.dialog else {
                        // closed meanwhile: the user has thought better of it
                        if result.is_ok() && self.sub.login.is_none() {
                            let _ = self.sub.requests.send(SubRequest::SignOut);
                        }
                        continue;
                    };
                    match result {
                        Ok(login) => self.signed_in_to_subsonic(login),
                        Err(message) => (*busy, *error) = (false, Some(message)),
                    }
                }
                SubResponse::Rows { request_id, page } => {
                    let asked = |place: &&mut SubPlace| place.rows.asked() == Some(request_id);
                    let Some(place) = self.sub.paths.iter_mut().flatten().find(asked) else {
                        continue;
                    };
                    let (first, search) = (page.first, matches!(place.place, Place::Search(_)));
                    let error = place.rows.take(page);
                    let songs = place.rows.items.iter();
                    let song = songs.take_while(|row| matches!(row, SubRow::List(_))).count();
                    let last = place.rows.items.len().saturating_sub(1);
                    // Enter after a search plays, as in the other tabs; the
                    // artists and albums are right above
                    place.selected = if first && search && song <= last {
                        song
                    } else {
                        place.selected.min(last)
                    };
                    if let Some(message) = error {
                        self.set_status(&message);
                        self.sub.error = Some(message);
                    }
                }
            }
        }
    }

    fn signed_in_to_subsonic(&mut self, login: Login) {
        let name = login.name();
        let open = login.server.starts_with("http://");
        self.sub.login = Some(login);
        self.sub.dialog = None;
        self.sub.paths = roots();
        self.sub.section = Section::Albums;
        self.close_settings();
        self.switch_tab(SourceTab::Subsonic);
        let number = self.tabs().iter().position(|tab| *tab == SourceTab::Subsonic);
        let number = number.map_or(0, |index| index + 1);
        let note = if open { ". Not encrypted (http): fine at home" } else { "" };
        self.set_status(format!("Signed in as {name}. The tab is number {number}{note}"));
    }

    /// `c`: the cursor goes to the song that plays, if it is in the list.
    pub(super) fn select_subsonic_song(&mut self, song: &SubSong) -> bool {
        let shown = self.sub.shown_mut();
        let playing = |row: &SubRow| matches!(row, SubRow::Song(other) if other.id == song.id);
        if shown.rows.items.get(shown.selected).is_some_and(playing) {
            return true;
        }
        let found = shown.rows.items.iter().position(playing);
        shown.selected = found.unwrap_or(shown.selected);
        found.is_some()
    }
}

/// What a list in a mixed list is.
pub fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Artist => "artist",
        Kind::Album => "album",
        Kind::Playlist => "playlist",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::audio::decode::DecodeError;
    use crate::core::spotify::worker::Answer;
    use crate::core::stream::http_source::HttpAudioError;
    use crate::core::subsonic::tests::{login, song};
    use crate::core::types::{AudioCommand, AudioEvent, PlayerView, RequestId, TrackSource};
    use crate::ui;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    struct Rig {
        app: App,
        audio: Receiver<AudioCommand>,
        _events: Sender<AudioEvent>,
        requests: Receiver<SubRequest>,
        answers: Sender<SubResponse>,
    }

    fn album(id: &str) -> SubRow {
        SubRow::List(SubList {
            kind: Kind::Album,
            id: id.into(),
            title: format!("Album {id}"),
            artist: "Artist".into(),
            info: "2005 · 3 songs".into(),
        })
    }

    fn songs(ids: &[&str]) -> Vec<SubRow> {
        ids.iter().map(|id| SubRow::Song(song(id, "flac"))).collect()
    }

    impl Rig {
        fn new() -> Self {
            let (mut app, audio, events) = App::for_test(AppConfig::default());
            let (tell, requests) = crossbeam_channel::unbounded();
            let (answers, responses) = crossbeam_channel::unbounded();
            app.sub = SubState::over(tell, responses);
            Self { app, audio, _events: events, requests, answers }
        }

        /// Signed in, with these rows in the section.
        fn with(section: Section, rows: Vec<SubRow>) -> Self {
            let mut rig = Self::new();
            rig.app.sub.login = Some(login());
            rig.app.sub.section = section;
            rig.app.switch_tab(SourceTab::Subsonic);
            rig.give(rows);
            rig
        }

        fn press(&mut self, code: KeyCode) {
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            ui::input::handle_event(&mut self.app, Event::Key(key));
        }

        fn type_in(&mut self, text: &str) {
            text.chars().for_each(|letter| self.press(KeyCode::Char(letter)));
        }

        fn answer(&mut self, response: SubResponse) {
            self.answers.send(response).unwrap();
            self.app.tick(0.0);
        }

        fn asked(&mut self) -> (RequestId, Place) {
            match self.requests.try_recv() {
                Ok(SubRequest::List { request_id, place }) => (request_id, place),
                _ => panic!("a list is asked for"),
            }
        }

        fn give(&mut self, rows: Vec<SubRow>) -> Place {
            let (request_id, place) = self.asked();
            let page = Answer { first: true, last: true, result: Ok(rows) };
            self.answer(SubResponse::Rows { request_id, page });
            place
        }

        fn screen(&mut self) -> String {
            let mut terminal = Terminal::new(TestBackend::new(130, 40)).unwrap();
            terminal.draw(|frame| ui::draw(frame, &mut self.app)).unwrap();
            let buffer = terminal.backend().buffer();
            let rows = buffer.content().chunks(usize::from(buffer.area.width));
            rows.map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
                .collect()
        }

        fn opened(&mut self) -> (RequestId, String, Option<u64>) {
            loop {
                let command = self.audio.try_recv().expect("a song is opened");
                if let AudioCommand::Open { playable, request_id, resume_ms, .. } = command {
                    let TrackSource::HttpVod { url, .. } = playable.source else { panic!() };
                    return (request_id, url, resume_ms);
                }
            }
        }

        fn status(&self) -> &str {
            self.app.status_msg.as_ref().map_or("", |(message, _)| message)
        }

        fn plays(&mut self, at_ms: u64) {
            self.app.snapshot.state = TransportState::Playing;
            self.app.snapshot.position_ms = at_ms;
            self.app.snapshot.track_id = self.app.queue.current().map(|entry| entry.track_id);
            self.app.follow_listening();
        }

        fn told(&self) -> Vec<(String, bool)> {
            let told = self.requests.try_iter().filter_map(|request| match request {
                SubRequest::Played { song, at } => Some((song, at.is_some())),
                _ => None,
            });
            told.collect()
        }
    }

    #[test]
    fn sign_in_asks_for_three_things_and_opens_the_albums() {
        let mut rig = Rig::new();
        assert!(!rig.screen().contains("subsonic"));
        rig.app.open_settings();
        while ui::settings::focused(&rig.app) != ui::settings::SettingsAction::SubsonicAccount {
            rig.press(KeyCode::Tab);
        }
        rig.press(KeyCode::Enter);
        rig.type_in("music.test");
        rig.press(KeyCode::Enter);
        rig.type_in("me");
        rig.press(KeyCode::Enter);
        rig.press(KeyCode::Enter);
        assert!(rig.screen().contains("Server and password are needed"));
        ui::input::handle_event(&mut rig.app, Event::Paste("sesame\n".into()));
        let screen = rig.screen();
        assert!(screen.contains("******") && !screen.contains("sesame"), "{screen}");
        assert!(screen.contains("music.test"), "{screen}");
        rig.press(KeyCode::Enter);
        rig.press(KeyCode::Enter);
        let Ok(SubRequest::SignIn { server, user, password }) = rig.requests.try_recv() else { panic!() };
        assert_eq!([&*server, &*user, &*password], ["music.test", "me", "sesame"]);
        assert!(rig.requests.try_recv().is_err(), "asked once");
        rig.answer(SubResponse::SignedIn(Err("Wrong user or password".into())));
        assert!(rig.screen().contains("Wrong user or password"));
        rig.press(KeyCode::Enter);
        rig.answer(SubResponse::SignedIn(Ok(login())));
        assert_eq!(rig.app.active_tab, SourceTab::Subsonic);
        assert!(rig.status().ends_with("The tab is number 3"), "{}", rig.status());
        rig.requests.try_recv().ok();
        assert_eq!(rig.give(vec![album("1")]), Place::Albums);
        let screen = rig.screen();
        assert!(screen.contains("3 subsonic") && screen.contains("me @ music.test"), "{screen}");
        assert!(screen.contains("Album 1") && screen.contains("2005 · 3 songs"), "{screen}");

        rig.press(KeyCode::Char('L'));
        rig.press(KeyCode::Enter);
        assert!(rig.app.sub.login.is_some(), "Enter only closes");
        rig.press(KeyCode::Char('L'));
        rig.press(KeyCode::Char('X'));
        assert!(matches!(rig.requests.try_recv(), Ok(SubRequest::SignOut)));
        assert_eq!(rig.app.active_tab, SourceTab::Local);
        assert!(!rig.screen().contains("subsonic"));
    }

    #[test]
    fn a_login_that_comes_after_esc_is_forgotten() {
        let mut rig = Rig::new();
        rig.app.open_subsonic_dialog();
        rig.press(KeyCode::Esc);
        rig.answer(SubResponse::SignedIn(Ok(login())));
        assert!(rig.app.sub.login.is_none());
        assert!(matches!(rig.requests.try_recv(), Ok(SubRequest::SignOut)));
    }

    #[test]
    fn the_way_into_an_artist_and_back_keeps_the_cursor() {
        let artist = SubList {
            kind: Kind::Artist,
            id: "ar".into(),
            title: "Aster".into(),
            artist: String::new(),
            info: "2 albums".into(),
        };
        let other = SubRow::List(SubList { id: "x".into(), ..artist.clone() });
        let mut rig = Rig::with(Section::Artists, vec![other, SubRow::List(artist.clone())]);
        rig.press(KeyCode::Down);
        rig.press(KeyCode::Enter);
        assert_eq!(rig.give(vec![album("1"), album("2")]), Place::In(artist));
        rig.press(KeyCode::Down);
        rig.press(KeyCode::Enter);
        rig.give(songs(&["a", "b"]));
        assert!(rig.screen().contains("← Esc Album 2  Artist · 2005 · 3 songs"), "{}", rig.screen());
        rig.press(KeyCode::Esc);
        assert!(rig.screen().contains("← Esc Aster"), "{}", rig.screen());
        assert_eq!(rig.app.sub.shown().selected, 1);
        rig.press(KeyCode::Backspace);
        rig.press(KeyCode::Backspace);
        assert_eq!((rig.app.sub.shown().selected, rig.app.sub.visible_len()), (1, 2));
        assert!(rig.requests.try_recv().is_err(), "all of it was here");
        rig.press(KeyCode::F(4));
        assert_eq!(rig.give(Vec::new()), Place::Albums);
        rig.press(KeyCode::F(5));
        assert_eq!(rig.asked().1, Place::Albums);
    }

    #[test]
    fn a_search_finds_all_kinds_and_enter_plays_the_first_song() {
        let mut rig = Rig::with(Section::Albums, Vec::new());
        rig.press(KeyCode::Char('/'));
        rig.type_in("light");
        rig.press(KeyCode::Enter);
        let found = [vec![album("1"), album("2")], songs(&["a", "b"])].concat();
        assert_eq!(rig.give(found), Place::Search("light".into()));
        assert!(rig.screen().contains("album · 2005 · 3 songs"), "{}", rig.screen());
        rig.press(KeyCode::Enter);
        assert!(rig.opened().1.contains("&id=a&"));
        assert_eq!(rig.app.queue.track_ids().len(), 2, "only the songs");
        rig.press(KeyCode::Up);
        rig.press(KeyCode::Char('a'));
        assert_eq!(rig.status(), "Select a song to play it next");
        rig.press(KeyCode::Delete);
        assert!(rig.status().contains("only played here"), "{}", rig.status());
        // what was pressed after the search came back is not undone by F5
        rig.press(KeyCode::F(5));
        rig.give(Vec::new());
        assert!(rig.screen().contains("Nothing found."));
    }

    #[test]
    fn the_next_song_is_opened_ahead_and_the_server_hears_of_it() {
        let mut converted = song("c", "ape");
        converted.title = "Converted".into();
        let rows = [songs(&["a", "b"]), vec![SubRow::Song(converted)]].concat();
        let mut rig = Rig::with(Section::Starred, rows);
        rig.press(KeyCode::Enter);
        let (request, ..) = rig.opened();
        rig.app.handle_opened(request);
        let primed = |rig: &Rig| {
            let prime = rig.audio.try_iter().filter_map(|command| match command {
                AudioCommand::PrimeNext { playable, transition } => Some((playable, transition)),
                _ => None,
            });
            prime.last().expect("something is said about the next song")
        };
        let (Some(next), Some(transition)) = primed(&rig) else { panic!("b is ready") };
        assert!(matches!(&next.source, TrackSource::HttpVod { url, .. } if url.contains("&id=b&")));

        rig.plays(0);
        assert_eq!(rig.told(), [("a".to_owned(), false)]);
        (1..=25).for_each(|step| rig.plays(step * 4_000));
        assert_eq!(rig.told(), [("a".to_owned(), true)], "after half of it");
        (26..40).for_each(|step| rig.plays(step * 4_000));
        assert!(rig.told().is_empty(), "once");

        assert!(rig.app.handle_gapless(transition, next.track_id));
        assert_eq!(rig.app.stream_now_playing.as_ref().unwrap().title, "Song b");
        rig.app.prime_next_track();
        assert!(primed(&rig).0.is_none(), "what the server converts is not opened ahead");
        rig.plays(0);
        // jumps are not listening
        rig.plays(150_000);
        rig.plays(199_000);
        assert_eq!(rig.told(), [("b".to_owned(), false)]);

        rig.app.config.subsonic_scrobble = false;
        rig.press(KeyCode::Home);
        rig.press(KeyCode::Enter);
        let (request, ..) = rig.opened();
        rig.app.handle_opened(request);
        (0..60).for_each(|step| rig.plays(step * 3_000));
        assert!(rig.told().is_empty());
    }

    #[test]
    fn a_server_that_is_away_for_a_moment_is_asked_again() {
        let mut rig = Rig::with(Section::Starred, songs(&["a", "b"]));
        let track_id = song("a", "flac").track_id();
        let fails = |rig: &mut Rig, request, error| {
            rig.app.handle_source_failed(DecodeError::Http(error), request, track_id);
            rig.app.follow_song();
        };
        rig.press(KeyCode::Enter);
        let (request, ..) = rig.opened();
        fails(&mut rig, request, HttpAudioError::Network);
        assert!(rig.status().contains("Could not reach"), "{}", rig.status());
        assert!(rig.audio.try_iter().all(|command| !matches!(command, AudioCommand::Open { .. })));

        rig.press(KeyCode::Enter);
        let (request, ..) = rig.opened();
        rig.app.handle_opened(request);
        rig.app.snapshot.state = TransportState::Playing;
        rig.app.snapshot.position_ms = 61_000;
        rig.app.follow_song();
        fails(&mut rig, request, HttpAudioError::Status(502));
        let (request, url, resume) = rig.opened();
        assert!(url.contains("&id=a&"));
        assert_eq!(resume, Some(61_000));
        fails(&mut rig, request, HttpAudioError::Network);
        assert!(rig.status().contains("trying again"), "{}", rig.status());
        // not lost for good: that is said too
        fails(&mut rig, request, HttpAudioError::NotAudio);
    }

    #[test]
    fn a_song_that_is_gone_is_skipped_and_one_from_another_server_is_not_asked_for() {
        let mut other = song("x", "flac");
        other.server = "https://other.test".into();
        let mut rig = Rig::with(Section::Starred, songs(&["a", "b", "c"]));
        rig.press(KeyCode::Enter);
        let (request, ..) = rig.opened();
        rig.app.handle_opened(request);
        rig.app.handle_track_ended();
        let (request, ..) = rig.opened();
        let error = DecodeError::Http(HttpAudioError::NotAudio);
        rig.app.handle_source_failed(error, request, song("b", "flac").track_id());
        assert!(rig.status().starts_with("Skipped a song"), "{}", rig.status());
        assert!(rig.opened().1.contains("&id=c&"));

        let wma = song("w", "wma");
        rig.app.start_queue(vec![(wma.track_id(), QueueSource::Subsonic(wma.clone()))], None);
        let (request, ..) = rig.opened();
        let error = DecodeError::Format("Unsupported format".into());
        rig.app.handle_source_failed(error, request, wma.track_id());
        assert_eq!(rig.status(), "mcli does not play WMA, and the server did not convert it");

        rig.app.start_queue(vec![(other.track_id(), QueueSource::Subsonic(other))], None);
        assert!(rig.status().contains("another music server"), "{}", rig.status());
        assert!(rig.audio.try_iter().all(|command| !matches!(command, AudioCommand::Open { .. })));
    }

    #[test]
    fn a_hot_update_goes_on_with_the_lists_and_the_song() {
        let mut rig = Rig::with(Section::Albums, vec![album("1"), album("2")]);
        rig.press(KeyCode::Down);
        rig.press(KeyCode::Enter);
        rig.give(songs(&["a", "b", "c"]));
        rig.press(KeyCode::Down);
        rig.press(KeyCode::Enter);
        let (request, ..) = rig.opened();
        rig.app.handle_opened(request);
        rig.plays(0);
        rig.plays(4_000);
        rig.app.follow_song();
        let mut state = rig.app.state_for_next();
        state["song"] = rig.app.song_for_next();
        let text = state.to_string();
        let Proof::Token { token, .. } = &rig.app.sub.login.as_ref().unwrap().proof else { panic!() };
        assert!(!text.contains(&**token) && !text.contains("/rest/"), "no login in it: {text}");

        let mut new = Rig::new();
        new.app.sub.login = Some(login());
        new.app.go_on_with(&serde_json::from_str(&text).unwrap());
        assert!(new.opened().1.contains("&id=b&"));
        assert_eq!((new.app.active_tab, new.app.view_mode), (SourceTab::Subsonic, PlayerView::Split));
        assert_eq!((new.app.sub.visible_len(), new.app.sub.shown().selected), (3, 1));
        assert_eq!(new.app.sub.listening.as_ref().unwrap().heard_ms, 4_000);
        new.press(KeyCode::Esc);
        assert_eq!((new.app.sub.visible_len(), new.app.sub.shown().selected), (2, 1));
        assert!(new.requests.try_recv().is_err());
    }

    use crate::core::subsonic::login::Proof;
}
