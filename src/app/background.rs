use super::App;
use crate::core::media_controls::hotkey::{HotkeyAction, validate_binding};
use crate::core::media_controls::{Command, PlaybackStatus, Snapshot, WindowAction};
use crate::core::types::{SourceTab, TransportState};

impl App {
    pub fn media_snapshot(&self) -> Snapshot {
        let entry = self.media_entry();
        let metadata = entry.and_then(|_| self.current_track());
        let can_seek = self.snapshot.seekable
            && matches!(
                self.snapshot.state,
                TransportState::Playing | TransportState::Paused
            )
            && entry.is_some();
        let selection_can_play = match self.active_tab {
            SourceTab::Local => self
                .local_rows
                .get(self.selected_idx)
                .is_some_and(|row| row.track.is_some()),
            SourceTab::SoundCloud => self.sc.visible_len() > 0,
            SourceTab::Spotify => self.spotify.visible_len() > 0,
            SourceTab::YouTube => self.yt.visible_len() > 0,
        };
        Snapshot {
            track_id: entry.map(|entry| entry.id.media_track_id()),
            title: metadata.map_or_else(String::new, |meta| meta.title.clone()),
            artist: metadata.map_or_else(String::new, |meta| meta.artist.clone()),
            album: metadata.map_or_else(String::new, |meta| meta.album.clone()),
            art_url: entry.and(self.art_url.clone()),
            duration_ms: entry.and(self.snapshot.duration_ms),
            position_ms: entry.map_or(0, |_| self.snapshot.position_ms),
            status: match self.snapshot.state {
                TransportState::Playing => PlaybackStatus::Playing,
                TransportState::Paused => PlaybackStatus::Paused,
                TransportState::Stopped | TransportState::Buffering => PlaybackStatus::Stopped,
            },
            can_seek,
            can_next: self.queue.next(self.config.repeat, false).is_some(),
            can_previous: self.queue.previous().is_some()
                || (can_seek && self.snapshot.position_ms > 3000),
            can_play: self.queue.current().is_some() || selection_can_play,
            can_pause: matches!(
                self.snapshot.state,
                TransportState::Playing | TransportState::Paused
            ),
            #[cfg(target_os = "linux")]
            volume_percent: (self.config.volume.clamp(0.0, 1.0) * 100.0).round() as u8,
            seek_serial: self.media_seek_serial,
        }
    }

    pub fn media_command(&mut self, command: Command) -> Option<WindowAction> {
        match command {
            Command::Play => self.control_pause(Some(false)),
            Command::Pause => self.control_pause(Some(true)),
            Command::TogglePlayPause => self.toggle_pause(),
            Command::Next => self.next_track(),
            Command::Previous => self.prev_track(),
            Command::Stop => self.stop_from_media(),
            Command::SeekRelative(delta_ms) => {
                let state = self.media_snapshot();
                if state.can_seek
                    && let Some(track_id) = state.track_id
                {
                    let target = state.position_ms.saturating_add_signed(delta_ms);
                    if state.duration_ms.is_some_and(|duration| target > duration) {
                        self.next_track();
                    } else {
                        self.seek_for_media(&track_id, target);
                    }
                }
            }
            Command::SetPosition {
                track_id,
                position_ms,
            } => self.seek_for_media(&track_id, position_ms),
            #[cfg(target_os = "linux")]
            Command::SetVolume(percent) => self.set_volume(f32::from(percent) / 100.0),
            #[cfg(target_os = "linux")]
            Command::Search { query, play } => self.search_songs(&query, play),
            Command::ToggleWindowVisibility => return Some(WindowAction::Toggle),
            Command::ShowWindow => return Some(WindowAction::Show),
            Command::Quit => self.should_quit = true,
        }
        None
    }

    pub fn record_background_diagnostic(&mut self, message: &str) {
        let message = crate::core::diagnostics::redact(message);
        if self.background_diagnostics.contains(&message) {
            return;
        }
        if self.background_diagnostics.len() == 8 {
            self.background_diagnostics.remove(0);
        }
        self.set_status(&message);
        self.background_diagnostics.push(message);
    }

    pub fn set_global_hotkey(&mut self, action: HotkeyAction, input: &str) -> Result<(), String> {
        let hotkey = validate_binding(&self.config, action, input)?;
        *action.field_mut(&mut self.config) = hotkey.to_string();
        self.persist_config();
        Ok(())
    }

    pub fn toggle_global_hotkeys(&mut self) {
        self.config.global_hotkeys_enabled = !self.config.global_hotkeys_enabled;
        self.persist_config();
    }

    #[cfg(windows)]
    pub fn toggle_tray(&mut self) {
        self.config.tray_enabled = !self.config.tray_enabled;
        self.persist_config();
    }
}
