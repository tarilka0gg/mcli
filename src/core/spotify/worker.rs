//! Everything that waits for Spotify's servers, away from the screen's thread.

use super::api::{Api, ApiError, Page};
use super::helper::{Link, Login};
use super::login::Store;
use super::model::{Link as Pasted, SpPlaylist, SpTrack, parse_link};
use super::soloist;
use crate::core::types::RequestId;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

pub enum SpRequest {
    SignIn {
        client_id: String,
        cancel: Arc<AtomicBool>,
    },
    SignOut,
    /// A pasted link opens what it leads to.
    Search {
        request_id: RequestId,
        query: String,
        playlists: bool,
    },
    Likes {
        request_id: RequestId,
    },
    Playlists {
        request_id: RequestId,
    },
    Songs {
        request_id: RequestId,
        list: SpPlaylist,
    },
    /// Starts the helper that plays.
    StartPlayer,
    InstallSoloist {
        key: String,
    },
}

pub enum SpResponse {
    /// The browser should show this.
    LoginPage(String),
    SignedIn(String),
    LoginFailed(String),
    /// Spotify ended the login, not the user.
    LoginOver,
    Songs {
        request_id: RequestId,
        page: Answer<SpTrack>,
    },
    Playlists {
        request_id: RequestId,
        page: Answer<SpPlaylist>,
    },
    /// The pasted link was a playlist or album.
    Found {
        request_id: RequestId,
        list: SpPlaylist,
    },
    Player(Result<Arc<Link>, String>),
    Soloist(Result<(), String>),
}

/// A part of a list: long ones come in pages, shown as they arrive.
pub struct Answer<T> {
    pub first: bool,
    pub last: bool,
    pub result: Result<Vec<T>, String>,
}

enum List {
    Search(String),
    SearchPlaylists(String),
    Likes,
    Playlists,
    Songs(SpPlaylist),
}

struct Job {
    request_id: RequestId,
    list: List,
    offset: u64,
    /// Not before: Spotify asked for a pause.
    at: Instant,
    pauses: u8,
}

/// What the helper complains about.
const LOG: &str = "spotify.log";
/// Search answers ten at a time; more pages would use up the app's quota.
const SEARCH_RESULTS: u64 = 30;
/// Longer pauses than this are the user's to wait for.
const LONGEST_PAUSE: Duration = Duration::from_secs(30);

pub fn spawn(config_dir: PathBuf) -> (Sender<SpRequest>, Receiver<SpResponse>) {
    let api = Api::new(Store::new(&config_dir));
    spawn_with(api, config_dir)
}

pub fn spawn_with(api: Api, config_dir: PathBuf) -> (Sender<SpRequest>, Receiver<SpResponse>) {
    let (req_tx, req_rx) = crossbeam_channel::unbounded();
    let (res_tx, res_rx) = crossbeam_channel::unbounded();
    std::thread::Builder::new()
        .name("spotify".into())
        .spawn(move || run(&api, &config_dir, &req_rx, &res_tx))
        .expect("failed to spawn the Spotify thread");
    (req_tx, res_rx)
}

fn run(api: &Api, dir: &std::path::Path, requests: &Receiver<SpRequest>, out: &Sender<SpResponse>) {
    let mut jobs: Vec<Job> = Vec::new();
    loop {
        // New requests first, then one page of the lists that are loading.
        let next = jobs.iter().map(|job| job.at).min();
        let request = match next {
            None => requests.recv().map_err(|_| TryRecvError::Disconnected),
            Some(at) => requests.recv_deadline(at).map_err(|error| match error {
                RecvTimeoutError::Timeout => TryRecvError::Empty,
                RecvTimeoutError::Disconnected => TryRecvError::Disconnected,
            }),
        };
        match request {
            Err(TryRecvError::Disconnected) => return,
            Err(TryRecvError::Empty) => {
                let due = jobs
                    .iter()
                    .position(|job| Some(job.at) == next)
                    .expect("the job that is due");
                let job = jobs.remove(due);
                jobs.extend(load_page(api, job, out));
            }
            Ok(SpRequest::SignOut) => {
                jobs.clear();
                api.store.clear();
                let _ = std::fs::remove_file(dir.join(LOG));
            }
            Ok(request) => {
                if let Some(job) = begin(api, dir, request, out) {
                    // a newer search replaces the one before
                    jobs.retain(|old| {
                        std::mem::discriminant(&old.list) != std::mem::discriminant(&job.list)
                    });
                    jobs.push(job);
                }
            }
        }
    }
}

/// Lists become a job; everything else is done here.
fn begin(
    api: &Api,
    dir: &std::path::Path,
    request: SpRequest,
    out: &Sender<SpResponse>,
) -> Option<Job> {
    let (request_id, list) = match request {
        SpRequest::Likes { request_id } => (request_id, List::Likes),
        SpRequest::Playlists { request_id } => (request_id, List::Playlists),
        SpRequest::Songs { request_id, list } => (request_id, List::Songs(list)),
        SpRequest::Search {
            request_id,
            query,
            playlists,
        } => {
            let list = match parse_link(&query) {
                None if playlists => List::SearchPlaylists(query),
                None => List::Search(query),
                Some(Pasted::Track(id)) => {
                    let _ = out.send(SpResponse::Songs {
                        request_id,
                        page: Answer {
                            first: true,
                            last: true,
                            result: api
                                .track(&id)
                                .map(|track| vec![track])
                                .map_err(|error| error.to_string()),
                        },
                    });
                    return None;
                }
                Some(Pasted::Playlist(id)) => open_link(request_id, api.playlist(&id), out)?,
                Some(Pasted::Album(id)) => open_link(request_id, api.album(&id), out)?,
            };
            (request_id, list)
        }
        SpRequest::SignIn { client_id, cancel } => {
            let _ = match sign_in(api, &client_id, &cancel, out) {
                Ok(Some(name)) => out.send(SpResponse::SignedIn(name)),
                Ok(None) => Ok(()),
                Err(message) => out.send(SpResponse::LoginFailed(message)),
            };
            return None;
        }
        SpRequest::StartPlayer => {
            let login = api.session(None).map(|session| Login {
                token: session.access_token,
                client_id: session.client_id,
                device_id: session.device_id,
            });
            if matches!(login, Err(ApiError::SignedOut)) {
                login_over(api, out);
            }
            let (out, log) = (out.clone(), dir.join(LOG));
            std::thread::spawn(move || {
                let started = login
                    .map_err(|error| error.to_string())
                    .and_then(|login| Link::start(login, &log));
                let _ = out.send(SpResponse::Player(started));
            });
            return None;
        }
        SpRequest::InstallSoloist { key } => {
            let (out, dir) = (out.clone(), soloist::Folder::new(dir));
            std::thread::spawn(move || {
                let installed = soloist::install(&dir, Some(&key));
                let _ = out.send(SpResponse::Soloist(installed));
            });
            return None;
        }
        SpRequest::SignOut => return None,
    };
    Some(Job {
        request_id,
        list,
        offset: 0,
        at: Instant::now(),
        pauses: 0,
    })
}

fn open_link(
    request_id: RequestId,
    list: Result<SpPlaylist, ApiError>,
    out: &Sender<SpResponse>,
) -> Option<List> {
    match list {
        Ok(list) => {
            let _ = out.send(SpResponse::Found {
                request_id,
                list: list.clone(),
            });
            Some(List::Songs(list))
        }
        Err(error) => {
            let _ = out.send(SpResponse::Songs {
                request_id,
                page: Answer {
                    first: true,
                    last: true,
                    result: Err(error.to_string()),
                },
            });
            None
        }
    }
}

fn sign_in(
    api: &Api,
    client_id: &str,
    cancel: &AtomicBool,
    out: &Sender<SpResponse>,
) -> Result<Option<String>, String> {
    let pending = api.begin_login(client_id)?;
    let _ = out.send(SpResponse::LoginPage(pending.url.clone()));
    let Some(code) = pending.wait(cancel)? else {
        return Ok(None);
    };
    match api.finish_login(client_id, &pending, &code) {
        Ok(session) => Ok(Some(session.name)),
        Err(ApiError::SignedOut) => Err("Spotify did not accept the login. Try again".into()),
        Err(error) => Err(error.to_string()),
    }
}

/// One page; the job again if there is more to load.
fn load_page(api: &Api, job: Job, out: &Sender<SpResponse>) -> Option<Job> {
    let offset = job.offset;
    match &job.list {
        List::Search(query) => songs(api.search_tracks(query, offset), job, api, out),
        List::Likes => songs(api.likes(offset), job, api, out),
        List::Songs(list) => songs(api.songs_of(list, offset), job, api, out),
        List::SearchPlaylists(query) => {
            playlists(api.search_playlists(query, offset), job, api, out)
        }
        List::Playlists => playlists(api.playlists(offset), job, api, out),
    }
}

fn songs(
    page: Result<Page<SpTrack>, ApiError>,
    job: Job,
    api: &Api,
    out: &Sender<SpResponse>,
) -> Option<Job> {
    let request_id = job.request_id;
    let (page, job) = settle(page, job, api, out)?;
    let _ = out.send(SpResponse::Songs { request_id, page });
    job
}

fn playlists(
    page: Result<Page<SpPlaylist>, ApiError>,
    job: Job,
    api: &Api,
    out: &Sender<SpResponse>,
) -> Option<Job> {
    let request_id = job.request_id;
    let (page, job) = settle(page, job, api, out)?;
    let _ = out.send(SpResponse::Playlists { request_id, page });
    job
}

/// Spotify ended it: trying again at every start would be of no use.
fn login_over(api: &Api, out: &Sender<SpResponse>) {
    api.store.clear();
    let _ = out.send(SpResponse::LoginOver);
}

/// What to show, and what to load after it.
fn settle<T>(
    page: Result<Page<T>, ApiError>,
    mut job: Job,
    api: &Api,
    out: &Sender<SpResponse>,
) -> Option<(Answer<T>, Option<Job>)> {
    let first = job.offset == 0;
    match page {
        Ok(page) => {
            let search = matches!(job.list, List::Search(_) | List::SearchPlaylists(_));
            let next = page.next.filter(|next| !search || *next < SEARCH_RESULTS);
            let answer = Answer {
                first,
                last: next.is_none(),
                result: Ok(page.items),
            };
            job.pauses = 0;
            Some((
                answer,
                next.map(|offset| Job {
                    offset,
                    at: Instant::now(),
                    ..job
                }),
            ))
        }
        Err(ApiError::Busy { wait, quota: false }) if wait <= LONGEST_PAUSE && job.pauses < 4 => {
            job.pauses += 1;
            job.at = Instant::now() + wait;
            Some((
                Answer {
                    first: false,
                    last: false,
                    result: Ok(Vec::new()),
                },
                Some(job),
            ))
        }
        Err(error) => {
            if error == ApiError::SignedOut {
                login_over(api, out);
            }
            Some((
                Answer {
                    first,
                    last: true,
                    result: Err(error.to_string()),
                },
                None,
            ))
        }
    }
}
