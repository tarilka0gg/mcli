//! The Spotify tab, its login, and the choice of what plays its songs.

use super::App;
use super::transport::OpenIntent;
use crate::core::queue::{QueueEntry, QueueEntryId, QueueSource};
use crate::core::sc::model::ScSection;
use crate::core::spotify::helper::{Link, Stream};
use crate::core::spotify::login::{Store, valid_client_id};
use crate::core::spotify::model::{SpPlaylist, SpTrack, parse_link};
use crate::core::spotify::soloist::{self, Folder, Soloist};
use crate::core::spotify::worker::{Answer, SpRequest, SpResponse};
use crate::core::spotify::{open_in_browser, worker};
use crate::core::types::{
    AudioCommand, AudioEvent, Playable, PlaybackSnapshot, RequestId, SourceTab, SpotifyPlayer,
    TrackSource,
};
use crate::ui::text_input::TextField;
use crossbeam_channel::{Receiver, Sender};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub enum SpotifyDialog {
    ClientId {
        input: TextField,
        error: Option<String>,
    },
    /// The browser is asking.
    Waiting {
        url: Option<String>,
        cancel: Arc<AtomicBool>,
    },
    Account,
    SoloistKey {
        input: TextField,
        error: Option<String>,
        busy: bool,
    },
}

/// Songs or playlists that arrive in pages.
pub struct SpList<T> {
    pub items: Vec<T>,
    pub busy: bool,
    loaded: bool,
    request: Option<RequestId>,
}

impl<T> Default for SpList<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            busy: false,
            loaded: false,
            request: None,
        }
    }
}

impl<T> SpList<T> {
    pub(super) fn asked(&self) -> Option<RequestId> {
        self.request
    }

    /// All of it, once it is here.
    pub(super) fn complete(&self) -> Option<&[T]> {
        self.loaded.then_some(self.items.as_slice())
    }

    pub(super) fn of(items: Vec<T>) -> Self {
        Self {
            items,
            loaded: true,
            ..Self::default()
        }
    }

    /// Neither here nor on its way.
    pub(super) fn missing(&self) -> bool {
        !self.loaded && !self.busy
    }

    pub(super) fn begin(&mut self, request: RequestId) {
        self.busy = true;
        self.loaded = false;
        self.request = Some(request);
    }

    /// The error to show, if there is one.
    pub(super) fn take(&mut self, page: Answer<T>) -> Option<String> {
        self.busy = !page.last;
        match page.result {
            Ok(items) => {
                if page.first {
                    self.items.clear();
                }
                self.items.extend(items);
                self.loaded = page.last;
                None
            }
            Err(message) => Some(message),
        }
    }
}

/// What the tab lists at the moment.
pub enum Shown<'a> {
    Songs(&'a SpList<SpTrack>),
    Playlists(&'a SpList<SpPlaylist>),
}

pub struct SpotifyState {
    /// Who is signed in. Without a login nothing of Spotify is shown.
    pub account: Option<String>,
    pub dialog: Option<SpotifyDialog>,
    pub section: ScSection,
    pub search: TextField,
    pub found: SpList<SpTrack>,
    pub likes: SpList<SpTrack>,
    pub playlists: SpList<SpPlaylist>,
    pub open: Option<(SpPlaylist, SpList<SpTrack>)>,
    pub selected: usize,
    pub scroll: usize,
    pub error: Option<String>,

    requests: Sender<SpRequest>,
    responses: Receiver<SpResponse>,
    folder: Folder,
    link: Option<Arc<Link>>,
    starting: bool,
    /// The song to play when the helper has started.
    waiting: Option<(QueueEntryId, u64, OpenIntent)>,
    soloist: Option<Soloist>,
    /// Soloist plays now, not mcli's own sound engine.
    remote: bool,
}

impl SpotifyState {
    pub fn new(dir: PathBuf) -> Self {
        let folder = Folder::new(&dir);
        let (requests, responses) = worker::spawn(dir);
        Self::over(folder, requests, responses)
    }

    pub fn over(
        folder: Folder,
        requests: Sender<SpRequest>,
        responses: Receiver<SpResponse>,
    ) -> Self {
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
            folder,
            link: None,
            starting: false,
            waiting: None,
            soloist: None,
            remote: false,
        }
    }

    /// Who is signed in, from an earlier run.
    pub fn saved_account(dir: &std::path::Path) -> Option<String> {
        Store::new(dir).load().map(|session| session.name)
    }

    pub fn shown(&self) -> Shown<'_> {
        match (self.section, &self.open) {
            (ScSection::Search, _) => Shown::Songs(&self.found),
            (ScSection::Likes, _) => Shown::Songs(&self.likes),
            (ScSection::Playlists, Some((_, songs))) => Shown::Songs(songs),
            (ScSection::Playlists, None) => Shown::Playlists(&self.playlists),
        }
    }

    pub fn is_busy(&self) -> bool {
        match self.shown() {
            Shown::Songs(list) => list.busy,
            Shown::Playlists(list) => list.busy,
        }
    }

    pub fn visible_len(&self) -> usize {
        match self.shown() {
            Shown::Songs(list) => list.items.len(),
            Shown::Playlists(list) => list.items.len(),
        }
    }

    pub fn soloist_ready(&self) -> bool {
        self.folder.installed()
    }

    /// Soloist waits to be picked in a Spotify app.
    pub fn soloist_unpaired(&self) -> bool {
        self.soloist.as_ref().is_some_and(Soloist::unpaired)
    }

    pub(super) fn is_opening(&self) -> bool {
        self.waiting.is_some()
    }

    fn top(&mut self) {
        self.selected = 0;
        self.scroll = 0;
    }

    /// Whoever waits for a Spotify song's sound stops waiting.
    pub(super) fn interrupt(&mut self) {
        self.waiting = None;
        if let Some(link) = &self.link {
            link.interrupt();
        }
    }

    /// Ends both players.
    pub(super) fn stop_players(&mut self) {
        self.interrupt();
        self.link = None;
        self.soloist = None;
        self.remote = false;
    }

    #[cfg(test)]
    pub fn set_players(&mut self, link: Option<Arc<Link>>, soloist: Option<Soloist>) {
        self.link = link;
        self.soloist = soloist;
    }
}

/// The player in charge: mcli's own sound engine, or Soloist.
impl App {
    pub(super) fn send_audio(&self, command: AudioCommand) -> bool {
        match &self.spotify.soloist {
            Some(soloist) if self.spotify.remote => soloist.commands.send(command).is_ok(),
            _ => self.audio.cmd_tx.send(command).is_ok(),
        }
    }

    pub(super) fn send_volume(&self, volume: f32) {
        let _ = self.audio.cmd_tx.send(AudioCommand::SetVolume(volume));
        if let Some(soloist) = &self.spotify.soloist {
            let _ = soloist.commands.send(AudioCommand::SetVolume(volume));
        }
    }

    pub(super) fn set_player_revision(&self, revision: u64) {
        self.audio.set_queue_revision(revision);
        if let Some(soloist) = &self.spotify.soloist {
            soloist.set_queue_revision(revision);
        }
    }

    pub(super) fn player_moved_on(&self, token: RequestId) -> bool {
        match &self.spotify.soloist {
            Some(soloist) if self.spotify.remote => soloist.transition_consumed(token),
            _ => self.audio.transition_consumed(token),
        }
    }

    pub(super) fn player_snapshot(&self) -> PlaybackSnapshot {
        let own = self.audio.snapshot();
        match &self.spotify.soloist {
            Some(soloist) if self.spotify.remote => PlaybackSnapshot {
                output_format: own.output_format,
                ..soloist.snapshot()
            },
            _ => own,
        }
    }

    pub(super) fn next_audio_event(&self) -> Option<AudioEvent> {
        self.audio.evt_rx.try_recv().ok().or_else(|| {
            let soloist = self.spotify.soloist.as_ref()?;
            soloist.events.try_recv().ok()
        })
    }

    /// Before a song starts: the player it does not belong to falls silent.
    pub(super) fn use_player_for(&mut self, source: &TrackSource) {
        let remote = matches!(source, TrackSource::Spotify { stream, .. } if !stream.is_some());
        if remote != self.spotify.remote {
            self.send_audio(AudioCommand::Stop);
            self.spotify.remote = remote;
        }
    }

    pub(super) fn open_spotify_song(
        &mut self,
        entry: &QueueEntry,
        song: &SpTrack,
        intent: OpenIntent,
    ) {
        let stream = match self.config.spotify_player {
            SpotifyPlayer::Soloist => {
                if !self.spotify.soloist.as_ref().is_some_and(Soloist::alive) {
                    if !self.spotify.soloist_ready() {
                        self.set_status("Soloist is not set up yet: settings (o), Spotify");
                        return;
                    }
                    // the old one first: both would use the same files
                    self.spotify.soloist = None;
                    self.spotify.soloist = Some(Soloist::start(
                        self.spotify.folder.clone(),
                        self.config.volume,
                    ));
                    self.set_player_revision(self.queue.revision);
                }
                Stream::default()
            }
            SpotifyPlayer::BuiltIn => {
                match self.spotify.link.as_ref().filter(|link| link.alive()) {
                    Some(link) => Stream::new(link.clone()),
                    None => {
                        self.spotify.link = None;
                        self.spotify.waiting = Some((entry.id, self.queue.revision, intent));
                        if !std::mem::replace(&mut self.spotify.starting, true) {
                            let _ = self.spotify.requests.send(SpRequest::StartPlayer);
                        }
                        self.set_status("Spotify: starting the player…");
                        return;
                    }
                }
            }
        };
        let meta = song.to_meta(stream);
        let playable = Playable::from(&meta);
        self.pending_stream_meta = Some(meta);
        self.send_playable(entry, playable, intent);
    }

    /// The next song: Soloist gets it in advance, the helper fetches its start.
    pub(super) fn spotify_ahead(&self, song: &SpTrack) -> Option<Playable> {
        if self.spotify.remote {
            return (self.config.spotify_player == SpotifyPlayer::Soloist)
                .then(|| Playable::from(&song.to_meta(Stream::default())));
        }
        if let Some(link) = &self.spotify.link {
            link.preload(song.uri());
        }
        None
    }
}

impl App {
    fn ask_spotify(&mut self, request: impl FnOnce(RequestId) -> SpRequest) -> RequestId {
        let id = self.alloc_req();
        let _ = self.spotify.requests.send(request(id));
        id
    }

    pub fn set_spotify_section(&mut self, section: ScSection) {
        if self.spotify.section == section {
            self.spotify_back();
            return;
        }
        self.spotify.section = section;
        self.spotify.top();
        self.spotify.error = None;
        self.load_spotify_section();
    }

    pub(super) fn load_spotify_section(&mut self) {
        let state = &self.spotify;
        let missing = match state.section {
            ScSection::Search => false,
            ScSection::Likes => state.likes.missing(),
            ScSection::Playlists => state.open.is_none() && state.playlists.missing(),
        };
        if missing && state.account.is_some() {
            self.spotify_refresh();
        }
    }

    pub fn spotify_refresh(&mut self) {
        self.spotify.error = None;
        match (self.spotify.section, &self.spotify.open) {
            (ScSection::Search, _) => self.submit_spotify_search(),
            (ScSection::Likes, _) => {
                let id = self.ask_spotify(|request_id| SpRequest::Likes { request_id });
                self.spotify.likes.begin(id);
            }
            (ScSection::Playlists, Some((list, _))) => {
                let list = list.clone();
                self.open_spotify_playlist(list);
            }
            (ScSection::Playlists, None) => {
                let id = self.ask_spotify(|request_id| SpRequest::Playlists { request_id });
                self.spotify.playlists.begin(id);
            }
        }
    }

    pub fn submit_spotify_search(&mut self) {
        let query = self.spotify.search.as_str().trim().to_owned();
        if query.is_empty() {
            return;
        }
        let playlists =
            self.spotify.section == ScSection::Playlists && parse_link(&query).is_none();
        self.spotify.top();
        self.spotify.error = None;
        let id = self.ask_spotify(|request_id| SpRequest::Search {
            request_id,
            query,
            playlists,
        });
        if playlists {
            self.spotify.open = None;
            self.spotify.playlists.begin(id);
        } else {
            self.spotify.section = ScSection::Search;
            self.spotify.found.begin(id);
        }
    }

    fn open_spotify_playlist(&mut self, list: SpPlaylist) {
        let id = self.ask_spotify(|request_id| SpRequest::Songs {
            request_id,
            list: list.clone(),
        });
        let mut songs = SpList::default();
        songs.begin(id);
        self.spotify.open = Some((list, songs));
        self.spotify.error = None;
        self.spotify.top();
    }

    pub fn spotify_back(&mut self) {
        if self.spotify.section == ScSection::Playlists && self.spotify.open.take().is_some() {
            self.spotify.top();
            self.spotify.error = None;
            self.load_spotify_section();
        }
    }

    pub fn move_spotify_selection(&mut self, delta: isize) {
        let last = self.spotify.visible_len().saturating_sub(1);
        self.spotify.selected = self.spotify.selected.saturating_add_signed(delta).min(last);
    }

    pub fn spotify_activate(&mut self) {
        let selected = self.spotify.selected;
        match self.spotify.shown() {
            Shown::Playlists(list) => {
                if let Some(list) = list.items.get(selected).cloned() {
                    self.open_spotify_playlist(list);
                }
            }
            Shown::Songs(list) => {
                let songs: Vec<_> = list
                    .items
                    .iter()
                    .map(|song| (song.track_id(), QueueSource::Spotify(song.clone())))
                    .collect();
                if !songs.is_empty() {
                    let start = selected.min(songs.len() - 1);
                    self.start_queue(songs, Some(start));
                }
            }
        }
    }

    pub fn open_spotify_dialog(&mut self) {
        self.hitboxes.invalidate();
        self.search_focused = false;
        self.spotify.dialog = Some(if self.spotify.account.is_some() {
            SpotifyDialog::Account
        } else {
            let mut input = TextField::default();
            input.set(&self.config.spotify_client_id);
            SpotifyDialog::ClientId { input, error: None }
        });
    }

    pub fn open_soloist_dialog(&mut self) {
        self.hitboxes.invalidate();
        if !soloist::supported() {
            self.set_status("Spotify has no Soloist for this kind of computer");
            return;
        }
        self.spotify.dialog = Some(SpotifyDialog::SoloistKey {
            input: TextField::default(),
            error: None,
            busy: false,
        });
    }

    pub fn close_spotify_dialog(&mut self) {
        if let Some(SpotifyDialog::Waiting { cancel, .. }) = self.spotify.dialog.take() {
            cancel.store(true, Ordering::Release);
        }
        self.hitboxes.invalidate();
    }

    pub fn submit_spotify_dialog(&mut self) {
        let next = match &mut self.spotify.dialog {
            Some(SpotifyDialog::ClientId { input, error }) => {
                let id = input.as_str().trim().to_ascii_lowercase();
                if !valid_client_id(&id) {
                    *error = Some("A client ID is 32 letters and digits (0-9, a-f)".into());
                    return;
                }
                let cancel = Arc::new(AtomicBool::new(false));
                let _ = self.spotify.requests.send(SpRequest::SignIn {
                    client_id: id.clone(),
                    cancel: cancel.clone(),
                });
                self.config.spotify_client_id = id;
                Some(SpotifyDialog::Waiting { url: None, cancel })
            }
            Some(SpotifyDialog::SoloistKey { input, error, busy }) => {
                let key = input.as_str().trim().to_owned();
                if !soloist::valid_key(&key) {
                    *error = Some("Paste the key as one line without spaces".into());
                } else if !std::mem::replace(busy, true) {
                    *error = None;
                    let _ = self
                        .spotify
                        .requests
                        .send(SpRequest::InstallSoloist { key });
                }
                return;
            }
            Some(SpotifyDialog::Waiting { url, .. }) => {
                if let Some(url) = url {
                    open_in_browser(url);
                }
                return;
            }
            Some(SpotifyDialog::Account) | None => None,
        };
        self.spotify.dialog = next;
        self.persist_config();
        self.hitboxes.invalidate();
    }

    pub fn cycle_spotify_player(&mut self) {
        let next = self.config.spotify_player.next();
        if next == SpotifyPlayer::Soloist && !self.spotify.soloist_ready() {
            self.open_soloist_dialog();
            return;
        }
        self.config.spotify_player = next;
        self.persist_config();
        self.set_status(format!(
            "Spotify player: {}, from the next song on",
            next.label()
        ));
    }

    /// Forgets the login, on this computer, with everything that came by it.
    pub fn sign_out_of_spotify(&mut self) {
        let _ = self.spotify.requests.send(SpRequest::SignOut);
        self.leave_spotify();
        self.spotify.folder.remove();
        self.config.spotify_player = SpotifyPlayer::BuiltIn;
        self.persist_config();
        self.close_spotify_dialog();
        self.set_status("Spotify: signed out, its data is deleted from this computer");
    }

    fn leave_spotify(&mut self) {
        let playing = |entry: &QueueEntry| matches!(entry.source, QueueSource::Spotify(_));
        if self.queue.current().is_some_and(playing) {
            self.stop_from_media();
            self.queue.replace(Vec::new(), 0);
            self.set_player_revision(self.queue.revision);
            self.stream_now_playing = None;
        }
        let state = &mut self.spotify;
        state.stop_players();
        state.account = None;
        state.found = SpList::default();
        state.likes = SpList::default();
        state.playlists = SpList::default();
        state.open = None;
        state.search.clear();
        state.error = None;
        state.top();
        if self.active_tab == SourceTab::Spotify {
            self.switch_tab(SourceTab::Local);
        }
        self.hitboxes.invalidate();
    }

    pub(super) fn poll_spotify(&mut self) {
        if let Some(note) = self.spotify.soloist.as_ref().and_then(Soloist::note) {
            self.set_status(note);
        }
        while let Ok(response) = self.spotify.responses.try_recv() {
            self.hitboxes.invalidate();
            match response {
                SpResponse::LoginPage(page) => {
                    if let Some(SpotifyDialog::Waiting { url, .. }) = &mut self.spotify.dialog {
                        open_in_browser(&page);
                        *url = Some(page);
                    }
                }
                SpResponse::SignedIn(name) => {
                    self.set_status(format!("Spotify: signed in as {name}. Its tab is number 3"));
                    self.spotify.account = Some(name);
                    self.spotify.dialog = None;
                    self.spotify.section = ScSection::Likes;
                    self.close_settings();
                    self.switch_tab(SourceTab::Spotify);
                }
                SpResponse::LoginFailed(message) => {
                    if matches!(self.spotify.dialog, Some(SpotifyDialog::Waiting { .. })) {
                        let mut input = TextField::default();
                        input.set(&self.config.spotify_client_id);
                        self.spotify.dialog = Some(SpotifyDialog::ClientId {
                            input,
                            error: Some(message),
                        });
                    } else {
                        self.set_status(message);
                    }
                }
                SpResponse::LoginOver => {
                    if self.spotify.account.is_some() {
                        self.leave_spotify();
                        self.set_status(
                            "The Spotify login has ended. Sign in again in settings (o)",
                        );
                    }
                }
                SpResponse::Songs { request_id, page } => {
                    let state = &mut self.spotify;
                    let error = [&mut state.found, &mut state.likes]
                        .into_iter()
                        .chain(state.open.as_mut().map(|(_, songs)| songs))
                        .find(|list| list.request == Some(request_id))
                        .map(|list| list.take(page));
                    if let Some(error) = error {
                        self.spotify_page_came(error);
                    }
                    if self.play_found == Some(request_id) {
                        self.play_found = None;
                        if self.spotify.section == ScSection::Search {
                            self.spotify_activate();
                        }
                    }
                }
                SpResponse::Playlists { request_id, page } => {
                    if self.spotify.playlists.request == Some(request_id) {
                        let error = self.spotify.playlists.take(page);
                        self.spotify_page_came(error);
                    }
                }
                SpResponse::Found { request_id, list } => {
                    if self.spotify.found.request == Some(request_id) {
                        self.spotify.found = SpList::default();
                        let mut songs = SpList::default();
                        songs.begin(request_id);
                        self.spotify.open = Some((list, songs));
                        self.spotify.section = ScSection::Playlists;
                        self.spotify.top();
                    }
                }
                SpResponse::Player(result) => self.spotify_player_started(result),
                SpResponse::Soloist(result) => self.soloist_installed(result),
            }
        }
    }

    fn spotify_page_came(&mut self, error: Option<String>) {
        if let Some(message) = error {
            self.set_status(&message);
            self.spotify.error = Some(message);
        }
        self.move_spotify_selection(0);
    }

    fn spotify_player_started(&mut self, result: Result<Arc<Link>, String>) {
        self.spotify.starting = false;
        let waiting = self.spotify.waiting.take();
        match result {
            Ok(link) if self.spotify.account.is_some() => {
                self.spotify.link = Some(link);
                if let Some((entry_id, revision, intent)) = waiting
                    && revision == self.queue.revision
                    && let Some(entry) = self.queue.current().filter(|entry| entry.id == entry_id)
                    && let QueueSource::Spotify(song) = &entry.source
                {
                    let (entry, song) = (entry.clone(), song.clone());
                    self.open_spotify_song(&entry, &song, intent);
                }
            }
            Ok(_) => {}
            Err(message) => self.set_status(message),
        }
    }

    fn soloist_installed(&mut self, result: Result<(), String>) {
        match (result, &mut self.spotify.dialog) {
            (Ok(()), dialog) => {
                if matches!(dialog, Some(SpotifyDialog::SoloistKey { .. })) {
                    *dialog = None;
                }
                self.config.spotify_player = SpotifyPlayer::Soloist;
                self.persist_config();
                self.set_status("Soloist is ready: it plays Spotify songs from the next one on");
            }
            (Err(message), Some(SpotifyDialog::SoloistKey { error, busy, .. })) => {
                *busy = false;
                *error = Some(message);
            }
            (Err(message), _) => self.set_status(message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::lyrics::{LyricsRequest, LyricsState};
    use crate::core::spotify::helper::protocol::Command;
    use crate::core::spotify::tests::{FakeSoloist, SECOND, fake_helper, song};
    use crate::core::types::TransportState;
    use crate::ui;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::Instant;

    struct Rig {
        app: App,
        audio: Receiver<AudioCommand>,
        events: Sender<AudioEvent>,
        requests: Receiver<SpRequest>,
        answers: Sender<SpResponse>,
        /// What would be looked up online: nothing for Spotify's songs.
        lyrics: Receiver<LyricsRequest>,
    }

    impl Rig {
        fn new(config: AppConfig) -> Self {
            let (mut app, audio, events) = App::for_test(config);
            let (tell, requests) = crossbeam_channel::unbounded();
            let (answers, responses) = crossbeam_channel::unbounded();
            let (ask, lyrics) = crossbeam_channel::unbounded();
            app.lyrics_req_tx = ask;
            let nowhere = std::env::temp_dir().join("mc-spotify-no-such-folder");
            app.spotify = SpotifyState::over(Folder::new(&nowhere), tell, responses);
            Self {
                app,
                audio,
                events,
                requests,
                answers,
                lyrics,
            }
        }

        fn signed_in(config: AppConfig) -> Self {
            let mut rig = Self::new(config);
            rig.app.spotify.account = Some("listener".into());
            rig
        }

        fn press(&mut self, code: KeyCode) {
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            ui::input::handle_event(&mut self.app, Event::Key(key));
        }

        fn write(&mut self, text: &str) {
            ui::input::handle_event(&mut self.app, Event::Paste(text.into()));
        }

        fn answer(&mut self, response: SpResponse) {
            self.answers.send(response).unwrap();
            self.app.tick(0.0);
        }

        fn screen(&mut self) -> String {
            let mut terminal = Terminal::new(TestBackend::new(130, 40)).unwrap();
            terminal
                .draw(|frame| ui::draw(frame, &mut self.app))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let width = usize::from(buffer.area.width);
            let rows = buffer.content().chunks(width);
            rows.map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
                .collect()
        }

        fn likes(&mut self, names: &[&str]) {
            self.app.spotify.section = ScSection::Likes;
            self.app.switch_tab(SourceTab::Spotify);
            let Ok(SpRequest::Likes { request_id }) = self.requests.try_recv() else {
                panic!("the likes are asked for");
            };
            let page = Answer {
                first: true,
                last: true,
                result: Ok(names.iter().map(|name| song(name)).collect()),
            };
            self.answer(SpResponse::Songs { request_id, page });
        }

        fn opened(&mut self) -> (RequestId, String) {
            loop {
                if let AudioCommand::Open {
                    playable,
                    request_id,
                    ..
                } = self.audio.try_recv().expect("a song is opened")
                {
                    let TrackSource::Spotify { uri, stream, .. } = playable.source else {
                        panic!()
                    };
                    assert!(stream.is_some());
                    return (request_id, uri);
                }
            }
        }

        fn until(&mut self, what: &str, ready: impl Fn(&App) -> bool) {
            let end = Instant::now() + 5 * SECOND;
            while !ready(&self.app) {
                assert!(Instant::now() < end, "{what}");
                self.app.tick(0.0);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn nothing_of_spotify_shows_until_someone_signs_in() {
        let mut rig = Rig::new(AppConfig::default());
        assert!(!rig.screen().contains("3 spotify"));
        rig.press(KeyCode::Char('3'));
        assert_eq!(rig.app.active_tab, SourceTab::Local);
        rig.press(KeyCode::Char('?'));
        assert!(!rig.screen().contains("Spotify login"));
        rig.press(KeyCode::Esc);

        rig.app.open_settings();
        while ui::settings::focused(&rig.app) != ui::settings::SettingsAction::SpotifyAccount {
            rig.press(KeyCode::Tab);
        }
        assert!(rig.screen().contains("Sign in (Premium)"));
        assert!(!rig.screen().contains("Soloist"));
        rig.press(KeyCode::Enter);
        let screen = rig.screen();
        assert!(
            screen.contains("http://127.0.0.1:8898/callback"),
            "{screen}"
        );
        rig.write("not an id");
        rig.press(KeyCode::Enter);
        assert!(rig.screen().contains("32 letters and digits"));
        assert!(rig.requests.try_recv().is_err());
        for _ in 0..9 {
            rig.press(KeyCode::Backspace);
        }
        rig.write(" AB");
        rig.write(&"0".repeat(30));
        rig.press(KeyCode::Enter);
        let Ok(SpRequest::SignIn { client_id, cancel }) = rig.requests.try_recv() else {
            panic!()
        };
        assert_eq!(client_id, format!("ab{}", "0".repeat(30)));
        rig.answer(SpResponse::LoginPage(
            "https://accounts.example/authorize".into(),
        ));
        assert!(rig.screen().contains("https://accounts.example/authorize"));

        rig.answer(SpResponse::LoginFailed(
            "Spotify: access was not allowed".into(),
        ));
        let screen = rig.screen();
        assert!(
            screen.contains("not allowed") && screen.contains(&client_id),
            "{screen}"
        );
        assert!(!cancel.load(Ordering::Acquire));
        rig.press(KeyCode::Enter);
        rig.answer(SpResponse::SignedIn("listener".into()));
        assert_eq!(rig.app.active_tab, SourceTab::Spotify);
        let screen = rig.screen();
        assert!(
            screen.contains("3 spotify") && screen.contains("Spotify: listener"),
            "{screen}"
        );
        rig.press(KeyCode::Char('?'));
        assert!(rig.screen().contains("Spotify login"));
    }

    #[test]
    fn signing_out_takes_everything_away_again() {
        let mut rig = Rig::signed_in(AppConfig::default());
        let (link, _told) = fake_helper();
        rig.app.spotify.set_players(Some(link), None);
        rig.likes(&["one", "two"]);
        rig.press(KeyCode::Enter);
        rig.opened();
        rig.press(KeyCode::Char('L'));
        assert!(rig.screen().contains("Signed in as listener"));
        rig.press(KeyCode::Enter);
        assert!(rig.app.spotify.account.is_some(), "Enter only closes");
        rig.press(KeyCode::Char('L'));
        rig.press(KeyCode::Char('X'));
        assert!(matches!(
            rig.requests.try_iter().last(),
            Some(SpRequest::SignOut)
        ));
        assert!(
            rig.audio
                .try_iter()
                .any(|command| matches!(command, AudioCommand::Stop))
        );
        assert_eq!(rig.app.active_tab, SourceTab::Local);
        assert!(rig.app.queue.current().is_none());
        assert!(!rig.screen().contains("3 spotify"));

        // the same if Spotify ends the login
        let mut rig = Rig::signed_in(AppConfig::default());
        rig.likes(&["one"]);
        rig.answer(SpResponse::LoginOver);
        assert_eq!(rig.app.active_tab, SourceTab::Local);
        assert!(!rig.screen().contains("3 spotify"));
    }

    #[test]
    fn a_song_starts_the_helper_and_the_next_one_is_fetched_ahead() {
        let mut rig = Rig::signed_in(AppConfig::default());
        rig.likes(&["one", "two", "gone"]);
        assert!(rig.screen().contains("Song two"));
        rig.press(KeyCode::Enter);
        rig.press(KeyCode::Enter);
        let started = rig
            .requests
            .try_iter()
            .filter(|r| matches!(r, SpRequest::StartPlayer));
        assert_eq!(
            started.count(),
            1,
            "one helper, however often Enter is pressed"
        );
        assert!(
            rig.audio
                .try_iter()
                .all(|command| !matches!(command, AudioCommand::Open { .. }))
        );

        let (link, told) = fake_helper();
        rig.answer(SpResponse::Player(Ok(link)));
        let (request_id, uri) = rig.opened();
        assert_eq!(uri, "spotify:track:one");
        rig.events.send(AudioEvent::Opened { request_id }).unwrap();
        rig.app.tick(0.0);
        let ahead = told.recv_timeout(5 * SECOND).unwrap();
        assert!(matches!(ahead, Command::Preload { uri } if uri == "spotify:track:two"));

        let track_id = song("one").track_id();
        rig.events
            .send(AudioEvent::Ended {
                track_id,
                request_id,
            })
            .unwrap();
        rig.app.tick(0.0);
        let (request_id, uri) = rig.opened();
        assert_eq!(uri, "spotify:track:two");
        // a refused account is no reason to try every song of the list
        let error = crate::core::audio::decode::DecodeError::Refused("no".into());
        let track_id = song("two").track_id();
        rig.events
            .send(AudioEvent::SourceFailed {
                error,
                request_id,
                track_id,
            })
            .unwrap();
        rig.app.tick(0.0);
        assert!(
            rig.audio
                .try_iter()
                .all(|command| !matches!(command, AudioCommand::Open { .. }))
        );
        rig.press(KeyCode::Delete);
        assert!(rig.screen().contains("in the Spotify app"));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_search_from_outside_plays_the_first_song_only_when_asked_to() {
        use crate::core::media_controls::Command as Media;
        let mut rig = Rig::signed_in(AppConfig::default());
        for play in [false, true] {
            rig.app.media_command(Media::Search {
                query: "words".into(),
                play,
            });
            assert_eq!(rig.app.active_tab, SourceTab::Spotify);
            let Ok(SpRequest::Search {
                request_id, query, ..
            }) = rig.requests.try_recv()
            else {
                panic!("the words are looked up");
            };
            assert_eq!(query, "words");
            let page = Answer {
                first: true,
                last: true,
                result: Ok(vec![song("one"), song("two")]),
            };
            rig.answer(SpResponse::Songs { request_id, page });
            assert!(rig.screen().contains("Song two"));
            assert_eq!(rig.app.queue.current().is_some(), play);
        }
    }

    #[test]
    fn soloist_plays_the_queue_and_mcli_follows() {
        let mut config = AppConfig::default();
        config.spotify_player = SpotifyPlayer::Soloist;
        let mut rig = Rig::signed_in(config);
        let fake = FakeSoloist::start();
        rig.app
            .spotify
            .set_players(None, Some(Soloist::at(fake.address)));
        rig.likes(&["one", "two", "three"]);
        fake.log_in();
        rig.press(KeyCode::Enter);
        assert_eq!(fake.expect("play")["uri"], "spotify:track:one");
        assert!(
            rig.audio
                .try_iter()
                .any(|command| matches!(command, AudioCommand::Stop))
        );
        fake.state("one", "playing", 0);
        rig.until("it plays", |app| {
            app.snapshot.state == TransportState::Playing
                && app
                    .current_track()
                    .is_some_and(|track| track.title == "Song one")
        });
        rig.until("its lyrics are not looked up", |app| {
            matches!(app.lyrics, LyricsState::Unavailable)
        });
        assert!(rig.lyrics.try_recv().is_err());
        rig.press(KeyCode::Char(' '));
        fake.expect("pause");
        fake.state("one", "paused", 5_000);
        rig.until("paused", |app| app.snapshot.state == TransportState::Paused);
        rig.press(KeyCode::Char(' '));
        assert!(fake.expect("play").get("uri").is_none());

        fake.state("one", "playing", 175_000);
        assert_eq!(fake.expect("add_to_queue")["uri"], "spotify:track:two");
        fake.state("two", "playing", 0);
        rig.until("the next song", |app| {
            app.current_track()
                .is_some_and(|track| track.title == "Song two")
                && app
                    .queue
                    .current()
                    .is_some_and(|entry| entry.track_id == song("two").track_id())
        });
        // the end of a song without a handover
        rig.until("the snapshot", |app| {
            app.snapshot.state == TransportState::Playing
        });
        fake.state("two", "idle", 0);
        rig.until("the third", |app| {
            app.queue
                .current()
                .is_some_and(|entry| entry.track_id == song("three").track_id())
        });
        assert_eq!(fake.expect("play")["uri"], "spotify:track:three");

        // a song from another tab: Soloist falls silent
        rig.app.use_player_for(&TrackSource::Local("x".into()));
        fake.expect("pause");
        rig.app.tick(0.0);
        assert!(rig.app.snapshot.track_id.is_none());
    }

    #[test]
    fn soloist_is_offered_with_its_terms_and_used_once_installed() {
        if !soloist::supported() {
            return;
        }
        let mut rig = Rig::signed_in(AppConfig::default());
        rig.app.cycle_spotify_player();
        assert_eq!(
            rig.app.config.spotify_player,
            SpotifyPlayer::BuiltIn,
            "not before its setup"
        );
        let screen = rig.screen();
        assert!(
            screen.contains("developer.spotify.com/dashboard/soloist"),
            "{screen}"
        );
        assert!(screen.contains("terms for Soloist"), "{screen}");
        rig.write("secret-key");
        assert!(!rig.screen().contains("secret-key"));
        rig.press(KeyCode::Enter);
        assert!(
            matches!(rig.requests.try_recv(), Ok(SpRequest::InstallSoloist { key }) if key == "secret-key")
        );
        rig.answer(SpResponse::Soloist(Err("no room".into())));
        assert!(rig.screen().contains("no room"));
        rig.answer(SpResponse::Soloist(Ok(())));
        assert!(rig.app.spotify.dialog.is_none());
        assert_eq!(rig.app.config.spotify_player, SpotifyPlayer::Soloist);
    }
}
