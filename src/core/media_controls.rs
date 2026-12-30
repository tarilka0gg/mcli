pub mod hotkey;
#[cfg(target_os = "linux")]
mod mpris;
#[cfg(windows)]
mod win32;

#[cfg(any(windows, target_os = "linux"))]
use crossbeam_channel::Sender;
use crossbeam_channel::{Receiver, bounded, unbounded};
use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Play,
    Pause,
    TogglePlayPause,
    Next,
    Previous,
    Stop,
    SeekRelative(i64),
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    SetPosition {
        track_id: String,
        position_ms: u64,
    },
    #[cfg(target_os = "linux")]
    SetVolume(u8),
    /// Look songs up in Spotify (once signed in) or SoundCloud, and play the first one found.
    #[cfg(target_os = "linux")]
    Search { query: String, play: bool },
    #[cfg_attr(not(windows), allow(dead_code))]
    ToggleWindowVisibility,
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    ShowWindow,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    Toggle,
    Show,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackStatus {
    Playing,
    Paused,
    #[default]
    Stopped,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub track_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art_url: Option<String>,
    pub duration_ms: Option<u64>,
    pub position_ms: u64,
    pub status: PlaybackStatus,
    pub can_seek: bool,
    pub can_next: bool,
    pub can_previous: bool,
    pub can_play: bool,
    pub can_pause: bool,
    #[cfg(target_os = "linux")]
    pub volume_percent: u8,
    pub seek_serial: u64,
}

impl Snapshot {
    pub fn accepts_position(&self, track_id: &str, position_ms: u64) -> bool {
        self.can_seek
            && self.track_id.as_deref() == Some(track_id)
            && self
                .duration_ms
                .is_none_or(|duration| position_ms <= duration)
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn metadata_changed(&self, old: &Self) -> bool {
        self.track_id != old.track_id
            || self.title != old.title
            || self.artist != old.artist
            || self.album != old.album
            || self.art_url != old.art_url
            || self.duration_ms != old.duration_ms
    }
}

#[derive(Clone)]
#[cfg(any(windows, target_os = "linux"))]
struct Events {
    commands: Sender<Command>,
    diagnostics: Sender<String>,
}

#[cfg(any(windows, target_os = "linux"))]
impl Events {
    fn send(&self, command: Command) -> bool {
        self.commands.try_send(command).is_ok()
    }

    fn diagnostic(&self, message: impl Into<String>) {
        let _ = self.diagnostics.send(message.into());
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<Snapshot>,
    stopping: AtomicBool,
    /// Counts what a listener has to hear of: all but the position moving on.
    #[cfg(target_os = "linux")]
    news: std::sync::atomic::AtomicU64,
    #[cfg(target_os = "linux")]
    listener: Mutex<Option<std::task::Waker>>,
}

impl Shared {
    #[cfg(any(windows, target_os = "linux", test))]
    fn snapshot(&self) -> Snapshot {
        self.state.lock().unwrap().clone()
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    #[cfg(target_os = "linux")]
    fn tell(&self) {
        self.news.fetch_add(1, Ordering::Release);
        if let Some(waker) = self.listener.lock().unwrap().take() {
            waker.wake();
        }
    }

    /// Waits until `ready`; looked at again after each [`Self::tell`]. One
    /// task may wait at a time (for as many things as it likes).
    #[cfg(target_os = "linux")]
    async fn wait_until(&self, ready: impl Fn(&Self) -> bool) {
        std::future::poll_fn(|cx| {
            *self.listener.lock().unwrap() = Some(cx.waker().clone());
            if ready(self) { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }
        })
        .await;
    }
}

pub struct Background {
    shared: Arc<Shared>,
    pub commands: Receiver<Command>,
    pub diagnostics: Receiver<String>,
    worker: Option<JoinHandle<()>>,
    #[cfg(windows)]
    windows: Option<win32::Handle>,
}

impl Background {
    pub fn start() -> Self {
        Self::start_if_interactive(
            std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        )
    }

    fn start_if_interactive(interactive: bool) -> Self {
        let (commands_tx, commands) = bounded(64);
        let (diagnostics_tx, diagnostics) = unbounded();
        let background = Self {
            shared: Arc::new(Shared::default()),
            commands,
            diagnostics,
            worker: None,
            #[cfg(windows)]
            windows: None,
        };
        #[cfg(any(windows, target_os = "linux"))]
        let mut background = background;
        #[cfg(any(windows, target_os = "linux"))]
        if interactive {
            let events = Events {
                commands: commands_tx,
                diagnostics: diagnostics_tx,
            };
            let shared = Arc::clone(&background.shared);
            #[cfg(windows)]
            let start = win32::start(shared, events.clone()).map(|(worker, handle)| {
                background.windows = Some(handle);
                worker
            });
            #[cfg(target_os = "linux")]
            let start = mpris::start(shared, events.clone());
            match start {
                Ok(worker) => background.worker = Some(worker),
                Err(error) => events.diagnostic(format!("Background controls: {error}")),
            }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = (interactive, commands_tx, diagnostics_tx);
        background
    }

    pub fn publish(&self, snapshot: Snapshot) {
        if self.worker.is_some() {
            let mut state = self.shared.state.lock().unwrap();
            if *state != snapshot {
                #[cfg(target_os = "linux")]
                let news = {
                    state.position_ms = snapshot.position_ms;
                    *state != snapshot
                };
                *state = snapshot;
                #[cfg(target_os = "linux")]
                if news {
                    drop(state);
                    self.shared.tell();
                }
            }
        }
    }

    pub fn window(&self, action: WindowAction) {
        #[cfg(windows)]
        if let Some(handle) = &self.windows {
            handle.window(action);
        }
        #[cfg(not(windows))]
        let _ = action;
    }

    #[cfg(windows)]
    pub fn configure(&mut self, config: &crate::config::AppConfig) {
        if let Some(handle) = &mut self.windows {
            handle.configure(config);
        }
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::Release);
        #[cfg(target_os = "linux")]
        self.shared.tell();
        #[cfg(windows)]
        if let Some(handle) = &self.windows {
            handle.close_menu();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_runtime_skips_native_services() {
        let background = Background::start_if_interactive(false);
        assert!(background.worker.is_none());
        background.publish(Snapshot {
            status: PlaybackStatus::Playing,
            ..Snapshot::default()
        });
        background.window(WindowAction::Toggle);
        assert_eq!(background.shared.snapshot(), Snapshot::default());
        assert!(background.commands.is_empty());
        assert!(background.diagnostics.is_empty());
    }
}
