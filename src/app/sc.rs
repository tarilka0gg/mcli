use super::App;
use super::transport::OpenIntent;
use crate::core::queue::{QueueEntryId, QueueSource};
use crate::core::sc::api::{NO_STREAM, ResolvedScAudio};
use crate::core::sc::model::{ScPlaylist, ScSection, ScTrackItem, ScUser};
use crate::core::sc::worker::{ScRequest, ScResponse};
use crate::core::types::{Playable, RequestId, SourceTab, TrackSource};
use crate::core::yt::elsewhere::{Opened, Version};
use crate::ui::text_input::TextField;

pub enum ScAuthDialog {
    TokenInput { input: TextField, status: String },
    AccountMenu,
}

#[derive(Default)]
pub struct ScState {
    pub section: ScSection,
    pub account: Option<ScUser>,
    pub auth_dialog: Option<ScAuthDialog>,
    pub search: TextField,
    pub search_tracks: Vec<ScTrackItem>,
    pub search_busy: bool,
    pub search_req: Option<RequestId>,

    pub likes_tracks: Vec<ScTrackItem>,
    pub likes_loaded: bool,
    pub likes_busy: bool,
    pub likes_req: Option<RequestId>,

    pub playlists: Vec<ScPlaylist>,
    pub playlists_loaded: bool,
    pub playlists_busy: bool,
    pub playlists_req: Option<RequestId>,

    pub open_playlist: Option<(String, String, Vec<ScTrackItem>)>,
    pub playlist_tracks_busy: bool,
    pub playlist_tracks_req: Option<RequestId>,

    pub selected: usize,
    pub scroll: usize,
    pub error: Option<String>,
    pub(super) pending_resolve: Option<(RequestId, QueueEntryId, u64, OpenIntent)>,
    /// The song that plays from YouTube, and the video it is.
    pub(super) from_youtube: Option<(QueueEntryId, String)>,
    pub(super) session_loaded: bool,
}

impl ScState {
    pub fn is_busy(&self) -> bool {
        match self.section {
            ScSection::Search => self.search_busy,
            ScSection::Likes => self.likes_busy,
            ScSection::Playlists => {
                if self.open_playlist.is_some() {
                    self.playlist_tracks_busy
                } else {
                    self.playlists_busy
                }
            }
        }
    }

    pub fn current_tracks(&self) -> Option<&[ScTrackItem]> {
        match self.section {
            ScSection::Search => Some(&self.search_tracks),
            ScSection::Likes => Some(&self.likes_tracks),
            ScSection::Playlists => self
                .open_playlist
                .as_ref()
                .map(|(_, _, tracks)| tracks.as_slice()),
        }
    }

    pub fn visible_len(&self) -> usize {
        if self.section == ScSection::Playlists && self.open_playlist.is_none() {
            self.playlists.len()
        } else {
            self.current_tracks().map_or(0, <[ScTrackItem]>::len)
        }
    }

    /// The song under the cursor, to find it again in a changed list.
    pub(super) fn selected_song(&self) -> Option<String> {
        Some(self.current_tracks()?.get(self.selected)?.id.clone())
    }

    pub(super) fn select_song(&mut self, id: Option<String>) {
        if let Some(id) = id
            && let Some(at) = self
                .current_tracks()
                .and_then(|tracks| tracks.iter().position(|track| track.id == id))
        {
            self.selected = at;
        }
        self.clamp_selection();
    }

    pub fn clamp_selection(&mut self) {
        let len = self.visible_len();
        if len == 0 {
            self.selected = 0;
            self.scroll = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }
}

impl App {
    pub(super) fn init_sc_tab(&mut self) {
        if !self.sc.session_loaded {
            self.sc.session_loaded = true;
            let _ = self.sc_req_tx.send(ScRequest::LoadSession);
            return;
        }
        self.load_sc_section_if_needed();
    }

    /// The worker needs the login before it can change the account; it is
    /// otherwise read when the SoundCloud tab first opens.
    pub(super) fn ensure_sc_session(&mut self) {
        if !self.sc.session_loaded {
            self.sc.session_loaded = true;
            let _ = self.sc_req_tx.send(ScRequest::LoadSession);
        }
    }

    pub fn set_sc_section(&mut self, section: ScSection) {
        if self.sc.section == section {
            if section == ScSection::Playlists && self.sc.open_playlist.is_some() {
                self.sc.open_playlist = None;
                self.sc.selected = 0;
                self.sc.scroll = 0;
            }
            return;
        }
        self.sc.section = section;
        self.sc.selected = 0;
        self.sc.scroll = 0;
        self.sc.error = None;
        self.load_sc_section_if_needed();
    }

    pub fn sc_refresh(&mut self) {
        self.sc.error = None;
        match self.sc.section {
            ScSection::Search => {
                if !self.sc.search.as_str().trim().is_empty() {
                    self.submit_sc_search();
                }
            }
            ScSection::Likes => {
                self.sc.likes_loaded = false;
                self.request_sc_likes();
            }
            ScSection::Playlists => {
                if let Some((id, title, _)) = self.sc.open_playlist.clone() {
                    self.request_sc_playlist_tracks(id, title);
                } else {
                    self.sc.playlists_loaded = false;
                    self.request_sc_playlists();
                }
            }
        }
    }

    fn load_sc_section_if_needed(&mut self) {
        match self.sc.section {
            ScSection::Search => {}
            ScSection::Likes => {
                if self.sc.account.is_some() && !self.sc.likes_loaded && !self.sc.likes_busy {
                    self.request_sc_likes();
                }
            }
            ScSection::Playlists => {
                if self.sc.account.is_some() && !self.sc.playlists_loaded && !self.sc.playlists_busy
                {
                    self.request_sc_playlists();
                }
            }
        }
    }

    pub fn move_sc_selection(&mut self, delta: isize) {
        let len = self.sc.visible_len();
        if len == 0 {
            self.sc.selected = 0;
            return;
        }
        let max_idx = len - 1;
        self.sc.selected = (self.sc.selected as isize + delta).clamp(0, max_idx as isize) as usize;
    }

    pub fn sc_back(&mut self) {
        if self.sc.section == ScSection::Playlists && self.sc.open_playlist.is_some() {
            self.sc.open_playlist = None;
            self.sc.selected = 0;
            self.sc.scroll = 0;
        }
    }

    pub fn submit_sc_search(&mut self) {
        let query = self.sc.search.as_str().trim().to_string();
        if query.is_empty() {
            return;
        }
        self.sc.selected = 0;
        self.sc.scroll = 0;
        self.sc.error = None;
        if self.sc.section == ScSection::Playlists
            && !query.starts_with("http://")
            && !query.starts_with("https://")
        {
            self.sc.open_playlist = None;
            self.sc.playlists_busy = true;
            let request_id = self.alloc_req();
            self.sc.playlists_req = Some(request_id);
            let _ = self
                .sc_req_tx
                .send(ScRequest::SearchPlaylists { request_id, query });
            return;
        }
        self.sc.section = ScSection::Search;
        self.sc.search_busy = true;
        let request_id = self.alloc_req();
        self.sc.search_req = Some(request_id);
        let _ = self
            .sc_req_tx
            .send(ScRequest::SearchTracks { request_id, query });
    }

    fn request_sc_likes(&mut self) {
        if self.sc.account.is_none() {
            self.sc.error = Some("Log in to SoundCloud (L) to open likes".into());
            return;
        }
        let request_id = self.alloc_req();
        self.sc.likes_busy = true;
        self.sc.likes_req = Some(request_id);
        let _ = self.sc_req_tx.send(ScRequest::LoadLikes { request_id });
    }

    fn request_sc_playlists(&mut self) {
        if self.sc.account.is_none() {
            self.sc.error = Some(
                "Log in to SoundCloud (L) for your playlists, or press / to search playlists"
                    .into(),
            );
            return;
        }
        let request_id = self.alloc_req();
        self.sc.playlists_busy = true;
        self.sc.playlists_req = Some(request_id);
        let _ = self
            .sc_req_tx
            .send(ScRequest::LoadUserPlaylists { request_id });
    }

    fn request_sc_playlist_tracks(&mut self, playlist_id: String, title: String) {
        let request_id = self.alloc_req();
        self.sc.playlist_tracks_busy = true;
        self.sc.playlist_tracks_req = Some(request_id);
        self.sc.open_playlist = Some((playlist_id.clone(), title.clone(), Vec::new()));
        self.sc.selected = 0;
        self.sc.scroll = 0;
        let _ = self.sc_req_tx.send(ScRequest::LoadPlaylistTracks {
            request_id,
            playlist_id,
            title,
        });
    }

    pub fn sc_activate(&mut self) {
        if self.sc.section == ScSection::Playlists && self.sc.open_playlist.is_none() {
            if let Some(pl) = self.sc.playlists.get(self.sc.selected).cloned() {
                self.request_sc_playlist_tracks(pl.id, pl.title);
            }
            return;
        }
        let Some(tracks) = self.sc.current_tracks().map(|slice| slice.to_vec()) else {
            return;
        };
        if tracks.is_empty() {
            return;
        }
        let start = self.sc.selected.min(tracks.len() - 1);
        let entries: Vec<_> = tracks
            .into_iter()
            .map(|item| (item.track_id(), QueueSource::SoundCloud(item)))
            .collect();
        self.start_queue(entries, Some(start));
    }

    pub(super) fn resolve_sc_current(
        &mut self,
        entry_id: QueueEntryId,
        item: &ScTrackItem,
        intent: OpenIntent,
    ) {
        let version = if self.config.locked_from_youtube {
            Version::Any
        } else {
            Version::SoundCloudOnly
        };
        self.sc.from_youtube = None;
        self.ask_for_sc_song(entry_id, item, version, intent);
        self.set_status(format!("SoundCloud: loading '{}'…", item.title));
    }

    pub(super) fn ask_for_sc_song(
        &mut self,
        entry_id: QueueEntryId,
        item: &ScTrackItem,
        version: Version,
        intent: OpenIntent,
    ) {
        let request_id = self.alloc_req();
        self.sc.pending_resolve = Some((request_id, entry_id, self.queue.revision, intent));
        let _ = self.sc_req_tx.send(ScRequest::ResolveTrack {
            request_id,
            item: item.clone(),
            version,
        });
    }

    pub fn open_sc_auth_dialog(&mut self) {
        self.hitboxes.invalidate();
        self.search_focused = false;
        if self.sc.account.is_some() {
            self.sc.auth_dialog = Some(ScAuthDialog::AccountMenu);
        } else {
            self.sc.auth_dialog = Some(ScAuthDialog::TokenInput {
                input: TextField::default(),
                status: "Paste oauth_token, a space, oauth_refresh_token (soundcloud.com cookies), Enter".into(),
            });
        }
    }

    pub fn submit_sc_auth_dialog(&mut self) {
        enum Action {
            SignIn(String),
            SignOut,
            None,
        }
        let action = match &mut self.sc.auth_dialog {
            Some(ScAuthDialog::TokenInput { input, status }) => {
                let token = input.as_str().trim().to_string();
                *status = "Checking SoundCloud token…".into();
                Action::SignIn(token)
            }
            Some(ScAuthDialog::AccountMenu) => Action::SignOut,
            None => Action::None,
        };
        match action {
            Action::SignIn(token) => {
                let _ = self.sc_req_tx.send(ScRequest::SignInWithToken { token });
            }
            Action::SignOut => {
                let _ = self.sc_req_tx.send(ScRequest::SignOut);
                self.sc.auth_dialog = None;
                self.hitboxes.invalidate();
            }
            Action::None => {}
        }
    }

    pub fn close_sc_auth_dialog(&mut self) {
        self.sc.auth_dialog = None;
        self.hitboxes.invalidate();
    }

    pub(super) fn poll_sc(&mut self) {
        while let Ok(response) = self.sc_res_rx.try_recv() {
            match response {
                ScResponse::SessionRestored(user) => {
                    self.sc.account = user;
                    if self.active_tab == SourceTab::SoundCloud {
                        self.load_sc_section_if_needed();
                    }
                }
                ScResponse::SignedIn(user) => {
                    let name = user.username.clone();
                    self.sc.account = Some(user);
                    self.sc.auth_dialog = None;
                    self.sc.error = None;
                    self.sc.likes_loaded = false;
                    self.sc.playlists_loaded = false;
                    self.hitboxes.invalidate();
                    self.set_status(format!("SoundCloud: logged in as {name}"));
                    if self.active_tab == SourceTab::SoundCloud {
                        self.load_sc_section_if_needed();
                    }
                }
                ScResponse::SignedOut => {
                    self.sc.account = None;
                    self.sc.likes_tracks.clear();
                    self.sc.likes_loaded = false;
                    self.sc.playlists.clear();
                    self.sc.playlists_loaded = false;
                    self.sc.open_playlist = None;
                    self.sc.clamp_selection();
                    self.set_status("SoundCloud: logged out");
                }
                ScResponse::AuthError(message) => {
                    if let Some(ScAuthDialog::TokenInput { status, .. }) = &mut self.sc.auth_dialog
                    {
                        *status = message;
                    } else {
                        self.set_status(message);
                    }
                }
                ScResponse::SearchTracksResults { request_id, result } => {
                    if self.sc.search_req != Some(request_id) {
                        continue;
                    }
                    self.sc.search_busy = false;
                    match result {
                        Ok(tracks) => {
                            self.sc.error = None;
                            self.sc.search_tracks = tracks;
                            self.sc.selected = 0;
                            self.sc.scroll = 0;
                        }
                        Err(err) => {
                            self.sc.error = Some(err.clone());
                            self.set_status(err);
                        }
                    }
                    if self.play_found == Some(request_id) {
                        self.play_found = None;
                        if self.sc.error.is_none() && self.sc.section == ScSection::Search {
                            self.sc_activate();
                        }
                    }
                }
                ScResponse::LikesResults { request_id, result } => {
                    if self.sc.likes_req != Some(request_id) {
                        continue;
                    }
                    self.sc.likes_busy = false;
                    match result {
                        Ok(tracks) => {
                            self.sc.error = None;
                            self.sc.likes_loaded = true;
                            let selected = self.sc.selected_song();
                            self.sc.likes_tracks = tracks;
                            self.order_sc_lists();
                            self.sc.select_song(selected);
                        }
                        Err(err) => {
                            self.sc.error = Some(err.clone());
                            self.set_status(err);
                        }
                    }
                }
                ScResponse::PlaylistsResults { request_id, result } => {
                    if self.sc.playlists_req != Some(request_id) {
                        continue;
                    }
                    self.sc.playlists_busy = false;
                    match result {
                        Ok(playlists) => {
                            self.sc.error = None;
                            self.sc.playlists_loaded = true;
                            self.sc.playlists = playlists;
                            self.sc.clamp_selection();
                        }
                        Err(err) => {
                            self.sc.error = Some(err.clone());
                            self.set_status(err);
                        }
                    }
                }
                ScResponse::PlaylistTracksResults {
                    request_id,
                    playlist_id,
                    title,
                    result,
                } => {
                    if self.sc.playlist_tracks_req != Some(request_id) {
                        continue;
                    }
                    self.sc.playlist_tracks_busy = false;
                    match result {
                        Ok(tracks) => {
                            self.sc.error = None;
                            self.sc.open_playlist = Some((playlist_id, title, tracks));
                            self.order_sc_lists();
                            self.sc.selected = 0;
                            self.sc.scroll = 0;
                        }
                        Err(err) => {
                            self.sc.error = Some(err.clone());
                            self.set_status(err);
                        }
                    }
                }
                ScResponse::SongEdited {
                    id,
                    title,
                    item,
                    edit,
                    places,
                    result,
                } => self.song_edited(id, title, item, edit, places, result),
                ScResponse::TrackResolved {
                    request_id,
                    item,
                    result,
                } => {
                    let Some((pending_req, entry_id, revision, intent)) = self.sc.pending_resolve
                    else {
                        continue;
                    };
                    if pending_req != request_id {
                        continue;
                    }
                    self.sc.pending_resolve = None;
                    if revision != self.queue.revision {
                        continue;
                    }
                    let Some(entry) = self.queue.current().cloned() else {
                        continue;
                    };
                    if entry.id != entry_id {
                        continue;
                    }
                    let meta = match result {
                        Ok(Opened::SoundCloud(ResolvedScAudio::Stream { url, ext, codec })) => {
                            item.to_stream_meta(url, ext, codec)
                        }
                        Ok(Opened::SoundCloud(ResolvedScAudio::CachedFile { path, ext, codec })) => {
                            item.to_cached_meta(path, ext, codec)
                        }
                        Ok(Opened::YouTube { song, stream, why }) => {
                            // the name and the cover stay SoundCloud's
                            let found = song.to_meta(stream);
                            self.sc.from_youtube = Some((entry_id, song.id));
                            let why = why.strip_prefix(NO_STREAM).unwrap_or(&why);
                            self.set_status(format!(
                                "From YouTube: {} — {} · y: another version · SoundCloud{why}",
                                song.artist, song.title
                            ));
                            let mut meta = item.to_stream_meta(String::new(), found.container, found.codec);
                            if let (
                                TrackSource::HttpVod { url, headers, .. },
                                TrackSource::HttpVod { url: address, headers: with, .. },
                            ) = (&mut meta.source, found.source)
                            {
                                (*url, *headers) = (address, with);
                            }
                            meta.bitrate_kbps = found.bitrate_kbps;
                            meta.duration_ms = found.duration_ms.or(meta.duration_ms);
                            meta
                        }
                        Err(message) => {
                            self.song_has_no_sound(message);
                            continue;
                        }
                    };
                    let playable = Playable::from(&meta);
                    self.pending_stream_meta = Some(meta);
                    self.send_playable(&entry, playable, intent);
                }
            }
        }
    }
}
