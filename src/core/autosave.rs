//! Background saving: every played SoundCloud track goes into
//! the music folder, and SoundCloud likes and playlists can be mirrored into
//! `SoundCloud/Likes` and `SoundCloud/Playlists/<name>`.

use crate::core::marks::{self, Marks};
use crate::core::sc::api::{NO_STREAM, ScApi};
use crate::core::sc::model::ScTrackItem;
use crate::core::sc::save::{
    STAGING, SaveOutcome, sanitize_file_name, save_folder_cover, save_track, write_ordered_playlist,
};
use crate::core::sc::secrets::ScSecretStore;
use crossbeam_channel::{Receiver, Sender};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub const SC_FOLDER: &str = "SoundCloud";

pub enum SaveJob {
    PlayedSc {
        item: ScTrackItem,
        root: PathBuf,
    },
    SyncSc {
        root: PathBuf,
    },
}

pub enum SaveEvent {
    Status(String),
    Saved(PathBuf),
}

/// Two lanes so a long SoundCloud sync never delays saving the playing track.
pub struct Savers {
    pub played: Sender<SaveJob>,
    pub sync: Sender<SaveJob>,
    pub events: Receiver<SaveEvent>,
    /// Which of the two lanes are at work.
    pub at_work: [Arc<AtomicBool>; 2],
}

impl Savers {
    /// A song is on its way to the music folder.
    pub fn saving(&self) -> bool {
        !self.played.is_empty() || self.at_work[0].load(Ordering::Relaxed)
    }

    pub fn syncing(&self) -> bool {
        !self.sync.is_empty() || self.at_work[1].load(Ordering::Relaxed)
    }
}

pub fn spawn_savers(config_dir: PathBuf) -> Savers {
    let (event_tx, events) = crossbeam_channel::unbounded();
    let at_work: [Arc<AtomicBool>; 2] = Default::default();
    let played = spawn_lane("autosave-played", config_dir.clone(), event_tx.clone(), &at_work[0]);
    let sync = spawn_lane("autosave-sync", config_dir, event_tx, &at_work[1]);
    Savers {
        played,
        sync,
        events,
        at_work,
    }
}

fn spawn_lane(
    name: &str,
    config_dir: PathBuf,
    events: Sender<SaveEvent>,
    at_work: &Arc<AtomicBool>,
) -> Sender<SaveJob> {
    let at_work = at_work.clone();
    let (tx, rx) = crossbeam_channel::unbounded();
    let _ = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || run_lane(config_dir, rx, events, &at_work));
    tx
}

fn run_lane(config_dir: PathBuf, jobs: Receiver<SaveJob>, events: Sender<SaveEvent>, at_work: &AtomicBool) {
    let store = ScSecretStore::new(&config_dir);
    let mut api = ScApi::new(config_dir.join("sc-cache"), None);
    api.set_store(store.clone());
    let status = |text: String| {
        let _ = events.send(SaveEvent::Status(text));
    };
    loop {
        at_work.store(false, Ordering::Relaxed);
        let Ok(job) = jobs.recv() else {
            return;
        };
        at_work.store(true, Ordering::Relaxed);
        match job {
            SaveJob::PlayedSc { item, root } => {
                if deleted_songs(&config_dir).is_deleted(&item.number()) {
                    continue;
                }
                load_token(&store, &mut api);
                let known = vec![root.join(SC_FOLDER)];
                let saved = save_track(&mut api, &item, &root, "SoundCloud", None, &known);
                let _ = std::fs::remove_dir(root.join(STAGING));
                match saved {
                    Ok(SaveOutcome::Saved(path)) => {
                        let _ = events.send(SaveEvent::Saved(path));
                    }
                    Ok(SaveOutcome::AlreadyPresent(_)) => {}
                    // the player has said so, and may have found it elsewhere
                    Err(err) if err.starts_with(NO_STREAM) => {}
                    Err(err) => status(format!("Not saved '{}': {err}", item.title)),
                }
            }
            SaveJob::SyncSc { root } => {
                load_token(&store, &mut api);
                sync_soundcloud(&mut api, &root, &config_dir, &events);
            }
        }
    }
}

/// Songs the user deleted here stay away.
fn deleted_songs(config_dir: &std::path::Path) -> Marks {
    Marks::load(config_dir.join(marks::FILE))
}

fn load_token(store: &ScSecretStore, api: &mut ScApi) {
    if let Ok(Some(stored)) = store.load() {
        api.set_token(Some(stored.token), stored.user_id);
    } else {
        api.set_token(None, None);
    }
}

#[derive(Default)]
struct Tally {
    saved: usize,
    present: usize,
    failed: usize,
    /// Tracks SoundCloud won't stream to us, by id; counted once across lists.
    unavailable: std::collections::BTreeMap<String, String>,
}

impl Tally {
    fn summary(&self) -> String {
        let mut text = format!(
            "SoundCloud synced: {} new, {} existing",
            self.saved, self.present
        );
        if !self.unavailable.is_empty() {
            text += &format!(", {} unavailable (Go+/DRM/region)", self.unavailable.len());
        }
        if self.failed > 0 {
            text += &format!(", {} errors", self.failed);
        }
        text
    }
}

/// Lists the tracks the last sync could not get, so the user can see which.
fn write_unavailable(config_dir: &std::path::Path, tally: &Tally) {
    let path = config_dir.join("sc-unavailable.txt");
    if tally.unavailable.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    let mut text = String::from(
        "# SoundCloud tracks the last sync could not save: Go+ only, DRM-encrypted or blocked in your region.\n",
    );
    for (id, name) in &tally.unavailable {
        text += &format!("{name}  https://api.soundcloud.com/tracks/{id}\n");
    }
    let _ = crate::config::atomic_write(&path, text.as_bytes());
}

fn sync_soundcloud(
    api: &mut ScApi,
    root: &std::path::Path,
    config_dir: &std::path::Path,
    events: &Sender<SaveEvent>,
) {
    let status = |text: String| {
        let _ = events.send(SaveEvent::Status(text));
    };
    let base = root.join(SC_FOLDER);
    let deleted = deleted_songs(config_dir);
    let wanted = |mut tracks: Vec<ScTrackItem>| {
        tracks.retain(|item| !deleted.is_deleted(&item.number()));
        tracks
    };
    let mut tally = Tally::default();

    status("SoundCloud: loading likes…".into());
    match api.likes_all() {
        Ok(likes) => save_all(api, &wanted(likes), base.join("Likes"), "Likes", &mut tally, events),
        Err(err) => {
            status(err);
            return;
        }
    }

    status("SoundCloud: loading playlists…".into());
    match api.user_playlists() {
        Ok(playlists) => {
            for playlist in playlists {
                let tracks = match api.playlist_tracks(&playlist.id) {
                    Ok(tracks) => wanted(tracks),
                    Err(_) => {
                        tally.failed += playlist.track_count as usize;
                        continue;
                    }
                };
                let dir = base
                    .join("Playlists")
                    .join(sanitize_file_name(&playlist.title));
                save_all(api, &tracks, dir.clone(), &playlist.title, &mut tally, events);
                save_folder_cover(api, &playlist, tracks.first(), &dir);
            }
        }
        Err(err) => status(err),
    }

    write_unavailable(config_dir, &tally);
    status(tally.summary());
}

/// Parallel downloads per list: SoundCloud serves HLS as many small segments,
/// so one track at a time is mostly waiting on round trips.
const SYNC_WORKERS: usize = 4;

fn save_all(
    api: &mut ScApi,
    items: &[ScTrackItem],
    dir: PathBuf,
    album: &str,
    tally: &mut Tally,
    events: &Sender<SaveEvent>,
) {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    if std::fs::create_dir_all(&dir).is_err() {
        tally.failed += items.len();
        return;
    }
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Result<SaveOutcome, String>>>> =
        Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..SYNC_WORKERS.min(items.len()) {
            let mut api = api.fork();
            let (next, done, results, dir) = (&next, &done, &results, &dir);
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else {
                        break;
                    };
                    let track = u32::try_from(index + 1).ok();
                    let outcome = Some(save_track(&mut api, item, dir, album, track, &[]));
                    if let Some(Ok(SaveOutcome::Saved(path))) = &outcome {
                        let _ = events.send(SaveEvent::Saved(path.clone()));
                    }
                    if let Ok(mut results) = results.lock() {
                        results[index] = outcome;
                    }
                    let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                    let _ = events.send(SaveEvent::Status(format!(
                        "SoundCloud → {album}: {finished}/{}",
                        items.len()
                    )));
                }
            });
        }
    });
    let results = results.into_inner().unwrap_or_default();
    let mut ordered = Vec::new();
    for (item, outcome) in items.iter().zip(results) {
        match outcome {
            Some(Ok(outcome)) => {
                match outcome {
                    SaveOutcome::Saved(_) => tally.saved += 1,
                    SaveOutcome::AlreadyPresent(_) => tally.present += 1,
                }
                ordered.push((outcome.path().to_path_buf(), item));
            }
            Some(Err(err)) if err.starts_with(NO_STREAM) => {
                let name = format!("{} - {}", item.artist, item.title);
                tally.unavailable.insert(item.id.clone(), name);
            }
            Some(Err(_)) | None => tally.failed += 1,
        }
    }
    write_ordered_playlist(&dir, album, &ordered);
    // Workers share the staging folder, so it is removed only once all are done.
    let _ = std::fs::remove_dir(dir.join(STAGING));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_summary_counts_unavailable_tracks_once_and_apart_from_errors() {
        let mut tally = Tally {
            present: 1071,
            ..Tally::default()
        };
        assert_eq!(tally.summary(), "SoundCloud synced: 0 new, 1071 existing");
        for id in ["1", "2", "1"] {
            tally.unavailable.insert(id.into(), format!("a - {id}"));
        }
        tally.failed = 2;
        assert_eq!(
            tally.summary(),
            "SoundCloud synced: 0 new, 1071 existing, 2 unavailable (Go+/DRM/region), 2 errors"
        );
    }
}
