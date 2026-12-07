//! Background saving: every played YouTube Music / SoundCloud track goes into
//! the music folder, and SoundCloud likes and playlists can be mirrored into
//! `SoundCloud/Likes` and `SoundCloud/Playlists/<name>`.

use crate::core::sc::api::ScApi;
use crate::core::sc::model::ScTrackItem;
use crate::core::sc::save::{
    STAGING, SaveOutcome, sanitize_file_name, save_folder_cover, save_track, write_ordered_playlist,
};
use crate::core::sc::secrets::ScSecretStore;
use crate::core::types::YtTrackItem;
use crate::core::ytm::session::Session;
use crossbeam_channel::{Receiver, Sender};
use std::path::PathBuf;

pub const SC_FOLDER: &str = "SoundCloud";

pub enum SaveJob {
    PlayedYtm {
        item: YtTrackItem,
        session: Session,
        root: PathBuf,
    },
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
}

pub fn spawn_savers(config_dir: PathBuf) -> Savers {
    let (event_tx, events) = crossbeam_channel::unbounded();
    let played = spawn_lane("autosave-played", config_dir.clone(), event_tx.clone());
    let sync = spawn_lane("autosave-sync", config_dir, event_tx);
    Savers {
        played,
        sync,
        events,
    }
}

fn spawn_lane(name: &str, config_dir: PathBuf, events: Sender<SaveEvent>) -> Sender<SaveJob> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let _ = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || run_lane(config_dir, rx, events));
    tx
}

fn run_lane(config_dir: PathBuf, jobs: Receiver<SaveJob>, events: Sender<SaveEvent>) {
    let store = ScSecretStore::new(&config_dir);
    let mut api = ScApi::new(config_dir.join("sc-cache"), None);
    let status = |text: String| {
        let _ = events.send(SaveEvent::Status(text));
    };
    while let Ok(job) = jobs.recv() {
        match job {
            SaveJob::PlayedYtm {
                item,
                session,
                root,
            } => match crate::core::stream::youtube::yt_download(&item, &root, &session, &|| {
                false
            }) {
                Ok(file) if !file.already_present => {
                    let _ = events.send(SaveEvent::Saved(file.path));
                }
                Ok(_) => {}
                Err(err) => status(format!("Не сохранено «{}»: {err}", item.title)),
            },
            SaveJob::PlayedSc { item, root } => {
                load_token(&store, &mut api);
                let known = vec![root.join(SC_FOLDER)];
                let saved = save_track(&mut api, &item, &root, "SoundCloud", None, &known);
                let _ = std::fs::remove_dir(root.join(STAGING));
                match saved {
                    Ok(SaveOutcome::Saved(path)) => {
                        let _ = events.send(SaveEvent::Saved(path));
                    }
                    Ok(SaveOutcome::AlreadyPresent(_)) => {}
                    Err(err) => status(format!("Не сохранено «{}»: {err}", item.title)),
                }
            }
            SaveJob::SyncSc { root } => {
                load_token(&store, &mut api);
                sync_soundcloud(&mut api, &root, &events);
            }
        }
    }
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
}

fn sync_soundcloud(api: &mut ScApi, root: &std::path::Path, events: &Sender<SaveEvent>) {
    let status = |text: String| {
        let _ = events.send(SaveEvent::Status(text));
    };
    let base = root.join(SC_FOLDER);
    let mut tally = Tally::default();

    status("SoundCloud: загружаю лайки…".into());
    match api.likes_all() {
        Ok(likes) => save_all(api, &likes, base.join("Likes"), "Likes", &mut tally, events),
        Err(err) => {
            status(err);
            return;
        }
    }

    status("SoundCloud: загружаю коллекции…".into());
    match api.user_playlists() {
        Ok(playlists) => {
            for playlist in playlists {
                let tracks = match api.playlist_tracks(&playlist.id) {
                    Ok(tracks) => tracks,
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

    status(format!(
        "SoundCloud синхронизирован: новых {}, уже было {}, ошибок {}",
        tally.saved, tally.present, tally.failed
    ));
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
    let results: Mutex<Vec<Option<SaveOutcome>>> =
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
                    let outcome = save_track(&mut api, item, dir, album, track, &[]).ok();
                    if let Some(SaveOutcome::Saved(path)) = &outcome {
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
            Some(outcome) => {
                match outcome {
                    SaveOutcome::Saved(_) => tally.saved += 1,
                    SaveOutcome::AlreadyPresent(_) => tally.present += 1,
                }
                ordered.push((outcome.path().to_path_buf(), item));
            }
            None => tally.failed += 1,
        }
    }
    write_ordered_playlist(&dir, album, &ordered);
    // Workers share the staging folder, so it is removed only once all are done.
    let _ = std::fs::remove_dir(dir.join(STAGING));
}
