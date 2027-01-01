#[cfg(target_os = "linux")]
mod again;
mod background;
pub mod local;
mod play_next;
pub mod playlists;
pub mod sc;
mod songs;
pub mod spotify;
pub mod subsonic;
mod transport;
mod up_next;
pub mod youtube;

use self::local::{LocalRow, LocalState};
use self::sc::ScState;
use self::spotify::SpotifyState;
use self::subsonic::SubState;
use self::youtube::YtState;
use self::transport::Transport;
use crate::config::{
    AppConfig, LibraryOrigin, StartupLibrary, library_cache_path, load_config, normalize_roots,
    resolve_startup_library, suggested_music_folders,
};
use crate::core::art::{ArtLoaded, ArtRequest, CoverRenderer, CoverTexture, spawn_art_worker};
use crate::core::audio::AudioEngine;
use crate::core::audio::shared::list_output_devices;
use crate::core::diagnostics::redact;
use crate::core::fft::AudioAnalyzer;
use crate::core::library::{LibraryEvent, index::deduplicate_roots};
use crate::core::lyrics::{LyricsLoaded, LyricsRequest, LyricsState, spawn_lyrics_worker};
use crate::core::queue::QueueState;
use crate::core::types::{
    AudioCommand, AudioEvent, PlaybackSnapshot, PlayerView, RequestId, SortDir,
    SortField, SourceTab, TrackId, TrackMeta, TrackSource, TransportState,
};
use crate::core::{audio::eq::EqSettings, discord_rpc::DiscordPresence};
use crate::ui::hitboxes::HitboxRegistry;
use crate::ui::settings::SettingsState;
use crate::ui::text_input::TextField;
use crossbeam_channel::{Receiver, Sender};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub struct PendingDevice {
    request_id: RequestId,
    pub device: Option<String>,
}

#[cfg(test)]
#[derive(Default)]
enum ConfigTestTarget {
    #[default]
    Normal,
    InMemory,
    File(PathBuf),
}

struct LibraryStartup {
    library: StartupLibrary,
    presets: Vec<(String, PathBuf)>,
    explicit_paths: bool,
    /// Why the paths from the command line were not used.
    notice: Option<String>,
}

pub struct App {
    pub config: AppConfig,
    saved_config: AppConfig,
    pub config_save_error: Option<String>,
    pub audio: AudioEngine,
    pub snapshot: PlaybackSnapshot,
    pub analyzer: AudioAnalyzer,
    pub cover: CoverRenderer,
    pub graphics: crate::ui::terminal_graphics::GraphicsManager,
    pub art_req_tx: Sender<ArtRequest>,
    pub art_res_rx: Receiver<ArtLoaded>,
    /// Cover URL of the playing track for MPRIS.
    pub art_url: Option<String>,
    pub loaded_art_track: Option<TrackId>,
    art_track: Option<TrackId>,
    terminal_compatibility: bool,

    pub lyrics: LyricsState,
    pub lyrics_req_tx: Sender<LyricsRequest>,
    pub lyrics_res_rx: Receiver<LyricsLoaded>,
    pub loaded_lyrics_track: Option<TrackId>,
    lyrics_revision: u64,
    pub lyrics_scroll: usize,
    pub(crate) lyrics_attachment: Option<crate::ui::lyrics_attachment::Dialog>,
    pub view_mode: PlayerView,
    pub zen_hands: bool,

    pub library_rx: Receiver<LibraryEvent>,
    pub scan_cancel: Arc<AtomicBool>,
    pub scanning: bool,
    animate_until: Option<Instant>,
    pub scanned_count: usize,
    pub roots: Vec<PathBuf>,
    library_startup: Receiver<LibraryStartup>,

    pub tracks_by_id: HashMap<TrackId, TrackMeta>,
    pub all_tracks: Vec<TrackMeta>,
    pub visible_ids: Vec<TrackId>,
    pub local_rows: Vec<LocalRow>,
    pub local: LocalState,
    marks: crate::core::marks::Marks,
    pub playlists: playlists::PlaylistState,
    pub selected_idx: usize,
    pub list_scroll: usize,

    pub queue: QueueState,
    transport: Transport,
    pub up_next: up_next::UpNext,
    pub sc: ScState,
    sc_req_tx: Sender<crate::core::sc::worker::ScRequest>,
    pub spotify: SpotifyState,
    pub yt: YtState,
    pub sub: SubState,
    savers: crate::core::autosave::Savers,
    sc_res_rx: Receiver<crate::core::sc::worker::ScResponse>,
    pending_stream_meta: Option<TrackMeta>,

    pub active_tab: SourceTab,
    pub search_focused: bool,
    /// Repeat mode to go back to when `l` turns looping off.
    pub loop_from: Option<crate::core::types::RepeatMode>,
    pub show_help: bool,
    pub show_settings: bool,
    pub show_folder_picker: bool,
    pub folder_input: TextField,
    pub folder_presets: Vec<(String, PathBuf)>,
    pub folder_preset_idx: usize,
    pub audio_devices: Vec<String>,
    pub settings: SettingsState,
    pub pending_device: Option<PendingDevice>,

    pub stream_now_playing: Option<TrackMeta>,
    discord: DiscordPresence,

    pub status_msg: Option<(String, Instant)>,
    pub audio_output_error: Option<String>,
    pub background_diagnostics: Vec<String>,
    media_seek_serial: u64,
    /// The search whose first song is to be played.
    play_found: Option<RequestId>,
    pub hitboxes: HitboxRegistry,
    pub should_quit: bool,

    next_req_id: RequestId,
    #[cfg(test)]
    test_config: ConfigTestTarget,
}

impl App {
    /// `before`: what the version had that this one takes the place of.
    pub fn new(
        cli_paths: Vec<PathBuf>,
        terminal_compatibility: bool,
        before: Option<&serde_json::Value>,
    ) -> Result<Self, String> {
        let (mut config, config_error) = load_config();
        let spotify_account = SpotifyState::saved_account(&crate::config::app_data_dir());
        let yt_account = YtState::saved_account(&crate::config::app_data_dir());
        let sub_login = SubState::saved_login(&crate::config::app_data_dir());
        let signed_out = match config.active_tab {
            SourceTab::Spotify => spotify_account.is_none(),
            SourceTab::YouTube => yt_account.is_none(),
            SourceTab::Subsonic => sub_login.is_none(),
            SourceTab::Local | SourceTab::SoundCloud => false,
        };
        if signed_out {
            config.active_tab = SourceTab::Local;
        }
        let (startup_tx, library_startup) = crossbeam_channel::bounded(1);
        let startup_config = config.clone();
        std::thread::Builder::new()
            .name("library-startup".into())
            .spawn(move || {
                let mut library = resolve_startup_library(&cli_paths, &startup_config);
                let mut notice = None;
                // A mistyped path falls back to the saved or default Music folder
                // instead of the folder picker; the error is shown in the status line.
                if !cli_paths.is_empty()
                    && let StartupLibrary::NeedsPicker(Some(message)) = &library
                {
                    let fallback = resolve_startup_library(&[], &startup_config);
                    if matches!(fallback, StartupLibrary::Ready { .. }) {
                        notice = Some(message.clone());
                        library = fallback;
                    }
                }
                if let StartupLibrary::Ready { roots, .. } = &mut library {
                    *roots = deduplicate_roots(std::mem::take(roots));
                }
                let _ = startup_tx.send(LibraryStartup {
                    explicit_paths: !cli_paths.is_empty() && notice.is_none(),
                    library,
                    presets: suggested_music_folders(),
                    notice,
                });
            })
            .map_err(|error| format!("Could not check folders: {error}"))?;
        let (audio, analysis_cons, out_rate) = AudioEngine::start(
            config.volume,
            config.audio_device.clone(),
        )?;
        let mut app = Self::with_audio(config, audio, AudioAnalyzer::new(analysis_cons, out_rate));
        let _ = app
            .audio
            .cmd_tx
            .send(AudioCommand::SetEqualizer(app.config.equalizer));
        app.spotify.account = spotify_account;
        app.yt.account = yt_account;
        app.sub.login = sub_login;
        app.refresh_discord();
        app.terminal_compatibility = terminal_compatibility;
        app.library_startup = library_startup;
        app.config_save_error = config_error;
        app.local.download_dir = Some(crate::config::app_data_dir().join("downloads"));
        app.local.cache_path = Some(library_cache_path());
        app.marks = crate::core::marks::Marks::load(
            crate::config::app_data_dir().join(crate::core::marks::FILE),
        );
        app.playlists = playlists::PlaylistState::load(
            crate::config::app_data_dir().join("imported-playlists.json"),
        );
        #[cfg(target_os = "linux")]
        if let Some(before) = before {
            app.go_on_with(before);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = before;
        app.initialize_active_tab();
        Ok(app)
    }

    fn finish_library_startup(&mut self, startup: LibraryStartup) {
        self.folder_presets = startup.presets;
        if let Some(notice) = startup.notice {
            self.set_status(notice);
        }
        // A folder selected while discovery was running takes priority.
        if self.local.generation != 0 {
            return;
        }
        let persist = match startup.library {
            StartupLibrary::Ready { roots, origin } => {
                self.roots = roots;
                origin != LibraryOrigin::Saved
            }
            StartupLibrary::SingleFile(path) => {
                self.roots = vec![path];
                false
            }
            StartupLibrary::NeedsPicker(message) => {
                self.show_folder_picker |=
                    self.active_tab == SourceTab::Local || startup.explicit_paths;
                if let Some(message) = message {
                    self.set_status(message);
                }
                false
            }
        };
        self.start_library_scan();
        if persist {
            self.persist_library_roots();
        }
    }

    fn with_audio(config: AppConfig, audio: AudioEngine, analyzer: AudioAnalyzer) -> Self {
        let snapshot = audio.snapshot();
        let (art_req_tx, art_res_rx) = spawn_art_worker();
        let (lyrics_req_tx, lyrics_res_rx) = spawn_lyrics_worker();
        let (sc_req_tx, sc_res_rx) =
            crate::core::sc::worker::spawn_sc_worker(crate::config::app_data_dir());
        Self {
            saved_config: config.clone(),
            zen_hands: config.zen_hands,
            active_tab: config.active_tab,
            view_mode: *config.clone().view(),
            local: LocalState::new(config.local_view),
            marks: Default::default(),
            playlists: playlists::PlaylistState::default(),
            sc: ScState::default(),
            sc_req_tx,
            sc_res_rx,
            spotify: SpotifyState::new(crate::config::app_data_dir()),
            yt: YtState::new(crate::config::app_data_dir()),
            sub: SubState::new(crate::config::app_data_dir()),
            savers: crate::core::autosave::spawn_savers(crate::config::app_data_dir()),
            config,
            config_save_error: None,
            audio,
            snapshot,
            analyzer,
            cover: CoverRenderer::new(),
            graphics: Default::default(),
            art_req_tx,
            art_res_rx,
            art_url: None,
            loaded_art_track: None,
            art_track: None,
            terminal_compatibility: false,
            lyrics: LyricsState::Idle,
            lyrics_req_tx,
            lyrics_res_rx,
            loaded_lyrics_track: None,
            lyrics_revision: 0,
            lyrics_scroll: 0,
            lyrics_attachment: None,
            library_rx: crossbeam_channel::never(),
            scan_cancel: Arc::new(AtomicBool::new(false)),
            scanning: false,
            animate_until: None,
            scanned_count: 0,
            roots: Vec::new(),
            library_startup: crossbeam_channel::never(),
            tracks_by_id: HashMap::new(),
            all_tracks: Vec::new(),
            visible_ids: Vec::new(),
            local_rows: Vec::new(),
            selected_idx: 0,
            list_scroll: 0,
            queue: QueueState::default(),
            transport: Transport::default(),
            up_next: Default::default(),
            pending_stream_meta: None,
            search_focused: false,
            loop_from: None,
            show_help: false,
            show_settings: false,
            show_folder_picker: false,
            folder_input: TextField::default(),
            folder_presets: Vec::new(),
            folder_preset_idx: 0,
            audio_devices: Vec::new(),
            settings: SettingsState::default(),
            pending_device: None,
            stream_now_playing: None,
            discord: DiscordPresence::default(),
            status_msg: None,
            audio_output_error: None,
            background_diagnostics: Vec::new(),
            media_seek_serial: 0,
            play_found: None,
            hitboxes: HitboxRegistry::default(),
            should_quit: false,
            next_req_id: 1,
            #[cfg(test)]
            test_config: ConfigTestTarget::Normal,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        config: AppConfig,
    ) -> (Self, Receiver<AudioCommand>, Sender<AudioEvent>) {
        use ringbuf::traits::Split;
        let (audio, commands, events) = AudioEngine::for_test(config.volume);
        let (_, analysis) = ringbuf::HeapRb::new(16384).split();
        let mut app = Self::with_audio(config, audio, AudioAnalyzer::new(analysis, 48_000));
        app.test_config = ConfigTestTarget::InMemory;
        // no lookups online, and nothing in the user's own lyrics cache
        app.lyrics_req_tx = crossbeam_channel::bounded(1).0;
        app.savers = crate::core::autosave::Savers {
            played: crossbeam_channel::bounded(1).0,
            sync: crossbeam_channel::bounded(1).0,
            events: crossbeam_channel::bounded(1).1,
            at_work: Default::default(),
        };
        (app, commands, events)
    }

    fn persist_config(&mut self) {
        if self.saved_config == self.config {
            return;
        }
        let save = || crate::config::save_config_changes(&self.saved_config, &self.config);
        #[cfg(not(test))]
        let result = save();
        #[cfg(test)]
        let result = match &self.test_config {
            ConfigTestTarget::File(path) => {
                crate::config::write_config_changes(path, &self.saved_config, &self.config)
            }
            ConfigTestTarget::InMemory => Ok(()),
            ConfigTestTarget::Normal => save(),
        };
        match result {
            Ok(()) => {
                self.saved_config = self.config.clone();
                self.config_save_error = None;
            }
            Err(error) => {
                self.config_save_error = Some(format!("Could not save settings: {error}"));
            }
        }
    }

    fn persist_library_roots(&mut self) {
        self.config.library_roots.clone_from(&self.roots);
        self.persist_config();
    }

    fn alloc_req(&mut self) -> RequestId {
        let id = self.next_req_id;
        self.next_req_id += 1;
        id
    }

    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = Some((redact(&msg.into()), Instant::now()));
    }

    pub fn current_track(&self) -> Option<&TrackMeta> {
        let tid = self.snapshot.track_id?;
        if let Some(local) = self.local_track(tid) {
            return Some(local);
        }
        if let Some(entry) = self.queue.current()
            && entry.track_id == tid
            && let crate::core::queue::QueueSource::ImportedLocal(meta) = &entry.source
        {
            return Some(meta);
        }
        if let Some(ref stream) = self.stream_now_playing
            && stream.id == tid
        {
            return Some(stream);
        }
        None
    }

    /// How long the main loop may wait for input before drawing again:
    /// ~30 fps while anything moves, slow when the screen is static.
    pub fn frame_interval(&self) -> std::time::Duration {
        let moving = matches!(
            self.snapshot.state,
            TransportState::Playing | TransportState::Buffering
        ) || self.cover.angular_vel.abs() > 1e-3
            || self.cover.transition_t < 1.0
            || self.scanning;
        if moving
            || self
                .animate_until
                .is_some_and(|until| Instant::now() < until)
        {
            std::time::Duration::from_millis(33)
        } else {
            std::time::Duration::from_millis(250)
        }
    }

    /// Keeps the full frame rate for a moment, e.g. while the visualizer decays.
    pub fn keep_animating(&mut self) {
        self.animate_until = Some(Instant::now() + std::time::Duration::from_millis(1500));
    }

    pub fn tick(&mut self, dt_secs: f32) {
        if let Ok(startup) = self.library_startup.try_recv() {
            self.finish_library_startup(startup);
        }
        self.poll_sc();
        self.poll_spotify();
        self.poll_youtube();
        self.poll_subsonic();
        self.poll_playlist_import();
        self.snapshot = self.player_snapshot();
        self.refresh_pause_request();
        self.follow_song();
        self.follow_listening();
        let mut refresh_library = false;
        while let Ok(event) = self.savers.events.try_recv() {
            match event {
                crate::core::autosave::SaveEvent::Status(text) => self.set_status(text),
                crate::core::autosave::SaveEvent::Saved(path) => {
                    refresh_library |= self.index_download(&path);
                }
            }
        }
        if refresh_library {
            self.reindex_library();
        }

        if let Some((_, ts)) = &self.status_msg
            && ts.elapsed().as_secs() >= 5
        {
            self.status_msg = None;
        }

        // Drain audio events
        while let Some(evt) = self.next_audio_event() {
            match evt {
                AudioEvent::Opened { request_id, .. } => self.handle_opened(request_id),
                AudioEvent::TrackChanged {
                    track_id,
                    transition,
                    ..
                } => {
                    if self.handle_gapless(transition, track_id) {
                        self.prime_next_track();
                    }
                }
                AudioEvent::Ended {
                    track_id,
                    request_id,
                } => self.handle_end_event(request_id, track_id),
                AudioEvent::SourceFailed {
                    error,
                    request_id,
                    track_id,
                    ..
                } => self.handle_source_failed(error, request_id, track_id),
                AudioEvent::Error { message, .. } => {
                    self.set_status(message);
                }
                AudioEvent::SeekCompleted {
                    request_id,
                    actual_ms,
                } => self.handle_seek_completed(request_id, actual_ms),
                AudioEvent::DeviceConfirmed {
                    request_id,
                    format,
                    analysis,
                } => {
                    self.finish_device_switch(request_id, Some(format), Some(analysis), None);
                }
                AudioEvent::DeviceFailed {
                    request_id,
                    active,
                    analysis,
                    message,
                } => {
                    self.finish_device_switch(request_id, active, analysis, Some(message));
                }
                AudioEvent::OutputRecovered {
                    format,
                    analysis,
                    reason,
                } => {
                    self.audio_output_error = None;
                    self.analyzer = AudioAnalyzer::new(analysis, format.sample_rate);
                    self.snapshot.output_format = Some(format.clone());
                    self.set_status(format!(
                        "{reason} · system output: {}",
                        format.device_name
                    ));
                    self.refresh_prime_after_output_change();
                }
                AudioEvent::OutputUnavailable(reason) => self.show_output_unavailable(&reason),
            }
        }

        let is_playing = self.snapshot.state == TransportState::Playing;
        self.cover
            .update(dt_secs, is_playing, self.config.cover_mode);

        if self.art_track != self.snapshot.track_id {
            self.art_track = self.snapshot.track_id;
            self.loaded_art_track = None;
            self.graphics.invalidate();
            self.cover.set_texture(
                Arc::new(CoverTexture::procedural(self.art_track.unwrap_or(42))),
                false,
            );
        }
        if let Some(tid) = self.art_track
            && self.loaded_art_track != Some(tid)
            && let Some(meta) = self.current_track()
            && self
                .art_req_tx
                .try_send(ArtRequest {
                    track_id: tid,
                    source: meta.source.clone(),
                })
                .is_ok()
        {
            self.loaded_art_track = Some(tid);
        }

        // Apply loaded artwork if it matches the currently playing track
        while let Ok(loaded) = self.art_res_rx.try_recv() {
            if self.art_track == Some(loaded.track_id) {
                self.art_url = loaded.art_url;
                self.graphics.invalidate();
                self.cover
                    .set_texture(loaded.texture, self.config.transition_particles);
            }
        }

        if self.loaded_lyrics_track != self.snapshot.track_id {
            // stays empty until the song's name is known, a little after its id
            self.loaded_lyrics_track = None;
            self.lyrics_scroll = 0;
            self.lyrics_revision = self.lyrics_revision.wrapping_add(1);
            if let Some(meta) = self.current_track().cloned() {
                self.loaded_lyrics_track = Some(meta.id);
                // Spotify does not allow looking up its songs elsewhere
                if matches!(meta.source, TrackSource::Spotify { .. }) {
                    self.lyrics = LyricsState::Unavailable;
                } else {
                    self.lyrics = LyricsState::Loading;
                    let _ = self.lyrics_req_tx.try_send(LyricsRequest {
                        revision: self.lyrics_revision,
                        track_id: meta.id,
                        source: meta.source,
                        artist: meta.artist,
                        title: meta.title,
                        album: meta.album,
                        duration_ms: meta.duration_ms,
                    });
                }
            } else {
                self.lyrics = LyricsState::Idle;
            }
        }

        // Apply loaded lyrics only if they still match the current track
        while let Ok(loaded) = self.lyrics_res_rx.try_recv() {
            if self.loaded_lyrics_track == Some(loaded.track_id)
                && self.lyrics_revision == loaded.revision
            {
                self.lyrics = loaded.state.with_breaks(self.track_length());
            }
        }
        crate::ui::lyrics_attachment::poll(self);
        self.discord.update(&self.snapshot, self.current_track());

        self.analyzer.update(dt_secs, is_playing);
        if is_playing {
            self.keep_animating();
        }

        self.drain_library_events();
    }

    fn drain_library_events(&mut self) {
        let mut dirty = false;
        while let Ok(event) = self.library_rx.try_recv() {
            dirty |= self.apply_library_event(event);
        }
        if dirty {
            self.reindex_library();
        }
    }

    /// The cursor goes to this local track, or else to another copy of the
    /// song. `false`: it is not in the list shown.
    fn select_track_in_list(&mut self, id: TrackId) -> bool {
        let selected = if let Some(slot) = self.queue.original_slot_for_local(&self.visible_ids)
            && self.visible_ids.get(slot) == Some(&id)
        {
            self.local_rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.track.is_some())
                .nth(slot)
                .map(|(idx, _)| idx)
        } else if self
            .local_rows
            .get(self.selected_idx)
            .is_some_and(|row| row.track == Some(id))
        {
            Some(self.selected_idx)
        } else {
            self.local_rows
                .iter()
                .position(|row| row.track == Some(id))
                .or_else(|| self.row_of_song(&self.local_rows, id))
        };
        if let Some(idx) = selected {
            self.selected_idx = idx;
        }
        selected.is_some()
    }

    /// The row with a copy of this song: only one of its files is listed.
    fn row_of_song(&self, rows: &[LocalRow], id: TrackId) -> Option<usize> {
        use crate::core::marks::song_key;
        let key = song_key(self.local_track(id)?);
        rows.iter().position(|row| {
            row.track
                .and_then(|id| self.local_track(id))
                .is_some_and(|track| song_key(track) == key)
        })
    }

    /// The cursor goes to the song that plays, in the list of its tab as it is
    /// shown now. `false`: it is not in there.
    fn select_playing(&mut self) -> bool {
        use crate::core::queue::QueueSource;
        /// (a list may have a song twice: not away from the one selected)
        fn select<T>(items: &[T], selected: &mut usize, playing: impl Fn(&T) -> bool) -> bool {
            if items.get(*selected).is_some_and(&playing) {
                return true;
            }
            let found = items.iter().position(playing);
            *selected = found.unwrap_or(*selected);
            found.is_some()
        }
        let Some(entry) = self.queue.current().cloned() else {
            return false;
        };
        self.hitboxes.invalidate();
        match entry.source {
            QueueSource::Local | QueueSource::ImportedLocal(_) => {
                self.select_track_in_list(entry.track_id)
            }
            QueueSource::SoundCloud(item) => {
                let mut selected = self.sc.selected;
                let found = self.sc.current_tracks().is_some_and(|tracks| {
                    select(tracks, &mut selected, |track| track.id == item.id)
                });
                self.sc.selected = selected;
                found
            }
            QueueSource::Spotify(song) => {
                let mut selected = self.spotify.selected;
                let found = match self.spotify.shown() {
                    spotify::Shown::Songs(list) => {
                        select(&list.items, &mut selected, |other| other.id == song.id)
                    }
                    spotify::Shown::Playlists(_) => false,
                };
                self.spotify.selected = selected;
                found
            }
            QueueSource::YouTube(song) => {
                let mut selected = self.yt.selected;
                let found = match self.yt.shown() {
                    youtube::YtShown::Songs(list) => {
                        select(&list.items, &mut selected, |other| other.id == song.id)
                    }
                    youtube::YtShown::Playlists(_) => false,
                };
                self.yt.selected = selected;
                found
            }
            QueueSource::Subsonic(song) => self.select_subsonic_song(&song),
        }
    }

    /// `c`: back to the list with the playing track selected, wherever the
    /// browsing or a search has wandered off to.
    pub fn go_to_playing(&mut self) {
        use crate::core::queue::QueueSource;
        let tab = match self.queue.current().map(|entry| &entry.source) {
            None => {
                self.set_status("Nothing is playing");
                return;
            }
            Some(QueueSource::Local | QueueSource::ImportedLocal(_)) => SourceTab::Local,
            Some(QueueSource::SoundCloud(_)) => SourceTab::SoundCloud,
            Some(QueueSource::Spotify(_)) => SourceTab::Spotify,
            Some(QueueSource::YouTube(_)) => SourceTab::YouTube,
            Some(QueueSource::Subsonic(_)) => SourceTab::Subsonic,
        };
        self.switch_tab(tab);
        self.show_split();
        if self.select_playing() {
            return;
        }
        if tab == SourceTab::Local {
            self.show_all_tracks();
            self.select_playing();
        } else {
            self.set_status("The playing track is not in this list");
        }
    }

    pub fn toggle_pause(&mut self) {
        self.control_pause(None);
    }

    pub fn seek_relative_ms(&mut self, delta_ms: i64) {
        if !self.snapshot.seekable {
            return;
        }
        let target = self
            .snapshot
            .position_ms
            .saturating_add_signed(delta_ms)
            .min(self.snapshot.duration_ms.unwrap_or(u64::MAX));
        self.seek_to_ms(target);
    }

    pub fn adjust_volume(&mut self, delta: f32) {
        self.set_volume(self.config.volume + delta);
    }

    fn set_volume(&mut self, volume: f32) {
        let next = volume.clamp(0.0, 1.0);
        self.config.volume = (next * 100.0).round() / 100.0;
        self.send_volume(self.config.volume);
        self.persist_config();
    }

    pub fn cycle_cover_mode(&mut self) {
        self.hitboxes.invalidate();
        self.graphics.invalidate();
        self.config.cover_mode = self.config.cover_mode.next();
        self.persist_config();
    }

    pub fn cycle_glyph_palette(&mut self) {
        self.hitboxes.invalidate();
        self.config.glyph_palette = self.config.glyph_palette.next();
        self.graphics.invalidate();
        self.persist_config();
    }

    pub fn compatibility_mode(&self) -> bool {
        self.terminal_compatibility || self.config.compatibility_mode
    }

    /// The palette the cover is drawn with: above 1x (`z`) the layered
    /// styles become mini ASCII alone on a finer grid, with no text over it.
    pub fn cover_palette(&self) -> crate::core::types::GlyphPalette {
        let palette = self.graphics.caps().effective(self.requested_palette());
        if palette.under_layer().is_some() && self.config.art_scale > 1.01 {
            crate::core::types::GlyphPalette::Mini
        } else {
            palette
        }
    }

    /// The image under the cover's text, if the palette has one.
    pub fn cover_layer(&self) -> Option<crate::core::types::ArtLayer> {
        let layer = self.graphics.caps().effective(self.requested_palette()).under_layer()?;
        Some(if self.config.art_scale > 1.01 {
            crate::core::types::ArtLayer::Fine((self.config.art_scale * 100.0).round() as u16)
        } else {
            layer
        })
    }

    /// `z`: the cover's mini ASCII 1x / 2x / 3x / 4x / 5x finer.
    pub fn cycle_art_scale(&mut self) {
        let steps = crate::config::ART_SCALES;
        let i = steps
            .iter()
            .position(|s| (*s - self.config.art_scale).abs() < 0.01)
            .map_or(0, |i| (i + 1) % steps.len());
        self.config.art_scale = steps[i];
        self.graphics.invalidate();
        self.persist_config();
        let layered = self
            .graphics
            .caps()
            .effective(self.requested_palette())
            .under_layer()
            .is_some();
        self.set_status(if layered {
            format!("ASCII size: {}x finer", self.config.art_scale)
        } else {
            format!(
                "ASCII size: {}x finer (shows with the ascii+mini and mini styles, g)",
                self.config.art_scale
            )
        });
    }

    pub fn requested_palette(&self) -> crate::core::types::GlyphPalette {
        if self.compatibility_mode() {
            crate::core::types::GlyphPalette::Ascii
        } else {
            self.config.glyph_palette
        }
    }

    pub fn icon_set(&self) -> crate::core::types::IconSet {
        if self.compatibility_mode() {
            crate::core::types::IconSet::Ascii
        } else {
            self.config.icon_set
        }
    }

    pub fn hd_fallback(&self) -> Option<String> {
        use crate::core::types::GlyphPalette;
        let palette = self.config.glyph_palette;
        if palette != GlyphPalette::Pixel && palette.under_layer().is_none() {
            return None;
        }
        let name = palette.display_name();
        if self.compatibility_mode() {
            Some(format!("{name} > ASCII: compatibility mode"))
        } else if palette == GlyphPalette::Pixel
            && self.graphics.caps().effective(palette) == GlyphPalette::HalfBlock
        {
            Some(format!(
                "HD > Pixel: {}",
                self.graphics.caps().unavailable_reason()
            ))
        } else if self.graphics.caps().effective(palette) == GlyphPalette::Ascii {
            Some(format!("{name} > ASCII: needs kitty graphics"))
        } else {
            None
        }
    }

    pub fn toggle_zen_hands(&mut self) {
        if !self.view_mode.is_centered_zen() || self.has_modal() {
            return;
        }
        self.zen_hands = !self.zen_hands;
        self.config.zen_hands = self.zen_hands;
        self.hitboxes.invalidate();
        self.graphics.invalidate();
        self.persist_config();
    }

    pub fn cycle_visualizer_mode(&mut self) {
        self.hitboxes.invalidate();
        self.config.visualizer_mode = self.config.visualizer_mode.next();
        self.persist_config();
    }

    pub fn cycle_player_view(&mut self) {
        self.set_player_view(self.view_mode.next());
    }

    pub fn show_split(&mut self) {
        if self.view_mode != PlayerView::Split {
            self.set_player_view(PlayerView::Split);
        }
    }

    fn set_player_view(&mut self, view: PlayerView) {
        self.view_mode = view;
        *self.config.view() = view;
        if let Some(layout) = view.zen_layout() {
            self.config.zen_layout = layout;
        }
        self.hitboxes.invalidate();
        self.persist_config();
    }

    pub fn has_modal(&self) -> bool {
        self.show_settings
            || self.show_folder_picker
            || self.show_help
            || self.sc.auth_dialog.is_some()
            || self.spotify.dialog.is_some()
            || self.yt.dialog.is_some()
            || self.sub.dialog.is_some()
            || self.playlists.screen.is_some()
            || self.up_next.open
            || self.lyrics_attachment.is_some()
    }

    pub(crate) fn open_lyrics_attachment(&mut self) {
        let selected = (self.active_tab == SourceTab::Local && self.view_mode == PlayerView::Split)
            .then(|| self.local_rows.get(self.selected_idx)?.track)
            .flatten()
            .and_then(|id| self.local_track(id));
        let current = self
            .current_track()
            .filter(|track| matches!(track.source, TrackSource::Local(_)));
        let Some(track) = selected.or(current) else {
            self.set_status("Select a local track");
            return;
        };
        let TrackSource::Local(path) = &track.source else {
            return;
        };
        self.lyrics_attachment = Some(crate::ui::lyrics_attachment::Dialog::new(
            track.id,
            path.clone(),
            track.title.clone(),
        ));
        self.hitboxes.invalidate();
    }

    fn track_length(&self) -> Option<u64> {
        let tagged = self.current_track().and_then(|track| track.duration_ms);
        self.snapshot.duration_ms.or(tagged)
    }

    pub(crate) fn apply_attached_lyrics(&mut self, track_id: TrackId, state: LyricsState) {
        if self.snapshot.track_id == Some(track_id) {
            self.loaded_lyrics_track = Some(track_id);
            self.lyrics_revision = self.lyrics_revision.wrapping_add(1);
            self.lyrics = state.with_breaks(self.track_length());
            self.lyrics_scroll = 0;
        }
    }

    pub fn scroll_lyrics(&mut self, delta: isize) {
        if let LyricsState::Plain { lines, .. } = &self.lyrics {
            let max_s = lines.len().saturating_sub(1);
            self.lyrics_scroll =
                (self.lyrics_scroll as isize + delta).clamp(0, max_s as isize) as usize;
        }
    }

    pub fn cycle_sort(&mut self, reverse_dir_only: bool) {
        if reverse_dir_only {
            self.config.sort_dir = self.config.sort_dir.toggle();
        } else {
            self.config.sort_field = self.config.sort_field.next();
            self.config.sort_dir = match self.config.sort_field {
                SortField::DateAdded | SortField::Quality => SortDir::Desc,
                _ => SortDir::Asc,
            };
        }
        self.persist_config();
        self.reindex_library();
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.local_rows.is_empty() {
            self.selected_idx = 0;
            return;
        }
        let max_idx = self.local_rows.len() - 1;
        let next = (self.selected_idx as isize + delta).clamp(0, max_idx as isize) as usize;
        self.selected_idx = next;
    }

    pub fn open_folder_picker(&mut self) {
        self.hitboxes.invalidate();
        self.search_focused = false;
        self.folder_presets = suggested_music_folders();
        let initial_path = self
            .roots
            .first()
            .filter(|root| root.is_dir())
            .map(|p| p.display().to_string())
            .or_else(|| {
                self.folder_presets
                    .first()
                    .map(|(_, path)| path.display().to_string())
            })
            .unwrap_or_default();
        self.folder_input.set(&initial_path);
        self.folder_preset_idx = 0;
        self.show_folder_picker = true;
    }

    pub fn close_folder_picker(&mut self) {
        self.show_folder_picker = false;
        self.hitboxes.invalidate();
    }

    pub fn set_library_folder(&mut self, path: PathBuf) {
        let roots = match normalize_roots(&[path]) {
            Ok(roots) => roots,
            Err(message) => {
                self.set_status(message);
                return;
            }
        };
        self.roots = roots;
        self.persist_library_roots();
        self.reset_local_library();
        self.close_folder_picker();
        self.close_settings();
        self.start_library_scan();
        self.set_status(format!("Library folder: {}", self.roots[0].display()));
    }

    pub fn search_field(&self) -> &TextField {
        match self.active_tab {
            SourceTab::Local => self.local.search(),
            SourceTab::SoundCloud => &self.sc.search,
            SourceTab::Spotify => &self.spotify.search,
            SourceTab::YouTube => &self.yt.search,
            SourceTab::Subsonic => &self.sub.search,
        }
    }

    pub fn search_field_mut(&mut self) -> &mut TextField {
        match self.active_tab {
            SourceTab::Local => self.local.search_mut(),
            SourceTab::SoundCloud => &mut self.sc.search,
            SourceTab::Spotify => &mut self.spotify.search,
            SourceTab::YouTube => &mut self.yt.search,
            SourceTab::Subsonic => &mut self.sub.search,
        }
    }

    /// The tabs there are, in the order of their number keys.
    pub fn tabs(&self) -> Vec<SourceTab> {
        let mut tabs = vec![SourceTab::Local, SourceTab::SoundCloud];
        if self.spotify.account.is_some() {
            tabs.push(SourceTab::Spotify);
        }
        if self.yt.account.is_some() {
            tabs.push(SourceTab::YouTube);
        }
        if self.sub.login.is_some() {
            tabs.push(SourceTab::Subsonic);
        }
        tabs
    }

    /// The tab of a number key, counted from 0.
    pub fn switch_to_tab_number(&mut self, index: usize) {
        if let Some(tab) = self.tabs().get(index) {
            self.switch_tab(*tab);
        }
    }

    pub fn switch_tab(&mut self, tab: SourceTab) {
        if self.active_tab == tab || !self.tabs().contains(&tab) {
            return;
        }
        self.hitboxes.invalidate();
        self.active_tab = tab;
        self.config.active_tab = tab;
        self.view_mode = *self.config.view();
        self.search_focused = false;
        self.persist_config();
        self.initialize_active_tab();
    }

    fn initialize_active_tab(&mut self) {
        match self.active_tab {
            SourceTab::Local => {}
            SourceTab::SoundCloud => self.init_sc_tab(),
            SourceTab::Spotify => self.load_spotify_section(),
            SourceTab::YouTube => self.load_youtube_section(),
            SourceTab::Subsonic => self.load_subsonic_section(),
        }
    }

    pub fn submit_search(&mut self) {
        self.search_focused = false;
        match self.active_tab {
            SourceTab::Local => self.play_selected(),
            SourceTab::SoundCloud => self.submit_sc_search(),
            SourceTab::Spotify => self.submit_spotify_search(),
            SourceTab::YouTube => self.submit_youtube_search(),
            SourceTab::Subsonic => self.submit_subsonic_search(),
        }
    }

    /// A search asked for from outside, in Spotify once signed in, else in SoundCloud.
    #[cfg(target_os = "linux")]
    pub fn search_songs(&mut self, query: &str, play: bool) {
        use crate::core::sc::model::ScSection;
        let tab = if self.spotify.account.is_some() {
            self.spotify.section = ScSection::Search;
            SourceTab::Spotify
        } else {
            self.sc.section = ScSection::Search;
            SourceTab::SoundCloud
        };
        self.switch_tab(tab);
        if !play {
            self.show_split();
        }
        self.search_field_mut().set(query);
        self.submit_search();
        self.play_found = match tab {
            _ if !play => None,
            SourceTab::Spotify => self.spotify.found.asked(),
            _ => self.sc.search_req,
        };
    }

    pub fn play_current_tab_selection(&mut self) {
        match self.active_tab {
            SourceTab::Local => self.play_selected(),
            SourceTab::SoundCloud => self.sc_activate(),
            SourceTab::Spotify => self.spotify_activate(),
            SourceTab::YouTube => self.youtube_activate(),
            SourceTab::Subsonic => self.subsonic_activate(),
        }
    }

    /// The opened music folder: downloads and saved tracks go here.
    pub fn save_root(&self) -> PathBuf {
        self.roots
            .iter()
            .find(|root| !root.is_file())
            .or(self.local.download_dir.as_ref())
            .cloned()
            .unwrap_or_else(|| crate::config::app_data_dir().join("downloads"))
    }

    pub fn toggle_locked_from_youtube(&mut self) {
        self.config.locked_from_youtube = !self.config.locked_from_youtube;
        self.persist_config();
        self.set_status(if self.config.locked_from_youtube {
            "Songs SoundCloud does not play here are looked for on YouTube"
        } else {
            "Songs SoundCloud does not play here stay silent"
        });
    }

    pub fn toggle_auto_save(&mut self) {
        self.config.auto_save_played = !self.config.auto_save_played;
        self.persist_config();
    }

    /// Mirrors SoundCloud likes and playlists into `SoundCloud/` in the music folder.
    pub fn sync_soundcloud(&mut self) {
        let root = self.save_root();
        if self
            .savers
            .sync
            .send(crate::core::autosave::SaveJob::SyncSc { root })
            .is_ok()
        {
            self.set_status("SoundCloud: syncing likes and collections…");
        }
    }

    pub fn open_settings(&mut self) {
        // a test does not depend on the devices of its computer
        if !cfg!(test) {
            self.audio_devices = list_output_devices();
        }
        self.audio_devices.sort();
        self.audio_devices.dedup();
        self.show_settings = true;
        self.hitboxes.invalidate();
    }

    pub fn close_settings(&mut self) {
        self.settings.edit = None;
        self.show_settings = false;
        self.hitboxes.invalidate();
    }

    pub fn active_device_selection(&self) -> Option<&str> {
        self.config.audio_device.as_deref().filter(|name| {
            self.snapshot
                .output_format
                .as_ref()
                .is_none_or(|output| output.device_name == *name)
        })
    }

    pub fn apply_selected_device(&mut self, device: Option<String>) {
        if self.pending_device.is_some() {
            self.set_status("Wait for the audio output change to finish");
            return;
        }
        let request_id = self.alloc_req();
        if let Err(error) = self.audio.cmd_tx.try_send(AudioCommand::SetDevice {
            request_id,
            device_name: device.clone(),
        }) {
            self.set_status(format!("Could not request an audio output change: {error}"));
            return;
        }
        self.pending_device = Some(PendingDevice {
            request_id,
            device,
        });
        self.set_status("Switching audio output…");
    }

    fn finish_device_switch(
        &mut self,
        request_id: RequestId,
        format: Option<crate::core::types::OutputFormatInfo>,
        analysis: Option<crate::core::types::AnalysisConsumer>,
        failure: Option<String>,
    ) {
        let Some(pending) = self
            .pending_device
            .take_if(|pending| pending.request_id == request_id)
        else {
            return;
        };
        if let (Some(format), Some(analysis)) = (&format, analysis) {
            self.analyzer = AudioAnalyzer::new(analysis, format.sample_rate);
        }
        self.snapshot.output_format = format.clone();
        if format.is_some() {
            self.audio_output_error = None;
        }

        if let Some(message) = failure {
            if format.is_none() {
                self.show_output_unavailable(&message);
            } else {
                self.set_status(format!("Audio output change failed: {message}"));
            }
        } else if let Some(format) = format {
            // None continues to follow the system default on the next launch.
            self.config.audio_device = pending.device.map(|_| format.device_name.clone());
            self.persist_config();
            self.set_status(format!(
                "Output: {} · {} Hz",
                format.device_name, format.sample_rate
            ));
            self.refresh_prime_after_output_change();
        }
    }

    fn show_output_unavailable(&mut self, reason: &str) {
        self.snapshot.output_format = None;
        self.audio_output_error = Some(redact(&format!(
            "No audio output. Connect a device and pick an output in O · {reason}"
        )));
    }

    pub fn move_active_list(&mut self, delta: isize) {
        self.hitboxes.invalidate();
        match self.active_tab {
            SourceTab::Local => self.move_selection(delta),
            SourceTab::SoundCloud => self.move_sc_selection(delta),
            SourceTab::Spotify => self.move_spotify_selection(delta),
            SourceTab::YouTube => self.move_youtube_selection(delta),
            SourceTab::Subsonic => self.move_subsonic_selection(delta),
        }
    }

    pub fn click_active_list_row(&mut self, row: usize) {
        match self.active_tab {
            SourceTab::Local => {
                let idx = self.list_scroll + row;
                if idx < self.local_rows.len() {
                    self.selected_idx = idx;
                    self.play_selected();
                }
            }
            SourceTab::SoundCloud => {
                let idx = self.sc.scroll + row;
                if idx < self.sc.visible_len() {
                    self.sc.selected = idx;
                    self.sc_activate();
                }
            }
            SourceTab::Spotify => {
                let idx = self.spotify.scroll + row;
                if idx < self.spotify.visible_len() {
                    self.spotify.selected = idx;
                    self.spotify_activate();
                }
            }
            SourceTab::YouTube => {
                let idx = self.yt.scroll + row;
                if idx < self.yt.visible_len() {
                    self.yt.selected = idx;
                    self.youtube_activate();
                }
            }
            SourceTab::Subsonic => {
                let idx = self.sub.shown().scroll + row;
                if idx < self.sub.visible_len() {
                    self.sub.shown_mut().selected = idx;
                    self.subsonic_activate();
                }
            }
        }
    }

    pub fn toggle_icon_set(&mut self) {
        self.config.icon_set = self.config.icon_set.toggle();
        self.persist_config();
    }

    pub fn apply_equalizer(&mut self, settings: EqSettings) {
        if self
            .audio
            .cmd_tx
            .try_send(AudioCommand::SetEqualizer(settings))
            .is_ok()
        {
            self.config.equalizer = settings;
            self.persist_config();
        } else {
            self.set_status("Could not apply the equalizer");
        }
    }

    fn refresh_discord(&mut self) {
        self.discord.configure(
            self.config.discord_rpc_enabled,
            &self.config.discord_rpc_client_id,
        );
    }

    pub fn toggle_discord(&mut self) {
        self.config.discord_rpc_enabled = !self.config.discord_rpc_enabled;
        self.refresh_discord();
        self.persist_config();
    }

    pub fn set_discord_client_id(&mut self, input: &str) -> Result<(), &'static str> {
        let id = input.trim();
        if !id.is_empty() && !crate::core::discord_rpc::valid_client_id(id) {
            return Err("Application ID must be digits only");
        }
        self.config.discord_rpc_client_id = id.to_owned();
        self.refresh_discord();
        self.persist_config();
        Ok(())
    }

    pub fn shutdown(&mut self) -> Option<&str> {
        self.discord.shutdown();
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.transport = transport::Transport::default();
        self.persist_config();
        self.spotify.stop_players();
        self.audio.shutdown();
        self.config_save_error.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::fft::FFT_SIZE;
    use crate::core::types::{AnalysisConsumer, GlyphPalette, OutputFormatInfo};
    use ringbuf::traits::{Producer, Split};
    use std::fs;

    struct TestConfigFile(PathBuf);

    impl TestConfigFile {
        fn create(config: &AppConfig) -> Self {
            let time = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap();
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!(
                "device-config-{}-{}.json",
                std::process::id(),
                time.as_nanos()
            ));
            fs::write(&path, serde_json::to_vec(config).unwrap()).unwrap();
            Self(path)
        }

        fn read(&self) -> AppConfig {
            serde_json::from_slice(&fs::read(&self.0).unwrap()).unwrap()
        }
    }

    impl Drop for TestConfigFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
            let _ = fs::remove_file(self.0.with_extension("lock"));
        }
    }

    fn output(name: &str, sample_rate: u32) -> OutputFormatInfo {
        OutputFormatInfo {
            device_name: name.into(),
            sample_rate,
            channels: 2,
        }
    }

    fn analysis_tone(rate: u32) -> AnalysisConsumer {
        let (mut producer, consumer) = ringbuf::HeapRb::new(FFT_SIZE).split();
        for index in 0..FFT_SIZE {
            let sample = (std::f32::consts::TAU * 1300.0 * index as f32 / rate as f32).sin() * 0.6;
            producer.try_push((sample, sample)).unwrap();
        }
        consumer
    }

    #[test]
    fn zen_hands_defaults_off_and_persists_both_toggle_states() {
        let config: AppConfig = serde_json::from_str(r#"{"glyph_palette":"Mini"}"#).unwrap();
        assert!(!config.zen_hands);
        assert_eq!(config.glyph_palette, GlyphPalette::Mini);
        let file = TestConfigFile::create(&config);
        let (mut app, _, _) = App::for_test(config);
        app.test_config = ConfigTestTarget::File(file.0.clone());
        app.view_mode = PlayerView::CoverLyrics;
        app.toggle_zen_hands();
        let saved = file.read();
        assert!(saved.zen_hands);
        assert_eq!(saved.glyph_palette, GlyphPalette::Mini);
        let (restored, _, _) = App::for_test(saved);
        assert!(restored.zen_hands);
        app.toggle_zen_hands();
        assert!(!file.read().zen_hands);
    }

    #[test]
    fn app_restores_folder_source_layout_and_cover_preferences_from_disk() {
        let config: AppConfig = serde_json::from_str(r#"{"glyph_palette":"HalfBlock"}"#).unwrap();
        let file = TestConfigFile::create(&config);
        let library = crate::core::library::tests::TestLibrary::new();
        let (mut app, _, _) = App::for_test(config);
        app.test_config = ConfigTestTarget::File(file.0.clone());
        app.set_library_folder(library.0.clone());
        app.switch_local_view(local::LocalView::Artists);
        app.cycle_player_view();
        app.switch_tab(SourceTab::SoundCloud);
        app.cycle_player_view();
        app.cycle_player_view();
        app.cycle_cover_mode();
        app.cycle_glyph_palette();

        let saved = file.read();
        assert_eq!(saved.library_roots, normalize_roots(&[&library.0]).unwrap());
        let (mut restored, _, _) = App::for_test(saved);
        assert_eq!(restored.active_tab, SourceTab::SoundCloud);
        assert_eq!(restored.view_mode, PlayerView::SideLyrics);
        assert_eq!(
            restored.config.cover_mode,
            crate::core::types::CoverMode::Spin3D
        );
        assert_eq!(restored.config.glyph_palette, GlyphPalette::AsciiMini);
        restored.switch_tab(SourceTab::Local);
        assert_eq!(restored.view_mode, PlayerView::CoverLyrics);
        assert_eq!(restored.local.view, local::LocalView::Artists);
    }

    #[test]
    fn only_a_matching_confirmation_persists_actual_device_and_mode_and_reattaches_fft() {
        let mut config = AppConfig::default();
        config.audio_device = Some("Previous".into());
        let file = TestConfigFile::create(&config);
        let (mut app, commands, events) = App::for_test(config.clone());
        app.test_config = ConfigTestTarget::File(file.0.clone());
        app.audio.set_test_state(TransportState::Playing);

        app.apply_selected_device(Some("Requested".into()));
        let AudioCommand::SetDevice { request_id, .. } = commands.try_recv().unwrap() else {
            panic!("expected SetDevice")
        };
        assert_eq!(file.read(), config);

        let actual = output("Opened", 96_000);
        events
            .send(AudioEvent::DeviceConfirmed {
                request_id: request_id + 1,
                format: actual.clone(),
                analysis: analysis_tone(actual.sample_rate),
            })
            .unwrap();
        app.tick(0.1);
        assert!(app.pending_device.is_some());
        assert_eq!(file.read(), config);
        assert_eq!(app.analyzer.frame().energy, 0.0);

        events
            .send(AudioEvent::DeviceConfirmed {
                request_id,
                format: actual.clone(),
                analysis: analysis_tone(actual.sample_rate),
            })
            .unwrap();
        app.tick(0.1);
        assert!(app.pending_device.is_none());
        assert!(app.analyzer.frame().energy > 0.01);
        let mut expected =
            AudioAnalyzer::new(analysis_tone(actual.sample_rate), actual.sample_rate);
        assert_eq!(app.analyzer.frame().bands, expected.update(0.1, true).bands);
        assert_eq!(file.read().audio_device.as_deref(), Some("Opened"));
        assert_eq!(
            app.snapshot.output_format.as_ref().unwrap().sample_rate,
            96_000
        );
        assert!(matches!(
            commands.try_recv().unwrap(),
            AudioCommand::PrimeNext { .. }
        ));

        let confirmed = file.read();
        app.apply_selected_device(Some("Failed".into()));
        let AudioCommand::SetDevice {
            request_id, ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected SetDevice")
        };
        events
            .send(AudioEvent::DeviceFailed {
                request_id,
                active: Some(actual),
                analysis: None,
                message: "device busy".into(),
            })
            .unwrap();
        app.tick(0.03);
        assert!(app.pending_device.is_none());
        assert_eq!(file.read(), confirmed);
        assert_eq!(app.config, confirmed);
        let active = app.snapshot.output_format.as_ref().unwrap();
        assert_eq!(active.device_name, "Opened");
        assert!(app.status_msg.as_ref().unwrap().0.contains("device busy"));
    }

    #[test]
    fn confirmed_system_default_keeps_following_the_default_device() {
        let mut config = AppConfig::default();
        config.audio_device = Some("Previous".into());
        let (mut app, commands, events) = App::for_test(config);
        app.apply_selected_device(None);
        let AudioCommand::SetDevice {
            request_id,
            device_name: None,
            ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected system default request")
        };
        events
            .send(AudioEvent::DeviceConfirmed {
                request_id,
                format: output("Current default", 48_000),
                analysis: analysis_tone(48_000),
            })
            .unwrap();
        app.tick(0.03);
        assert_eq!(app.saved_config.audio_device, None);
        assert_eq!(
            app.snapshot.output_format.unwrap().device_name,
            "Current default"
        );
    }
}
