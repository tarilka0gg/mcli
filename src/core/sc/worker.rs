use super::api::{ResolvedScAudio, ScApi};
use super::model::{ScPlaylist, ScTrackItem, ScUser};
use super::secrets::{ScSecretStore, StoredScSession};
use crate::core::types::RequestId;
use crossbeam_channel::{Receiver, Sender};
use std::path::PathBuf;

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
    },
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
        result: Result<ResolvedScAudio, String>,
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

    while let Ok(request) = req_rx.recv() {
        match request {
            ScRequest::LoadSession => match store.load() {
                Ok(Some(stored)) if !stored.token.trim().is_empty() => {
                    api.set_token(Some(stored.token.clone()), stored.user_id.clone());
                    let user = stored.user_id.map(|id| ScUser {
                        id,
                        username: stored.username.unwrap_or_else(|| "SoundCloud user".into()),
                    });
                    if user.is_some() {
                        let _ = res_tx.send(ScResponse::SessionRestored(user));
                    } else if let Ok(fetched) = api.me() {
                        let _ = store.save(&StoredScSession {
                            token: stored.token,
                            refresh_token: stored.refresh_token,
                            user_id: Some(fetched.id.clone()),
                            username: Some(fetched.username.clone()),
                        });
                        let _ = res_tx.send(ScResponse::SessionRestored(Some(fetched)));
                    } else {
                        let _ = res_tx.send(ScResponse::SessionRestored(None));
                    }
                }
                _ => {
                    let _ = res_tx.send(ScResponse::SessionRestored(None));
                }
            },
            ScRequest::SignInWithToken { token } => {
                let _ = res_tx.send(match sign_in(&store, &mut api, &token) {
                    Ok(user) => ScResponse::SignedIn(user),
                    Err(message) => ScResponse::AuthError(message),
                });
            }
            ScRequest::SignOut => {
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
            ScRequest::ResolveTrack { request_id, item } => {
                let result = api.resolve_audio(&item);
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
                    signed_in = Some((access, probe.me().map_err(|err| last_err = err).ok()));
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
    user.ok_or(last_err)
}

#[cfg(test)]
mod login_tests;
