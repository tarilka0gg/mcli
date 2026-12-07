mod background;
pub mod local;
pub mod playlists;
pub mod sc;
mod transport;
pub mod ytm;
pub mod ytm_account;

use self::local::{LocalRow, LocalState};
use self::sc::ScState;
use self::transport::Transport;
use self::ytm::YtmState;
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
use crate::core::stream::youtube::{
    CancelOnDrop, ResolveRequest, ResolveResponse, StreamRequest, StreamResult, spawn_resolver,
    spawn_stream_worker,
};
use crate::core::types::{
    AudioCommand, AudioEvent, OutputMode, PlaybackSnapshot, PlayerView, RequestId,
    SortDir, SortField, SourceTab, TrackId, TrackMeta, TrackSource, TransportState,
};
use crate::core::ytm::model::YtmItem;
use crate::core::ytm::worker::{CatalogRequest, CatalogResponse};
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
    pub mode_only: bool,
    #[cfg(windows)]
    pub mode: OutputMode,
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
    pub scanned_count: usize,
    pub roots: Vec<PathBuf>,
    library_startup: Receiver<LibraryStartup>,

    pub tracks_by_id: HashMap<TrackId, TrackMeta>,
    pub all_tracks: Vec<TrackMeta>,
    pub visible_ids: Vec<TrackId>,
    pub local_rows: Vec<LocalRow>,
    pub local: LocalState,
    pub playlists: playlists::PlaylistState,
    pub selected_idx: usize,
    pub list_scroll: usize,

    pub queue: QueueState,
    transport: Transport,
    pub ytm: YtmState,
    pub sc: ScState,
    sc_req_tx: Sender<crate::core::sc::worker::ScRequest>,
    savers: crate::core::autosave::Savers,
    sc_res_rx: Receiver<crate::core::sc::worker::ScResponse>,
    catalog_tx: Sender<CatalogRequest>,
    catalog_rx: Receiver<CatalogResponse>,
    resolve_tx: Sender<ResolveRequest>,
    prefetch_tx: Sender<ResolveRequest>,
    resolve_rx: Receiver<ResolveResponse>,
    pending_stream_meta: Option<TrackMeta>,

    pub active_tab: SourceTab,
    pub search_focused: bool,
    pub show_help: bool,
    pub show_settings: bool,
    pub show_folder_picker: bool,
    pub folder_input: TextField,
    pub folder_presets: Vec<(String, PathBuf)>,
    pub folder_preset_idx: usize,
    pub audio_devices: Vec<String>,
    pub settings: SettingsState,
    pub pending_device: Option<PendingDevice>,

    pub stream_req_tx: Sender<StreamRequest>,
    pub stream_res_rx: Receiver<StreamResult>,
    pub stream_now_playing: Option<TrackMeta>,
    discord: DiscordPresence,

    pub status_msg: Option<(String, Instant)>,
    pub audio_output_error: Option<String>,
    pub background_diagnostics: Vec<String>,
    media_seek_serial: u64,
    #[cfg(windows)]
    pub tray_toggle_requested: bool,
    pub hitboxes: HitboxRegistry,
    pub should_quit: bool,

    next_req_id: RequestId,
    #[cfg(test)]
    test_config: ConfigTestTarget,
}

impl App {
    pub fn new(cli_paths: Vec<PathBuf>, terminal_compatibility: bool) -> Result<Self, String> {
        let (config, config_error) = load_config();
        let (startup_tx, library_startup) = crossbeam_channel::bounded(1);
        let startup_config = config.clone();
        std::thread::Builder::new()
            .name("library-startup".into())
            .spawn(move || {
                let mut library = resolve_startup_library(&cli_paths, &startup_config);
                if let StartupLibrary::Ready { roots, .. } = &mut library {
                    *roots = deduplicate_roots(std::mem::take(roots));
                }
                let _ = startup_tx.send(LibraryStartup {
                    library,
                    presets: suggested_music_folders(),
                    explicit_paths: !cli_paths.is_empty(),
                });
            })
            .map_err(|error| format!("Не удалось проверить папки: {error}"))?;
        let (audio, analysis_cons, out_rate) = AudioEngine::start(
            config.volume,
            config.audio_device.clone(),
            config.output_mode,
        )?;
        let mut app = Self::with_audio(config, audio, AudioAnalyzer::new(analysis_cons, out_rate));
        let _ = app
            .audio
            .cmd_tx
            .send(AudioCommand::SetEqualizer(app.config.equalizer));
        app.refresh_discord();
        app.terminal_compatibility = terminal_compatibility;
        app.library_startup = library_startup;
        app.ytm.capabilities.checking = app
            .stream_req_tx
            .try_send(StreamRequest::YtProbeHelper)
            .is_ok();
        app.config_save_error = config_error;
        app.local.download_dir = Some(crate::config::app_data_dir().join("downloads"));
        app.local.cache_path = Some(library_cache_path());
        app.playlists = playlists::PlaylistState::load(
            crate::config::app_data_dir().join("imported-playlists.json"),
        );
        app.restore_ytm_account();
        app.initialize_active_tab();
        Ok(app)
    }

    fn finish_library_startup(&mut self, startup: LibraryStartup) {
        self.folder_presets = startup.presets;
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
        let (stream_req_tx, stream_res_rx) = spawn_stream_worker();
        let (catalog_tx, catalog_rx) = crate::core::ytm::worker::spawn();
        let (sc_req_tx, sc_res_rx) =
            crate::core::sc::worker::spawn_sc_worker(crate::config::app_data_dir());
        let (resolve_results, resolve_rx) = crossbeam_channel::bounded(16);
        let resolve_tx = spawn_resolver("ytm-resolve", resolve_results.clone());
        let prefetch_tx = spawn_resolver("ytm-prefetch", resolve_results);
        Self {
            saved_config: config.clone(),
            zen_hands: config.zen_hands,
            active_tab: config.active_tab,
            view_mode: Self::configured_view(&config),
            local: LocalState::new(config.local_view),
            playlists: playlists::PlaylistState::default(),
            ytm: YtmState::new(config.ytm_player_view),
            sc: ScState::default(),
            sc_req_tx,
            sc_res_rx,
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
            catalog_tx,
            catalog_rx,
            resolve_tx,
            prefetch_tx,
            resolve_rx,
            pending_stream_meta: None,
            search_focused: false,
            show_help: false,
            show_settings: false,
            show_folder_picker: false,
            folder_input: TextField::default(),
            folder_presets: Vec::new(),
            folder_preset_idx: 0,
            audio_devices: Vec::new(),
            settings: SettingsState::default(),
            pending_device: None,
            stream_req_tx,
            stream_res_rx,
            stream_now_playing: None,
            discord: DiscordPresence::default(),
            status_msg: None,
            audio_output_error: None,
            background_diagnostics: Vec::new(),
            media_seek_serial: 0,
            #[cfg(windows)]
            tray_toggle_requested: false,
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
        app.catalog_tx = crossbeam_channel::bounded(1).0;
        app.resolve_tx = crossbeam_channel::bounded(1).0;
        app.prefetch_tx = crossbeam_channel::bounded(1).0;
        app.savers = crate::core::autosave::Savers {
            played: crossbeam_channel::bounded(1).0,
            sync: crossbeam_channel::bounded(1).0,
            events: crossbeam_channel::bounded(1).1,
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
                self.config_save_error = Some(format!("Не удалось сохранить настройки: {error}"));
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

    pub fn tick(&mut self, dt_secs: f32) {
        if let Ok(startup) = self.library_startup.try_recv() {
            self.finish_library_startup(startup);
        }
        self.handle_ytm_account();
        self.poll_sc();
        self.poll_playlist_import();
        self.snapshot = self.audio.snapshot();
        self.refresh_pause_request();
        while let Ok(response) = self.catalog_rx.try_recv() {
            self.handle_catalog(response);
        }
        while let Ok(response) = self.resolve_rx.try_recv() {
            self.handle_resolve(response);
        }

        // Downloads, helper installation and station discovery run on the auxiliary lane.
        let mut refresh_library = false;
        while let Ok(res) = self.stream_res_rx.try_recv() {
            match res {
                StreamResult::YtDownload {
                    generation,
                    job,
                    result,
                } => {
                    if self
                        .ytm
                        .download
                        .as_ref()
                        .is_some_and(|(active, _)| *active == job)
                    {
                        self.ytm.download = None;
                    }
                    if let Ok(file) = &result {
                        refresh_library |= self.index_download(&file.path);
                    }
                    if generation == self.ytm.session_generation {
                        match result {
                            Ok(file) if file.already_present => {
                                self.set_status(format!("Файл уже есть · {}", file.path.display()))
                            }
                            Ok(file) => {
                                let message = if file.cover_missing {
                                    "Скачано без обложки"
                                } else {
                                    "Скачано"
                                };
                                self.set_status(format!("{message} · {}", file.path.display()))
                            }
                            Err(message) => self.set_status(message),
                        }
                    }
                }
                StreamResult::YtHelperProbed(capabilities) => self.ytm.capabilities = capabilities,
                StreamResult::YtHelperInstalled(capabilities) => {
                    self.ytm.helper_installing = false;
                    self.ytm.helper_error = None;
                    self.ytm.capabilities = capabilities;
                    self.ytm.playback_error = None;
                    self.set_status("yt-dlp установлен");
                }
                StreamResult::YtHelperFailed(message) => {
                    self.ytm.helper_installing = false;
                    self.ytm.helper_error = Some(redact(&message));
                    self.set_status(message);
                }
            }
        }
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
        while let Ok(evt) = self.audio.evt_rx.try_recv() {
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
                    position_ms,
                    autoplay,
                } => self.handle_source_failed(error, request_id, track_id, position_ms, autoplay),
                AudioEvent::StreamMetadata { title } => {
                    if let Some(ref mut meta) = self.stream_now_playing
                        && self.snapshot.track_id == Some(meta.id)
                        && matches!(meta.source, TrackSource::LiveStream { .. })
                    {
                        if let Some((a, t)) = title.split_once(" - ") {
                            meta.artist = a.trim().to_string();
                            meta.title = t.trim().to_string();
                        } else {
                            meta.title = title;
                        }
                    }
                }
                AudioEvent::Error { message, .. } => {
                    self.set_status(message);
                }
                AudioEvent::SeekCompleted {
                    request_id,
                    actual_ms,
                } => self.handle_seek_completed(request_id, actual_ms),
                AudioEvent::TransportChanged(_) => {}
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
                        "{reason} · системный выход: {} ({:?})",
                        format.device_name, format.mode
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
                self.graphics.invalidate();
                self.cover
                    .set_texture(loaded.texture, self.config.transition_particles);
            }
        }

        if self.loaded_lyrics_track != self.snapshot.track_id {
            self.loaded_lyrics_track = self.snapshot.track_id;
            self.lyrics_scroll = 0;
            self.lyrics_revision = self.lyrics_revision.wrapping_add(1);
            if let Some(meta) = self.current_track().cloned() {
                self.lyrics = LyricsState::Loading { track_id: meta.id };
                let _ = self.lyrics_req_tx.try_send(LyricsRequest {
                    revision: self.lyrics_revision,
                    track_id: meta.id,
                    source: meta.source,
                    artist: meta.artist,
                    title: meta.title,
                    album: meta.album,
                    duration_ms: meta.duration_ms,
                });
            } else {
                self.lyrics = LyricsState::Idle;
            }
        }

        // Apply loaded lyrics only if they still match the current track
        while let Ok(loaded) = self.lyrics_res_rx.try_recv() {
            if self.loaded_lyrics_track == Some(loaded.track_id)
                && self.lyrics_revision == loaded.revision
            {
                self.lyrics = loaded.state;
            }
        }
        crate::ui::lyrics_attachment::poll(self);
        self.discord.update(&self.snapshot, self.current_track());

        self.refresh_prefetch_near_eof();
        self.prefetch_mix();
        self.analyzer.update(dt_secs, is_playing);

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

    pub fn select_track_in_list(&mut self, id: TrackId) {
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
            self.local_rows.iter().position(|row| row.track == Some(id))
        };
        if let Some(idx) = selected {
            self.selected_idx = idx;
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
        let _ = self
            .audio
            .cmd_tx
            .send(AudioCommand::SetVolume(self.config.volume));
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
        if self.config.glyph_palette != GlyphPalette::Pixel {
            return None;
        }
        if self.compatibility_mode() {
            Some("HD > ASCII: режим совместимости".into())
        } else if self.graphics.caps().effective(GlyphPalette::Pixel) == GlyphPalette::HalfBlock {
            Some(format!(
                "HD > Pixel: {}",
                self.graphics.caps().unavailable_reason()
            ))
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
        if self.showing_ytm() {
            self.ytm.expanded = true;
            self.config.ytm_player_view = true;
            self.view_mode = Self::configured_view(&self.config);
            self.hitboxes.invalidate();
            self.persist_config();
            return;
        }
        self.set_player_view(self.view_mode.next());
    }

    pub fn show_split(&mut self) {
        if self.view_mode != PlayerView::Split && !self.showing_ytm() {
            self.set_player_view(PlayerView::Split);
        }
    }

    fn set_player_view(&mut self, view: PlayerView) {
        self.view_mode = view;
        self.config.tab_views[self.active_tab as usize] = view;
        if let Some(layout) = view.zen_layout() {
            self.config.zen_layout = layout;
        }
        self.hitboxes.invalidate();
        self.persist_config();
    }

    pub fn close_ytm_player_view(&mut self) -> bool {
        if self.active_tab == SourceTab::YouTube && self.ytm.expanded {
            self.ytm.expanded = false;
            self.config.ytm_player_view = false;
            self.view_mode = PlayerView::Split;
            self.hitboxes.invalidate();
            self.persist_config();
            true
        } else {
            false
        }
    }

    pub fn has_modal(&self) -> bool {
        self.show_settings
            || self.show_folder_picker
            || self.show_help
            || self.ytm.account.dialog.is_some()
            || self.sc.auth_dialog.is_some()
            || self.playlists.screen.is_some()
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
            self.set_status("Выбери локальный трек");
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

    pub(crate) fn apply_attached_lyrics(&mut self, track_id: TrackId, state: LyricsState) {
        if self.snapshot.track_id == Some(track_id) {
            self.loaded_lyrics_track = Some(track_id);
            self.lyrics_revision = self.lyrics_revision.wrapping_add(1);
            self.lyrics = state;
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
        self.set_status(format!("Папка библиотеки: {}", self.roots[0].display()));
    }

    pub fn search_field(&self) -> &TextField {
        match self.active_tab {
            SourceTab::Local => self.local.search(),
            SourceTab::YouTube => &self.ytm.search,
            SourceTab::SoundCloud => &self.sc.search,
        }
    }

    pub fn search_field_mut(&mut self) -> &mut TextField {
        match self.active_tab {
            SourceTab::Local => self.local.search_mut(),
            SourceTab::YouTube => &mut self.ytm.search,
            SourceTab::SoundCloud => &mut self.sc.search,
        }
    }

    pub fn switch_tab(&mut self, tab: SourceTab) {
        if self.active_tab == tab {
            return;
        }
        self.hitboxes.invalidate();
        self.active_tab = tab;
        self.config.active_tab = tab;
        self.view_mode = Self::configured_view(&self.config);
        self.search_focused = false;
        self.persist_config();
        self.initialize_active_tab();
    }

    fn configured_view(config: &AppConfig) -> PlayerView {
        if config.active_tab == SourceTab::YouTube && !config.ytm_player_view {
            PlayerView::Split
        } else {
            config.tab_views[config.active_tab as usize]
        }
    }

    fn initialize_active_tab(&mut self) {
        if self.active_tab == SourceTab::YouTube {
            self.start_ytm_browser();
        }
        if self.active_tab == SourceTab::SoundCloud {
            self.init_sc_tab();
        }
    }

    pub fn submit_search(&mut self) {
        self.search_focused = false;
        match self.active_tab {
            SourceTab::Local => self.play_selected(),
            SourceTab::YouTube => self.submit_ytm_search(),
            SourceTab::SoundCloud => self.submit_sc_search(),
        }
    }

    pub fn play_current_tab_selection(&mut self) {
        match self.active_tab {
            SourceTab::Local => self.play_selected(),
            SourceTab::YouTube => self.ytm_activate(),
            SourceTab::SoundCloud => self.sc_activate(),
        }
    }

    pub fn download_selected_yt(&mut self) {
        if self.active_tab != SourceTab::YouTube {
            return;
        }
        if self.ytm.download.is_some() {
            self.cancel_ytm_download();
            self.set_status("Отменяю скачивание…");
            return;
        }
        let Some(YtmItem::Track { item, .. }) = self.ytm.selected().cloned() else {
            return;
        };
        let dest_dir = self.save_root();
        let job = self.alloc_req();
        let cancel = CancelOnDrop::default();
        if self
            .stream_req_tx
            .try_send(StreamRequest::YtDownload {
                session: self.ytm.account.session.clone(),
                generation: self.ytm.session_generation,
                item,
                dest_dir,
                job,
                cancel: cancel.flag(),
            })
            .is_ok()
        {
            self.ytm.playback_error = None;
            self.ytm.download = Some((job, cancel));
        } else {
            self.set_status("Скачивание занято. Повтори попытку");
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

    /// Mirrors SoundCloud likes and playlists into `SoundCloud/` in the music folder.
    pub fn sync_soundcloud(&mut self) {
        let root = self.save_root();
        if self
            .savers
            .sync
            .send(crate::core::autosave::SaveJob::SyncSc { root })
            .is_ok()
        {
            self.set_status("SoundCloud: синхронизация лайков и коллекций…");
        }
    }

    pub fn ytm_download_status(&self) -> Option<&'static str> {
        self.ytm.download.as_ref().map(|(_, cancel)| {
            if cancel.is_cancelled() {
                "Отменяю скачивание…"
            } else {
                "Скачиваю аудио… [D] Отмена"
            }
        })
    }

    fn cancel_ytm_download(&self) {
        if let Some((_, cancel)) = &self.ytm.download {
            cancel.cancel();
        }
    }

    pub fn install_yt_dlp(&mut self) {
        if self.ytm.helper_installing
            || self.ytm.capabilities.helper
            || self.ytm.capabilities.checking
        {
            return;
        }
        self.ytm.playback_error = None;
        self.ytm.helper_error = None;
        if self
            .stream_req_tx
            .try_send(StreamRequest::YtInstallHelper)
            .is_ok()
        {
            self.ytm.helper_installing = true;
            self.set_status("Скачиваю официальный yt-dlp с GitHub…");
        } else {
            self.ytm.helper_error = Some("Установщик yt-dlp занят. Попробуй ещё раз".into());
        }
    }


    pub fn open_settings(&mut self) {
        self.audio_devices = list_output_devices();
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
        let mode = self
            .snapshot
            .output_format
            .as_ref()
            .map_or(self.config.output_mode, |out| out.mode);
        self.request_device(device, mode, false);
    }

    #[cfg(windows)]
    pub fn toggle_output_mode(&mut self) {
        let mode = match self
            .snapshot
            .output_format
            .as_ref()
            .map_or(self.config.output_mode, |out| out.mode)
        {
            OutputMode::Shared => OutputMode::Exclusive,
            OutputMode::Exclusive => OutputMode::Shared,
        };
        self.request_device(
            self.active_device_selection().map(str::to_owned),
            mode,
            true,
        );
    }

    fn request_device(&mut self, device: Option<String>, mode: OutputMode, mode_only: bool) {
        if self.pending_device.is_some() {
            self.set_status("Дождись завершения смены аудиовыхода");
            return;
        }
        let request_id = self.alloc_req();
        if let Err(error) = self.audio.cmd_tx.try_send(AudioCommand::SetDevice {
            request_id,
            device_name: device.clone(),
            mode,
        }) {
            self.set_status(format!("Не удалось запросить смену аудиовыхода: {error}"));
            return;
        }
        self.pending_device = Some(PendingDevice {
            request_id,
            device,
            mode_only,
            #[cfg(windows)]
            mode,
        });
        self.set_status("Переключаю аудиовыход…");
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
                self.set_status(format!("Ошибка смены аудиовыхода: {message}"));
            }
        } else if let Some(format) = format {
            // None continues to follow the system default on the next launch.
            self.config.audio_device = pending.device.map(|_| format.device_name.clone());
            self.config.output_mode = format.mode;
            self.persist_config();
            self.set_status(format!(
                "Вывод: {} · {:?} · {} Гц",
                format.device_name, format.mode, format.sample_rate
            ));
            self.refresh_prime_after_output_change();
        }
    }

    fn show_output_unavailable(&mut self, reason: &str) {
        self.snapshot.output_format = None;
        self.audio_output_error = Some(redact(&format!(
            "Нет аудиовыхода. Подключи устройство и выбери выход в O · {reason}"
        )));
    }

    pub fn move_active_list(&mut self, delta: isize) {
        self.hitboxes.invalidate();
        match self.active_tab {
            SourceTab::Local => self.move_selection(delta),
            SourceTab::YouTube => self.ytm_move_grid(0, delta),
            SourceTab::SoundCloud => self.move_sc_selection(delta),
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
            SourceTab::YouTube => {}
            SourceTab::SoundCloud => {
                let idx = self.sc.scroll + row;
                if idx < self.sc.visible_len() {
                    self.sc.selected = idx;
                    self.sc_activate();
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
            self.set_status("Не удалось применить эквалайзер");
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
            return Err("Application ID должен состоять из цифр");
        }
        self.config.discord_rpc_client_id = id.to_owned();
        self.refresh_discord();
        self.persist_config();
        Ok(())
    }

    pub fn shutdown(&mut self) -> Option<&str> {
        self.discord.shutdown();
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.cancel_ytm_download();
        self.transport = transport::Transport::default();
        self.persist_config();
        if let Some((job, _)) = &self.ytm.download {
            let deadline = Instant::now() + std::time::Duration::from_secs(1);
            while let Ok(result) = self.stream_res_rx.recv_deadline(deadline) {
                if matches!(result, StreamResult::YtDownload { job: finished, .. } if finished == *job)
                {
                    break;
                }
            }
        }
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

    fn output(name: &str, sample_rate: u32, mode: OutputMode) -> OutputFormatInfo {
        OutputFormatInfo {
            device_name: name.into(),
            sample_rate,
            channels: 2,
            mode,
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
        let config: AppConfig = serde_json::from_str(r#"{"glyph_palette":"HalfBlock"}"#).unwrap();
        assert!(!config.zen_hands);
        assert_eq!(config.glyph_palette, GlyphPalette::HalfBlock);
        let file = TestConfigFile::create(&config);
        let (mut app, _, _) = App::for_test(config);
        app.test_config = ConfigTestTarget::File(file.0.clone());
        app.view_mode = PlayerView::CoverLyrics;
        app.toggle_zen_hands();
        let saved = file.read();
        assert!(saved.zen_hands);
        assert_eq!(saved.glyph_palette, GlyphPalette::HalfBlock);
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
        app.switch_tab(SourceTab::YouTube);
        app.cycle_player_view();
        app.cycle_player_view();
        app.cycle_player_view();
        app.cycle_cover_mode();
        app.cycle_glyph_palette();
        app.ytm_account_action(ytm_account::AccountAction::Save);

        let saved = file.read();
        assert_eq!(saved.library_roots, normalize_roots(&[&library.0]).unwrap());
        assert!(saved.ytm_save_session);
        let (mut restored, _, _) = App::for_test(saved);
        assert_eq!(restored.active_tab, SourceTab::YouTube);
        assert!(!restored.showing_ytm());
        assert_eq!(restored.view_mode, PlayerView::SideLyrics);
        assert_eq!(
            restored.config.cover_mode,
            crate::core::types::CoverMode::Spin3D
        );
        assert_eq!(restored.config.glyph_palette, GlyphPalette::Pixel);
        restored.switch_tab(SourceTab::Local);
        assert_eq!(restored.view_mode, PlayerView::CoverLyrics);
        assert_eq!(restored.local.view, local::LocalView::Artists);
        app.ytm_account_action(ytm_account::AccountAction::Save);
        assert!(!file.read().ytm_save_session);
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

        let actual = output("Opened", 96_000, OutputMode::Exclusive);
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
        assert_eq!(file.read().output_mode, OutputMode::Exclusive);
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
            request_id, mode, ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected SetDevice")
        };
        assert_eq!(mode, OutputMode::Exclusive);
        events
            .send(AudioEvent::DeviceFailed {
                request_id,
                active: Some(actual),
                analysis: None,
                message: "устройство занято".into(),
            })
            .unwrap();
        app.tick(0.03);
        assert!(app.pending_device.is_none());
        assert_eq!(file.read(), confirmed);
        assert_eq!(app.config, confirmed);
        let active = app.snapshot.output_format.as_ref().unwrap();
        assert_eq!(active.device_name, "Opened");
        assert_eq!(active.mode, OutputMode::Exclusive);
        assert!(
            app.status_msg
                .as_ref()
                .unwrap()
                .0
                .contains("устройство занято")
        );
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
                format: output("Current default", 48_000, OutputMode::Shared),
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
