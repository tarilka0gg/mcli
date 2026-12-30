use super::api::ScApi;
use super::edit::{Lists, Place};
use super::model::{ScPlaylist, ScTrackItem, ScUser};
use super::secrets::{ScSecretStore, StoredScSession};
use crate::core::types::RequestId;
use crate::core::yt::elsewhere::{Finder, Opened, Version};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub enum ScRequest {
    LoadSession,
    SignInWithToken {
        token: String,
    },
    SignOut,
    SearchTracks {
        request_id: RequestId,
        query: String,
    },
    SearchPlaylists {
        request_id: RequestId,
        query: String,
    },
    LoadLikes {
        request_id: RequestId,
    },
    LoadUserPlaylists {
        request_id: RequestId,
    },
    LoadPlaylistTracks {
        request_id: RequestId,
        playlist_id: String,
        title: String,
    },
    ResolveTrack {
        request_id: RequestId,
        item: ScTrackItem,
        version: Version,
    },
    /// Take a song out of the account, or move it to the top there.
    EditSong {
        id: String,
        title: String,
        /// The song itself, if it is known, to show it in the likes.
        item: Option<ScTrackItem>,
        lists: Lists,
        edit: SongEdit,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SongEdit {
    Remove,
    /// `add`: like the song if it is not liked.
    Top { add: bool },
}

pub enum ScResponse {
    SessionRestored(Option<ScUser>),
    SignedIn(ScUser),
    SignedOut,
    AuthError(String),
    SearchTracksResults {
        request_id: RequestId,
        result: Result<Vec<ScTrackItem>, String>,
    },
    PlaylistsResults {
        request_id: RequestId,
        result: Result<Vec<ScPlaylist>, String>,
    },
    LikesResults {
        request_id: RequestId,
        result: Result<Vec<ScTrackItem>, String>,
    },
    PlaylistTracksResults {
        request_id: RequestId,
        playlist_id: String,
        title: String,
        result: Result<Vec<ScTrackItem>, String>,
    },
    TrackResolved {
        request_id: RequestId,
        item: ScTrackItem,
        result: Result<Opened, String>,
    },
    SongEdited {
        id: String,
        title: String,
        item: Option<ScTrackItem>,
        edit: SongEdit,
        /// The lists that did change, even when `result` is an error.
        places: Vec<Place>,
        result: Result<String, String>,
    },
}

pub fn spawn_sc_worker(config_dir: PathBuf) -> (Sender<ScRequest>, Receiver<ScResponse>) {
    let (req_tx, req_rx) = crossbeam_channel::unbounded();
    let (res_tx, res_rx) = crossbeam_channel::unbounded();
    std::thread::Builder::new()
        .name("sc-worker".into())
        .spawn(move || run_worker(config_dir, req_rx, res_tx))
        .expect("failed to spawn sc-worker");
    (req_tx, res_rx)
}

fn run_worker(config_dir: PathBuf, req_rx: Receiver<ScRequest>, res_tx: Sender<ScResponse>) {
    let store = ScSecretStore::new(&config_dir);
    let mut api = ScApi::new(config_dir.join("sc-cache"), None);
    api.set_store(store.clone());
    let finder = Finder::new(config_dir.join("youtube-songs.json"));
    serve(store, api, finder, req_rx, res_tx);
}

/// How soon a profile that could not be fetched is asked for again; doubles
/// up to a minute.
const RETRY: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 5_000 });
const RETRY_MAX: Duration = Duration::from_secs(60);
const OFFLINE_NAME: &str = "SoundCloud user (offline)";

/// Signed in, profile not fetched yet.
fn offline_user(username: Option<String>) -> ScUser {
    ScUser {
        id: String::new(),
        username: username.unwrap_or_else(|| OFFLINE_NAME.into()),
    }
}

/// The stored login's user. Fetching it may renew the token, so the names are
/// added to what the store holds afterwards, never to what it held before.
fn fetch_user(store: &ScSecretStore, api: &mut ScApi) -> Result<ScUser, String> {
    let user = api.me()?;
    if let Ok(_lock) = store.lock()
        && let Ok(Some(stored)) = store.load()
    {
        let _ = store.save(&StoredScSession {
            user_id: Some(user.id.clone()),
            username: Some(user.username.clone()),
            ..stored
        });
    }
    Ok(user)
}

fn serve(
    store: ScSecretStore,
    mut api: ScApi,
    mut finder: Finder,
    req_rx: Receiver<ScRequest>,
    res_tx: Sender<ScResponse>,
) {
    // when to ask for the profile again, and the wait after that
    let mut retry: Option<(Instant, Duration)> = None;
    loop {
        let request = match retry {
            None => match req_rx.recv() {
                Ok(request) => request,
                Err(_) => break,
            },
            Some((at, wait)) => match req_rx.recv_deadline(at) {
                Ok(request) => request,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    // signed out elsewhere meanwhile: nothing left to ask about
                    if matches!(store.load(), Ok(None)) {
                        retry = None;
                        let _ = res_tx.send(ScResponse::SessionRestored(None));
                        continue;
                    }
                    match fetch_user(&store, &mut api) {
                        Ok(user) => {
                            retry = None;
                            let _ = res_tx.send(ScResponse::SessionRestored(Some(user)));
                        }
                        Err(err) if err == super::session::EXPIRED => {
                            retry = None;
                            let _ = res_tx.send(ScResponse::SessionRestored(None));
                            let _ = res_tx.send(ScResponse::AuthError(err));
                        }
                        Err(_) => {
                            retry = Some((Instant::now() + wait, (wait * 2).min(RETRY_MAX)));
                        }
                    }
                    continue;
                }
            },
        };
        match request {
            ScRequest::LoadSession => match store.load() {
                Ok(Some(stored)) if !stored.token.trim().is_empty() => {
                    api.set_token(Some(stored.token), stored.user_id.clone());
                    let user = match stored.user_id {
                        Some(id) => Some(ScUser {
                            id,
                            username: stored.username.unwrap_or_else(|| "SoundCloud user".into()),
                        }),
                        // Only a login SoundCloud has refused counts as none:
                        // no network is no reason to look signed out.
                        None => match fetch_user(&store, &mut api) {
                            Ok(user) => Some(user),
                            Err(err) if err == super::session::EXPIRED => None,
                            Err(_) => {
                                retry = Some((Instant::now() + RETRY, RETRY * 2));
                                Some(offline_user(stored.username))
                            }
                        },
                    };
                    let _ = res_tx.send(ScResponse::SessionRestored(user));
                }
                _ => {
                    let _ = res_tx.send(ScResponse::SessionRestored(None));
                }
            },
            ScRequest::SignInWithToken { token } => {
                let _ = res_tx.send(match sign_in(&store, &mut api, &token) {
                    Ok(user) => {
                        retry = user
                            .id
                            .is_empty()
                            .then(|| (Instant::now() + RETRY, RETRY * 2));
                        ScResponse::SignedIn(user)
                    }
                    Err(message) => ScResponse::AuthError(message),
                });
            }
            ScRequest::SignOut => {
                retry = None;
                api.set_token(None, None);
                let _ = store.clear();
                let _ = res_tx.send(ScResponse::SignedOut);
            }
            ScRequest::SearchTracks { request_id, query } => {
                let result = api.search_tracks(&query);
                let _ = res_tx.send(ScResponse::SearchTracksResults { request_id, result });
            }
            ScRequest::SearchPlaylists { request_id, query } => {
                let result = api.search_playlists(&query);
                let _ = res_tx.send(ScResponse::PlaylistsResults { request_id, result });
            }
            ScRequest::LoadLikes { request_id } => {
                let result = api.likes();
                let _ = res_tx.send(ScResponse::LikesResults { request_id, result });
            }
            ScRequest::LoadUserPlaylists { request_id } => {
                let result = api.user_playlists();
                let _ = res_tx.send(ScResponse::PlaylistsResults { request_id, result });
            }
            ScRequest::LoadPlaylistTracks {
                request_id,
                playlist_id,
                title,
            } => {
                let result = api.playlist_tracks(&playlist_id);
                let _ = res_tx.send(ScResponse::PlaylistTracksResults {
                    request_id,
                    playlist_id,
                    title,
                    result,
                });
            }
            ScRequest::EditSong {
                id,
                title,
                item,
                lists,
                edit,
            } => {
                let (places, result) = match edit {
                    SongEdit::Remove => api.remove_song(&id, &lists),
                    SongEdit::Top { add } => api.song_on_top(&id, &lists, add),
                };
                let _ = res_tx.send(ScResponse::SongEdited {
                    id,
                    title,
                    item,
                    edit,
                    places,
                    result,
                });
            }
            ScRequest::ResolveTrack {
                request_id,
                item,
                version,
            } => {
                let result = finder.open(&mut api, &item, &version);
                let _ = res_tx.send(ScResponse::TrackResolved {
                    request_id,
                    item,
                    result,
                });
            }
        }
    }
}

/// Tries what was pasted, on its own: the login already stored must not
/// answer for it, and stays as it was unless this one works.
pub(super) fn sign_in(
    store: &ScSecretStore,
    api: &mut ScApi,
    pasted: &str,
) -> Result<ScUser, String> {
    let mut refresh_token = super::session::pasted_refresh_token(pasted);
    let token = super::session::pasted_access_token(pasted);
    let cleaned = token.trim().trim_start_matches("OAuth ").trim().to_string();
    if cleaned.is_empty() {
        return Err("Paste the SoundCloud OAuth token (from the oauth_token cookie)".into());
    }
    let mut probe = api.probe();
    let mut last_err = String::new();
    let mut signed_in = None;
    let mut renewed_without_profile = false;
    for candidate in super::api::token_candidates(&cleaned) {
        probe.set_token(Some(candidate.clone()), None);
        match probe.me() {
            Ok(user) => {
                signed_in = Some((candidate, Some(user)));
                break;
            }
            Err(err) => last_err = err,
        }
    }
    // An access token that has run out, pasted with its refresh token.
    if signed_in.is_none()
        && let Some(spent) = &refresh_token
    {
        for candidate in super::api::token_candidates(&cleaned) {
            match probe.exchange(&candidate, spent) {
                Ok((access, next)) => {
                    probe.set_token(Some(access.clone()), None);
                    refresh_token = next.or(refresh_token);
                    // the pair is good now, whatever the profile says
                    let user = probe.me().ok();
                    renewed_without_profile = user.is_none();
                    signed_in = Some((access, user));
                    break;
                }
                Err(err) => last_err = err,
            }
        }
    }
    let Some((token, user)) = signed_in else {
        return Err(last_err);
    };
    let _ = store.save(&StoredScSession {
        token: token.clone(),
        refresh_token,
        user_id: user.as_ref().map(|u| u.id.clone()),
        username: user.as_ref().map(|u| u.username.clone()),
    });
    api.set_token(Some(token), user.as_ref().map(|u| u.id.clone()));
    match user {
        Some(user) => Ok(user),
        None if renewed_without_profile => Ok(offline_user(None)),
        None => Err(last_err),
    }
}

#[cfg(test)]
mod login_tests;
