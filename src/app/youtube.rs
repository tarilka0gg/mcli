//! The YouTube Music tab and its login.

use super::App;
use super::spotify::SpList;
use super::transport::OpenIntent;
use crate::core::queue::{QueueEntry, QueueEntryId, QueueSource};
use crate::core::sc::model::ScSection;
use crate::core::types::{Playable, RequestId, SourceTab};
use crate::core::yt::api::Account;
use crate::core::yt::login::{Session, Source, Store};
use crate::core::yt::model::{YtPlaylist, YtTrack, parse_link};
use crate::core::yt::worker::{self, YtRequest, YtResponse};
use crate::ui::text_input::TextField;
use crossbeam_channel::{Receiver, Sender};
use std::path::{Path, PathBuf};

pub enum YtDialog {
    /// Whose login: a browser found here, or, after the last, pasted cookies.
    Source {
        found: Vec<Source>,
        selected: usize,
        input: TextField,
        busy: bool,
        error: Option<String>,
    },
    /// The browser is signed in to several accounts.
    Which {
        source: Source,
        accounts: Vec<Account>,
        selected: usize,
    },
    Account,
}

/// What the tab lists at the moment.
pub enum YtShown<'a> {
    Songs(&'a SpList<YtTrack>),
    Playlists(&'a SpList<YtPlaylist>),
}

pub struct YtState {
    /// Who is signed in. Without a login the tab is not shown.
    pub account: Option<String>,
    pub dialog: Option<YtDialog>,
    pub section: ScSection,
    pub search: TextField,
    pub found: SpList<YtTrack>,
    pub likes: SpList<YtTrack>,
    pub playlists: SpList<YtPlaylist>,
    pub open: Option<(YtPlaylist, SpList<YtTrack>)>,
    pub selected: usize,
    pub scroll: usize,
    pub error: Option<String>,

    requests: Sender<YtRequest>,
    responses: Receiver<YtResponse>,
    /// The song whose address has been asked for.
    pending: Option<(RequestId, QueueEntryId, u64, OpenIntent)>,
}

impl YtState {
    pub fn new(dir: PathBuf) -> Self {
        let (requests, responses) = worker::spawn(dir);
        Self::over(requests, responses)
    }

    pub fn over(requests: Sender<YtRequest>, responses: Receiver<YtResponse>) -> Self {
        Self {
            account: None,
            dialog: None,
            section: ScSection::default(),
            search: TextField::default(),
            found: SpList::default(),
            likes: SpList::default(),
            playlists: SpList::default(),
            open: None,
            selected: 0,
            scroll: 0,
            error: None,
            requests,
            responses,
            pending: None,
        }
    }

    /// Who is signed in, from an earlier run.
    pub fn saved_account(dir: &Path) -> Option<String> {
        Store::new(dir).load().map(|session| session.name)
    }

    pub fn shown(&self) -> YtShown<'_> {
        match (self.section, &self.open) {
            (ScSection::Search, _) => YtShown::Songs(&self.found),
            (ScSection::Likes, _) => YtShown::Songs(&self.likes),
            (ScSection::Playlists, Some((_, songs))) => YtShown::Songs(songs),
            (ScSection::Playlists, None) => YtShown::Playlists(&self.playlists),
        }
    }

    pub fn is_busy(&self) -> bool {
        match self.shown() {
            YtShown::Songs(list) => list.busy,
            YtShown::Playlists(list) => list.busy,
        }
    }

    pub fn visible_len(&self) -> usize {
        match self.shown() {
            YtShown::Songs(list) => list.items.len(),
            YtShown::Playlists(list) => list.items.len(),
        }
    }

    pub(super) fn is_opening(&self) -> bool {
        self.pending.is_some()
    }

    fn top(&mut self) {
        self.selected = 0;
        self.scroll = 0;
    }
}

impl App {
    fn ask_youtube(&mut self, request: impl FnOnce(RequestId) -> YtRequest) -> RequestId {
        let id = self.alloc_req();
        let _ = self.yt.requests.send(request(id));
        id
    }

    pub fn set_youtube_section(&mut self, section: ScSection) {
        if self.yt.section == section {
            self.youtube_back();
            return;
        }
        self.yt.section = section;
        self.yt.top();
        self.yt.error = None;
        self.load_youtube_section();
    }

    pub(super) fn load_youtube_section(&mut self) {
        let state = &self.yt;
        let missing = match state.section {
            ScSection::Search => false,
            ScSection::Likes => state.likes.missing(),
            ScSection::Playlists => state.open.is_none() && state.playlists.missing(),
        };
        if missing && state.account.is_some() {
            self.youtube_refresh();
        }
    }

    pub fn youtube_refresh(&mut self) {
        self.yt.error = None;
        match (self.yt.section, &self.yt.open) {
            (ScSection::Search, _) => self.submit_youtube_search(),
            (ScSection::Likes, _) => {
                let id = self.ask_youtube(|request_id| YtRequest::Likes { request_id });
                self.yt.likes.begin(id);
            }
            (ScSection::Playlists, Some((list, _))) => {
                let list = list.clone();
                self.open_youtube_playlist(list);
            }
            (ScSection::Playlists, None) => {
                let id = self.ask_youtube(|request_id| YtRequest::Playlists { request_id });
                self.yt.playlists.begin(id);
            }
        }
    }

    pub fn submit_youtube_search(&mut self) {
        let query = self.yt.search.as_str().trim().to_owned();
        if query.is_empty() {
            return;
        }
        let playlists = self.yt.section == ScSection::Playlists && parse_link(&query).is_none();
        self.yt.top();
        self.yt.error = None;
        let id = self.ask_youtube(|request_id| YtRequest::Search {
            request_id,
            query,
            playlists,
        });
        if playlists {
            self.yt.open = None;
            self.yt.playlists.begin(id);
        } else {
            self.yt.section = ScSection::Search;
            self.yt.found.begin(id);
        }
    }

    fn open_youtube_playlist(&mut self, list: YtPlaylist) {
        let id = self.ask_youtube(|request_id| YtRequest::Songs {
            request_id,
            list: list.clone(),
        });
        let mut songs = SpList::default();
        songs.begin(id);
        self.yt.open = Some((list, songs));
        self.yt.error = None;
        self.yt.top();
    }

    pub fn youtube_back(&mut self) {
        if self.yt.section == ScSection::Playlists && self.yt.open.take().is_some() {
            self.yt.top();
            self.yt.error = None;
            self.load_youtube_section();
        }
    }

    pub fn move_youtube_selection(&mut self, delta: isize) {
        let last = self.yt.visible_len().saturating_sub(1);
        self.yt.selected = self.yt.selected.saturating_add_signed(delta).min(last);
    }

    pub fn youtube_activate(&mut self) {
        let selected = self.yt.selected;
        match self.yt.shown() {
            YtShown::Playlists(list) => {
                if let Some(list) = list.items.get(selected).cloned() {
                    self.open_youtube_playlist(list);
                }
            }
            YtShown::Songs(list) => {
                let songs: Vec<_> = list
                    .items
                    .iter()
                    .map(|song| (song.track_id(), QueueSource::YouTube(song.clone())))
                    .collect();
                if !songs.is_empty() {
                    let start = selected.min(songs.len() - 1);
                    self.start_queue(songs, Some(start));
                }
            }
        }
    }

    pub(super) fn open_youtube_song(
        &mut self,
        entry: &QueueEntry,
        song: &YtTrack,
        intent: OpenIntent,
    ) {
        let id = song.id.clone();
        let request = self.ask_youtube(|request_id| YtRequest::Play { request_id, id });
        self.yt.pending = Some((request, entry.id, self.queue.revision, intent));
        self.set_status(format!("YouTube: loading '{}'…", song.title));
    }

    pub fn open_youtube_dialog(&mut self) {
        self.hitboxes.invalidate();
        self.search_focused = false;
        self.yt.dialog = Some(if self.yt.account.is_some() {
            YtDialog::Account
        } else {
            #[cfg(not(target_os = "android"))]
            let found = crate::core::yt::browsers::profiles();
            #[cfg(target_os = "android")]
            let found = Vec::new();
            YtDialog::Source {
                found,
                selected: 0,
                input: TextField::default(),
                busy: false,
                error: None,
            }
        });
    }

    pub fn close_youtube_dialog(&mut self) {
        self.yt.dialog = None;
        self.hitboxes.invalidate();
    }

    pub fn move_youtube_dialog(&mut self, delta: isize) {
        let (selected, last) = match &mut self.yt.dialog {
            Some(YtDialog::Source { found, selected, .. }) => (selected, found.len()),
            Some(YtDialog::Which { accounts, selected, .. }) => (selected, accounts.len() - 1),
            _ => return,
        };
        *selected = selected.saturating_add_signed(delta).min(last);
    }

    pub fn submit_youtube_dialog(&mut self) {
        match &mut self.yt.dialog {
            Some(YtDialog::Source {
                found,
                selected,
                input,
                busy,
                error,
            }) => {
                if *busy {
                    return;
                }
                let source = match found.get(*selected) {
                    Some(source) => Ok(source.clone()),
                    None => Source::typed(input.as_str()),
                };
                match source {
                    Ok(source) => {
                        (*busy, *error) = (true, None);
                        let _ = self.yt.requests.send(YtRequest::Look(source));
                    }
                    Err(message) => *error = Some(message),
                }
            }
            Some(YtDialog::Which {
                source,
                accounts,
                selected,
            }) => {
                let account = accounts[*selected].clone();
                let source = source.clone();
                self.sign_in_to_youtube(source, account);
            }
            Some(YtDialog::Account) | None => self.close_youtube_dialog(),
        }
    }

    fn sign_in_to_youtube(&mut self, source: Source, account: Account) {
        let _ = self.yt.requests.send(YtRequest::SignIn(Session {
            source,
            slot: account.slot,
            name: account.name,
        }));
    }

    /// Forgets the login, here only: the browser stays signed in.
    pub fn sign_out_of_youtube(&mut self) {
        let _ = self.yt.requests.send(YtRequest::SignOut);
        let playing = |entry: &QueueEntry| matches!(entry.source, QueueSource::YouTube(_));
        if self.queue.current().is_some_and(playing) {
            self.stop_from_media();
            self.queue.replace(Vec::new(), 0);
            self.set_player_revision(self.queue.revision);
            self.stream_now_playing = None;
        }
        let state = &mut self.yt;
        state.account = None;
        state.pending = None;
        state.found = SpList::default();
        state.likes = SpList::default();
        state.playlists = SpList::default();
        state.open = None;
        state.search.clear();
        state.error = None;
        state.top();
        if self.active_tab == SourceTab::YouTube {
            self.switch_tab(SourceTab::Local);
        }
        self.close_youtube_dialog();
        self.set_status("YouTube Music: signed out in mcli; your browser stays signed in");
    }

    pub(super) fn poll_youtube(&mut self) {
        while let Ok(response) = self.yt.responses.try_recv() {
            self.hitboxes.invalidate();
            match response {
                YtResponse::Accounts(source, result) => {
                    // closed meanwhile: the user has thought better of it
                    let Some(YtDialog::Source { busy, error, .. }) = &mut self.yt.dialog else {
                        continue;
                    };
                    match result {
                        Ok(accounts) if accounts.len() == 1 => {
                            self.sign_in_to_youtube(source, accounts[0].clone());
                        }
                        Ok(accounts) => {
                            self.yt.dialog = Some(YtDialog::Which {
                                source,
                                accounts,
                                selected: 0,
                            });
                        }
                        Err(message) => (*busy, *error) = (false, Some(message)),
                    }
                }
                YtResponse::SignedIn(Ok(name)) => {
                    self.yt.account = Some(name.clone());
                    self.yt.dialog = None;
                    self.yt.section = ScSection::Likes;
                    self.close_settings();
                    self.switch_tab(SourceTab::YouTube);
                    let number = self.tabs().iter().position(|tab| *tab == SourceTab::YouTube);
                    let number = number.map_or(0, |index| index + 1);
                    self.set_status(format!(
                        "YouTube Music: signed in as {name}. Its tab is number {number}"
                    ));
                }
                YtResponse::SignedIn(Err(message)) => {
                    self.close_youtube_dialog();
                    self.set_status(message);
                }
                YtResponse::Songs { request_id, page } => {
                    let state = &mut self.yt;
                    let error = [&mut state.found, &mut state.likes]
                        .into_iter()
                        .chain(state.open.as_mut().map(|(_, songs)| songs))
                        .find(|list| list.asked() == Some(request_id))
                        .map(|list| list.take(page));
                    if let Some(error) = error {
                        self.youtube_page_came(error);
                    }
                }
                YtResponse::Playlists { request_id, page } => {
                    if self.yt.playlists.asked() == Some(request_id) {
                        let error = self.yt.playlists.take(page);
                        self.youtube_page_came(error);
                    }
                }
                YtResponse::Found { request_id, list } => {
                    if self.yt.found.asked() == Some(request_id) {
                        self.yt.found = SpList::default();
                        let mut songs = SpList::default();
                        songs.begin(request_id);
                        self.yt.open = Some((list, songs));
                        self.yt.section = ScSection::Playlists;
                        self.yt.top();
                    }
                }
                YtResponse::Stream { request_id, result } => {
                    let Some((_, entry_id, revision, intent)) =
                        self.yt.pending.take_if(|(asked, ..)| *asked == request_id)
                    else {
                        continue;
                    };
                    let Some(entry) = self.queue.current().cloned() else {
                        continue;
                    };
                    let QueueSource::YouTube(song) = &entry.source else {
                        continue;
                    };
                    if revision != self.queue.revision || entry.id != entry_id {
                        continue;
                    }
                    match result {
                        Ok(stream) => {
                            let meta = song.to_meta(stream);
                            let playable = Playable::from(&meta);
                            self.pending_stream_meta = Some(meta);
                            self.status_msg = None;
                            self.send_playable(&entry, playable, intent);
                        }
                        Err(message) => self.song_has_no_sound(message),
                    }
                }
            }
        }
    }

    fn youtube_page_came(&mut self, error: Option<String>) {
        if let Some(message) = error {
            self.set_status(&message);
            self.yt.error = Some(message);
        }
        self.move_youtube_selection(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::sc::api::NO_STREAM;
    use crate::core::sc::model::ScTrackItem;
    use crate::core::sc::worker::{ScRequest, ScResponse};
    use crate::core::spotify::worker::Answer;
    use crate::core::types::{AudioCommand, AudioEvent, PlayerView, TrackSource};
    use crate::core::yt::elsewhere::{Opened, Version};
    use crate::core::yt::matching::tests::track;
    use crate::core::yt::streams::{NOT_PLAYED, Stream};
    use crate::ui;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    struct Rig {
        app: App,
        audio: Receiver<AudioCommand>,
        _events: Sender<AudioEvent>,
        requests: Receiver<YtRequest>,
        answers: Sender<YtResponse>,
        sc_requests: Receiver<ScRequest>,
        sc_answers: Sender<ScResponse>,
    }

    impl Rig {
        fn new() -> Self {
            let (mut app, audio, events) = App::for_test(AppConfig::default());
            let (tell, requests) = crossbeam_channel::unbounded();
            let (answers, responses) = crossbeam_channel::unbounded();
            app.yt = YtState::over(tell, responses);
            let (ask, sc_requests) = crossbeam_channel::unbounded();
            let (sc_answers, sc_responses) = crossbeam_channel::unbounded();
            (app.sc_req_tx, app.sc_res_rx) = (ask, sc_responses);
            Self { app, audio, _events: events, requests, answers, sc_requests, sc_answers }
        }

        fn press(&mut self, code: KeyCode) {
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            ui::input::handle_event(&mut self.app, Event::Key(key));
        }

        fn answer(&mut self, response: YtResponse) {
            self.answers.send(response).unwrap();
            self.app.tick(0.0);
        }

        fn screen(&mut self) -> String {
            let mut terminal = Terminal::new(TestBackend::new(130, 40)).unwrap();
            terminal.draw(|frame| ui::draw(frame, &mut self.app)).unwrap();
            let buffer = terminal.backend().buffer();
            let rows = buffer.content().chunks(usize::from(buffer.area.width));
            rows.map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
                .collect()
        }

        fn opened(&mut self) -> (RequestId, String) {
            loop {
                let command = self.audio.try_recv().expect("a song is opened");
                if let AudioCommand::Open { playable, request_id, .. } = command {
                    let TrackSource::HttpVod { url, .. } = playable.source else { panic!() };
                    return (request_id, url);
                }
            }
        }

        fn sc_asked(&mut self) -> (RequestId, ScTrackItem, Version) {
            loop {
                let request = self.sc_requests.try_recv().expect("SoundCloud is asked");
                if let ScRequest::ResolveTrack { request_id, item, version } = request {
                    return (request_id, item, version);
                }
            }
        }

        fn sc_answer(&mut self, request_id: RequestId, item: ScTrackItem, result: Result<Opened, String>) {
            let answer = ScResponse::TrackResolved { request_id, item, result };
            self.sc_answers.send(answer).unwrap();
            self.app.tick(0.0);
        }

        fn status(&self) -> &str {
            self.app.status_msg.as_ref().map_or("", |(message, _)| message)
        }
    }

    fn stream(url: &str) -> Stream {
        Stream {
            url: url.into(),
            ext: "webm".into(),
            codec: "Opus".into(),
            kbps: Some(130),
            headers: Vec::new(),
            duration_ms: Some(200_000),
            title: String::new(),
            channel: String::new(),
        }
    }

    fn songs(request_id: RequestId, names: &[&str]) -> YtResponse {
        let result = Ok(names.iter().map(|name| track(name, name, "Artist", 200)).collect());
        YtResponse::Songs { request_id, page: Answer { first: true, last: true, result } }
    }

    #[test]
    fn the_tab_shows_only_once_signed_in_and_takes_the_next_number() {
        let mut rig = Rig::new();
        assert!(!rig.screen().contains("3 youtube"));
        rig.press(KeyCode::Char('3'));
        assert_eq!(rig.app.active_tab, SourceTab::Local);
        rig.app.open_settings();
        while ui::settings::focused(&rig.app) != ui::settings::SettingsAction::YouTubeAccount {
            rig.press(KeyCode::Tab);
        }
        rig.press(KeyCode::Enter);
        // whatever browsers this computer has: go to the last choice
        for _ in 0..50 {
            rig.press(KeyCode::Down);
        }
        for letter in "SAPISID=".chars() {
            rig.press(KeyCode::Char(letter));
        }
        ui::input::handle_event(&mut rig.app, Event::Paste("secret\n".into()));
        let screen = rig.screen();
        assert!(screen.contains("**************") && !screen.contains("secret"), "{screen}");
        rig.press(KeyCode::Enter);
        let Ok(YtRequest::Look(source)) = rig.requests.try_recv() else { panic!() };
        assert!(rig.screen().contains("Asking YouTube"));
        rig.press(KeyCode::Enter);
        assert!(rig.requests.try_recv().is_err(), "asked once");
        let account = |slot: u32, name: &str| Account { slot, name: name.into() };
        let accounts = vec![account(0, "Work"), account(1, "Home")];
        rig.answer(YtResponse::Accounts(source, Ok(accounts)));
        assert!(rig.screen().contains("Home"));
        rig.press(KeyCode::Down);
        rig.press(KeyCode::Enter);
        let Ok(YtRequest::SignIn(session)) = rig.requests.try_recv() else { panic!() };
        assert_eq!((session.slot, session.name.as_str()), (1, "Home"));
        rig.answer(YtResponse::SignedIn(Ok("Home".into())));
        assert_eq!(rig.app.active_tab, SourceTab::YouTube);
        assert!(rig.status().ends_with("Its tab is number 3"));
        let screen = rig.screen();
        assert!(screen.contains("3 youtube") && screen.contains("YouTube Music: Home"), "{screen}");

        rig.app.spotify.account = Some("listener".into());
        let screen = rig.screen();
        assert!(screen.contains("3 spotify   4 youtube"), "{screen}");
        rig.press(KeyCode::Char('1'));
        rig.press(KeyCode::Char('4'));
        assert_eq!(rig.app.active_tab, SourceTab::YouTube);

        rig.press(KeyCode::Char('L'));
        rig.press(KeyCode::Enter);
        assert!(rig.app.yt.account.is_some(), "Enter only closes");
        rig.press(KeyCode::Char('L'));
        rig.press(KeyCode::Char('X'));
        assert_eq!(rig.app.active_tab, SourceTab::Local);
        assert!(!rig.screen().contains("youtube"));
    }

    #[test]
    fn songs_play_one_after_another_and_a_dead_one_is_skipped() {
        let mut rig = Rig::new();
        rig.app.yt.account = Some("me".into());
        rig.app.yt.section = ScSection::Likes;
        rig.app.switch_tab(SourceTab::YouTube);
        let Ok(YtRequest::Likes { request_id }) = rig.requests.try_recv() else { panic!() };
        rig.answer(songs(request_id, &["one", "two", "three"]));
        let screen = rig.screen();
        assert!(screen.contains("one") && screen.contains("3:20"), "{screen}");
        rig.press(KeyCode::Enter);
        let play = |rig: &mut Rig, result: Result<Stream, String>| {
            let Ok(YtRequest::Play { request_id, id }) = rig.requests.try_recv() else { panic!() };
            rig.answer(YtResponse::Stream { request_id, result });
            id
        };
        assert_eq!(play(&mut rig, Ok(stream("u1"))), "one");
        let (request_id, url) = rig.opened();
        assert_eq!(url, "u1");
        rig.app.handle_opened(request_id);
        assert_eq!(rig.app.stream_now_playing.as_ref().unwrap().quality_badge(), "YOUTUBE OPUS 130k");
        rig.app.handle_track_ended();
        assert_eq!(play(&mut rig, Err(format!("{NOT_PLAYED}: private"))), "two");
        assert!(rig.status().starts_with("Skipped a song"), "{}", rig.status());
        assert_eq!(play(&mut rig, Ok(stream("u3"))), "three");
        assert_eq!(rig.opened().1, "u3");

        // the network, not the song: no running through the whole list
        rig.press(KeyCode::Up);
        rig.press(KeyCode::Home);
        rig.press(KeyCode::Enter);
        play(&mut rig, Err("YouTube is unreachable. Check your internet".into()));
        assert!(rig.requests.try_recv().is_err());
        rig.press(KeyCode::Delete);
        assert!(rig.status().contains("only played here"), "{}", rig.status());
    }

    #[test]
    fn a_refused_address_is_replaced_and_the_song_goes_on_from_there() {
        use crate::core::audio::decode::DecodeError;
        use crate::core::stream::http_source::HttpAudioError;
        let mut rig = Rig::new();
        rig.app.yt.account = Some("me".into());
        rig.app.yt.section = ScSection::Likes;
        rig.app.switch_tab(SourceTab::YouTube);
        let Ok(YtRequest::Likes { request_id }) = rig.requests.try_recv() else { panic!() };
        rig.answer(songs(request_id, &["one", "two"]));
        rig.press(KeyCode::Enter);
        let answer = |rig: &mut Rig| {
            let Ok(YtRequest::Play { request_id, id }) = rig.requests.try_recv() else { panic!() };
            assert_eq!(id, "one");
            let result = Ok(stream("https://rr1.googlevideo.com/x"));
            rig.answer(YtResponse::Stream { request_id, result });
            loop {
                if let AudioCommand::Open { request_id, resume_ms, autoplay, .. } =
                    rig.audio.try_recv().expect("a song is opened")
                {
                    return (request_id, resume_ms, autoplay);
                }
            }
        };
        let track_id = track("one", "one", "Artist", 200).track_id();
        let refuse = |rig: &mut Rig, request_id| {
            let error = DecodeError::Http(HttpAudioError::Forbidden);
            rig.app.handle_source_failed(error, request_id, track_id);
        };
        let (request, resume, _) = answer(&mut rig);
        assert_eq!(resume, None);
        rig.app.handle_opened(request);
        rig.app.snapshot.seekable = true;
        rig.app.seek_to_ms(90_000);
        refuse(&mut rig, request);
        rig.app.follow_song();
        let (request, resume, autoplay) = answer(&mut rig);
        assert_eq!((resume, autoplay), (Some(90_000), true));

        // refused again: it waits, and the place is not forgotten
        refuse(&mut rig, request);
        rig.app.follow_song();
        assert!(rig.requests.try_recv().is_err());
        assert!(rig.status().contains("trying again"));
        std::thread::sleep(std::time::Duration::from_millis(1_050));
        rig.app.follow_song();
        let (request, resume, _) = answer(&mut rig);
        assert_eq!(resume, Some(90_000));
        rig.app.handle_opened(request);

        // another song meanwhile: the old one does not come back
        refuse(&mut rig, request);
        rig.press(KeyCode::Char('n'));
        let Ok(YtRequest::Play { id, .. }) = rig.requests.try_recv() else { panic!() };
        assert_eq!(id, "two");
        std::thread::sleep(std::time::Duration::from_millis(50));
        rig.app.follow_song();
        assert!(rig.requests.try_recv().is_err());
    }

    #[test]
    fn a_locked_soundcloud_song_says_where_it_plays_from() {
        let mut rig = Rig::new();
        rig.app.active_tab = SourceTab::SoundCloud;
        rig.app.view_mode = PlayerView::Split;
        let item = |id: &str, locked: bool| ScTrackItem {
            id: id.into(),
            title: format!("song {id}"),
            artist: "Label".into(),
            duration_ms: Some(200_000),
            artwork_url: Some("cover".into()),
            permalink_url: None,
            locked,
        };
        rig.app.sc.search_tracks = vec![item("1", true), item("2", false)];
        let screen = rig.screen();
        assert!(screen.contains("yt 3:20"), "{screen}");
        rig.press(KeyCode::Enter);
        let (request, song, version) = rig.sc_asked();
        assert_eq!(version, Version::Any);
        let from = |id: &str| Opened::YouTube {
            song: track(id, "Song 1", "Artist", 200),
            stream: stream(id),
            why: format!("{NO_STREAM}: a 30-second preview"),
        };
        rig.sc_answer(request, song.clone(), Ok(from("v1")));
        assert!(rig.status().starts_with("From YouTube: Artist — Song 1 · y:"), "{}", rig.status());
        let (request, url) = rig.opened();
        assert_eq!(url, "v1");
        rig.app.handle_opened(request);
        let meta = rig.app.stream_now_playing.clone().unwrap();
        assert_eq!((meta.title.as_str(), meta.id), ("song 1", song.track_id()));
        assert!(matches!(meta.source, TrackSource::HttpVod { cover_url: Some(url), .. } if url == "cover"));

        rig.press(KeyCode::Char('y'));
        let (request, song, version) = rig.sc_asked();
        assert_eq!(version, Version::Another("v1".into()));
        rig.sc_answer(request, song, Err("YouTube has no other version of this song".into()));
        assert!(rig.audio.try_iter().all(|command| !matches!(command, AudioCommand::Open { .. })));
        assert_eq!(rig.app.queue.position(), Some(0), "it plays on");
        rig.press(KeyCode::Char('y'));
        let (request, song, _) = rig.sc_asked();
        rig.sc_answer(request, song, Ok(from("v2")));
        assert_eq!(rig.opened().1, "v2");

        rig.press(KeyCode::Char('n'));
        rig.sc_asked();
        rig.press(KeyCode::Char('y'));
        assert!(rig.status().contains("only for SoundCloud songs"), "{}", rig.status());
        rig.app.toggle_locked_from_youtube();
        assert!(rig.screen().contains("locked 3:20"));
        rig.press(KeyCode::Enter);
        assert_eq!(rig.sc_asked().2, Version::SoundCloudOnly);
    }
}
