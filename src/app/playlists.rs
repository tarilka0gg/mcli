use super::App;
use crate::core::library::imported::{ImportJob, Outcome, Resolution, Store};
use crate::core::library::{imported, regular_file, stable_track_id};
use crate::core::queue::QueueSource;
use crate::core::types::TrackId;
use crate::ui::text_input::TextField;
use crossbeam_channel::TryRecvError;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Browse,
    Input,
    Progress,
    Details(usize),
}

#[derive(Default)]
pub struct PlaylistState {
    path: Option<PathBuf>,
    pub store: Store,
    pub screen: Option<Screen>,
    pub input: TextField,
    pub job: Option<ImportJob>,
    pub cancelling: bool,
    pub selection: usize,
    pub entry: usize,
    pub message: Option<String>,
}

impl PlaylistState {
    pub(super) fn load(path: PathBuf) -> Self {
        let (store, message) = match Store::load(&path) {
            Ok(store) => (store, None),
            Err(error) => (
                Store::default(),
                Some(format!(
                    "Could not open saved playlists · {}",
                    crate::core::diagnostics::redact(&error.to_string())
                )),
            ),
        };
        Self {
            path: Some(path),
            store,
            message,
            ..Self::default()
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        let (selected, len) = match self.screen {
            Some(Screen::Browse) => (&mut self.selection, self.store.playlists.len()),
            Some(Screen::Details(index)) => {
                (&mut self.entry, self.store.playlists[index].entries.len())
            }
            _ => return,
        };
        *selected = selected
            .saturating_add_signed(delta)
            .min(len.saturating_sub(1));
    }
}

impl App {
    pub fn toggle_playlists(&mut self) {
        let state = &mut self.playlists;
        state.screen = if state.screen.is_some() {
            None
        } else if state.job.is_some() {
            Some(Screen::Progress)
        } else {
            Some(Screen::Browse)
        };
        self.search_focused = false;
        self.hitboxes.invalidate();
    }

    pub fn begin_playlist_import(&mut self) {
        self.playlists.message = None;
        self.playlists.input.clear();
        self.playlists.screen = if self.playlists.job.is_some() {
            Some(Screen::Progress)
        } else {
            Some(Screen::Input)
        };
    }

    pub fn submit_playlist_import(&mut self) {
        let state = &mut self.playlists;
        let input = state.input.path_on_submit();
        if input.is_empty() || input.len() > 8192 {
            state.message = Some("Paste a Spotify link or file path (up to 8192 bytes)".into());
            return;
        }
        let Some(path) = state.path.clone() else {
            state.message = Some("Playlist save folder is unavailable".into());
            return;
        };
        let local = self.tracks_by_id.values().cloned().collect();
        match imported::spawn(input.to_owned(), local, path) {
            Ok(job) => {
                state.job = Some(job);
                state.cancelling = false;
                state.message = None;
                state.screen = Some(Screen::Progress);
            }
            Err(_) => state.message = Some("Could not start import".into()),
        }
    }

    pub fn cancel_or_back_playlists(&mut self) {
        let state = &mut self.playlists;
        match state.screen {
            Some(Screen::Input | Screen::Details(_)) => {
                state.screen = Some(Screen::Browse);
                state.message = None;
            }
            Some(Screen::Progress) => {
                if let Some(job) = &state.job {
                    job.cancel();
                    state.cancelling = true;
                }
            }
            _ => self.toggle_playlists(),
        }
    }

    pub fn open_selected_playlist(&mut self) {
        if self
            .playlists
            .store
            .playlists
            .get(self.playlists.selection)
            .is_some()
        {
            self.playlists.screen = Some(Screen::Details(self.playlists.selection));
            self.playlists.entry = 0;
            self.playlists.message = None;
        }
    }

    pub(super) fn poll_playlist_import(&mut self) {
        let state = &mut self.playlists;
        let Some(job) = &state.job else { return };
        let outcome = match job.result.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Outcome::Failed("Import interrupted".into()),
        };
        state.job = None;
        state.cancelling = false;
        self.hitboxes.invalidate();
        match outcome {
            Outcome::Saved(store) => {
                state.selection = store.playlists.len().saturating_sub(1);
                state.store = store;
                state.entry = 0;
                if state.screen.is_some() {
                    state.screen = Some(Screen::Details(state.selection));
                }
                self.set_status("Playlist saved · F7 open");
            }
            Outcome::Cancelled => {
                state.screen = state.screen.map(|_| Screen::Browse);
                self.set_status("Import cancelled");
            }
            Outcome::Failed(message) => {
                state.screen = state.screen.map(|_| Screen::Input);
                state.message = Some(message.clone());
                self.set_status(message);
            }
        }
    }

    pub(super) fn imported_song(&self, entry: &imported::ImportedEntry) -> Option<(TrackId, QueueSource)> {
        let Resolution::Local(path) = &entry.resolution else {
            return None;
        };
        if !path.is_absolute() || !regular_file(path) {
            return None;
        }
        let known = self.local_track(stable_track_id(path)).cloned();
        let meta = known.or_else(|| imported::local_metadata(path))?;
        Some((meta.id, QueueSource::ImportedLocal(Arc::new(meta))))
    }

    pub fn play_imported_playlist(&mut self, index: usize, first: Option<usize>) {
        let Some(playlist) = self.playlists.store.playlists.get(index) else {
            return;
        };
        let mut entries = Vec::new();
        let mut start = None;
        for (row, entry) in playlist.entries.iter().enumerate() {
            let item = self.imported_song(entry);
            if Some(row) == first && item.is_some() {
                start = Some(entries.len());
            }
            entries.extend(item);
        }
        if entries.is_empty() || (first.is_some() && start.is_none()) {
            self.playlists.message =
                Some("No playable audio for the selected entry. F5 plays the matched tracks".into());
            return;
        }
        let message = format!("Playlist · {}", playlist.name);
        self.start_queue(entries, start);
        self.playlists.screen = None;
        self.hitboxes.invalidate();
        self.set_status(message);
    }
}
