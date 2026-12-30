use super::model::{ScPlaylist, ScTrackItem, ScUser};
use super::secrets::ScSecretStore;
use super::session;
use crate::core::yt::matching::Wanted;
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;
use url::Url;

const API: &str = "https://api-v2.soundcloud.com";
const WEB: &str = "https://soundcloud.com/";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";
const SEARCH_LIMIT: usize = 30;
const LIST_LIMIT: usize = 50;
const MAX_JSON: u64 = 8 * 1024 * 1024;
const MAX_SEGMENT: u64 = 32 * 1024 * 1024;
const MAX_CACHE_BYTES: u64 = 512 * 1024 * 1024;

static SHARED_CLIENT_ID: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static CLIENT_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"client_id["']?\s*[:=]\s*["']([a-zA-Z0-9]{20,40})["']"#).unwrap()
});
static SCRIPT_SRC_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https://a-v2\.sndcdn\.com/assets/[^\s"'<>]+\.js"#).unwrap());

#[derive(Debug, Clone)]
pub enum ResolvedScAudio {
    Stream {
        url: String,
        ext: String,
        codec: String,
    },
    CachedFile {
        path: PathBuf,
        ext: String,
        codec: String,
    },
}

/// How the error for tracks SoundCloud only streams to its own apps begins;
/// the reason follows.
pub const NO_STREAM: &str = "Locked on SoundCloud";

/// Why a song has no sound.
pub struct Refusal {
    pub message: String,
    /// The song is there but locked: what to look for elsewhere.
    pub wanted: Option<Wanted>,
}

impl From<String> for Refusal {
    fn from(message: String) -> Self {
        Self { message, wanted: None }
    }
}

pub struct ScApi {
    agent: ureq::Agent,
    token: Option<String>,
    client_id: Option<String>,
    user_id: Option<String>,
    cache_dir: PathBuf,
    /// Where the login lives, so an expiring token can be renewed.
    store: Option<ScSecretStore>,
    /// SoundCloud's API and token addresses; tests point them at a fake server.
    pub(crate) api_base: String,
    pub(super) token_url: String,
    /// SoundCloud's bot protection asked for a browser: no new likes until then.
    pub(super) likes_blocked: Option<std::time::Instant>,
}

/// SoundCloud answered a change with its puzzle for browsers.
pub(super) const BROWSER_CHECK: &str = "SoundCloud only allows this in a browser right now";

impl ScApi {
    /// A second client with the same login, for parallel downloads.
    pub fn fork(&self) -> Self {
        let mut other = Self::new(self.cache_dir.clone(), self.token.clone());
        other.user_id = self.user_id.clone();
        other.client_id = self.client_id.clone();
        other.store = self.store.clone();
        other.api_base = self.api_base.clone();
        other.token_url = self.token_url.clone();
        other
    }

    pub fn new(cache_dir: PathBuf, token: Option<String>) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(45)))
            .user_agent(USER_AGENT)
            .build()
            .new_agent();
        Self {
            agent,
            token: token.map(|t| normalize_token(&t)).filter(|t| !t.is_empty()),
            client_id: None,
            user_id: None,
            cache_dir,
            store: None,
            api_base: API.into(),
            token_url: session::TOKEN_URL.into(),
            likes_blocked: None,
        }
    }

    /// The same servers and client id, without a login or a store: to try a
    /// pasted token without the stored login standing in for it.
    pub(super) fn probe(&self) -> Self {
        let mut other = self.fork();
        other.set_token(None, None);
        other.store = None;
        other
    }

    /// Trades a refresh token for a new pair (the old one is then spent).
    pub(super) fn exchange(
        &self,
        access: &str,
        refresh_token: &str,
    ) -> Result<(String, Option<String>), String> {
        session::exchange(&self.agent, &self.token_url, access, refresh_token)
    }

    pub fn set_token(&mut self, token: Option<String>, user_id: Option<String>) {
        self.token = token.map(|t| normalize_token(&t)).filter(|t| !t.is_empty());
        self.user_id = user_id;
    }

    /// Renew the login through this store when the token expires.
    pub fn set_store(&mut self, store: ScSecretStore) {
        self.store = Some(store);
    }

    /// Swap an expiring (or refused, with `force`) token for a fresh one.
    fn renew(&mut self, force: bool) -> Result<(), String> {
        let (Some(store), Some(token)) = (&self.store, &self.token) else {
            return Err(session::EXPIRED.into());
        };
        let renewed = session::refresh(store, &self.agent, &self.token_url, token, force)?;
        self.token = Some(normalize_token(&renewed.token)).filter(|t| !t.is_empty());
        Ok(())
    }

    /// For requests that work without a login: use it if it is valid or can
    /// be renewed; otherwise go as a guest instead of sending a dead token.
    fn optional_auth(&mut self) -> bool {
        if self.token.as_deref().is_some_and(session::needs_refresh) && self.renew(false).is_err() {
            return false;
        }
        self.token.is_some()
    }

    fn shared_slot() -> &'static Mutex<Option<String>> {
        SHARED_CLIENT_ID.get_or_init(|| Mutex::new(None))
    }

    fn invalidate_client_id(&mut self) {
        self.client_id = None;
        if let Ok(mut slot) = Self::shared_slot().lock() {
            *slot = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn set_client_id(&mut self, id: &str) {
        self.client_id = Some(id.into());
    }

    #[cfg(test)]
    pub(super) fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    fn ensure_client_id(&mut self) -> Result<String, String> {
        if let Some(id) = &self.client_id {
            return Ok(id.clone());
        }
        if let Some(id) = Self::shared_slot()
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
        {
            self.client_id = Some(id.clone());
            return Ok(id);
        }
        let id = self.discover_client_id()?;
        self.client_id = Some(id.clone());
        if let Ok(mut slot) = Self::shared_slot().lock() {
            *slot = Some(id.clone());
        }
        Ok(id)
    }

    fn discover_client_id(&self) -> Result<String, String> {
        let page = self.get_text(WEB)?;
        if let Some(id) = find_client_id(&page) {
            return Ok(id);
        }
        let mut last_error = None;
        let scripts = extract_asset_scripts(&page);
        for script in scripts.into_iter().rev().take(16) {
            match self.get_text(&script) {
                Ok(source) => {
                    if let Some(id) = find_client_id(&source) {
                        return Ok(id);
                    }
                }
                Err(err) => last_error = Some(err),
            }
        }
        Err(last_error
            .unwrap_or_else(|| "Could not get a SoundCloud client_id. Try again later".into()))
    }

    fn get_bytes(&self, url: &str, auth: bool, limit: u64) -> Result<(u16, Vec<u8>), String> {
        let mut req = self.agent.get(url);
        if auth && let Some(token) = self.token.as_deref() {
            let value = if token.starts_with("Bearer ") {
                token.to_string()
            } else {
                format!("OAuth {token}")
            };
            req = req.header("Authorization", &value);
        }
        let mut response = req
            .config()
            .http_status_as_error(false)
            .build()
            .call()
            .map_err(|_| "SoundCloud is unreachable. Check your internet or VPN".to_string())?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(limit)
            .read_to_end(&mut body)
            .map_err(|_| "Could not read the SoundCloud response".to_string())?;
        Ok((status, body))
    }

    fn get_text(&self, url: &str) -> Result<String, String> {
        let (status, body) = self.get_bytes(url, false, MAX_JSON)?;
        if !(200..300).contains(&status) {
            return Err(sc_http_error(status));
        }
        Ok(String::from_utf8_lossy(&body)
            .trim_start_matches('\u{feff}')
            .to_string())
    }

    pub(super) fn get_json(
        &mut self,
        path_or_url: &str,
        params: &[(&str, &str)],
        auth: bool,
    ) -> Result<Value, String> {
        if auth && self.token.as_deref().is_some_and(session::needs_refresh) {
            self.renew(false)?;
        }
        let mut renewed = false;
        for attempt in 0..3 {
            let client_id = self.ensure_client_id()?;
            let url = if path_or_url.starts_with("http://") || path_or_url.starts_with("https://") {
                with_client_id(path_or_url, &client_id)?
            } else {
                api_url(&self.api_base, path_or_url, &client_id, params)?
            };
            let (status, body) = self.get_bytes(&url, auth, MAX_JSON)?;
            if (status == 401 || status == 403) && attempt == 0 && !auth {
                self.invalidate_client_id();
                continue;
            }
            if status == 401 && auth && !renewed && self.store.is_some() && self.token.as_deref().and_then(session::jwt_claims).is_some() {
                renewed = true;
                self.renew(true)?;
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(sc_http_error(status));
            }
            return serde_json::from_slice(&body)
                .map_err(|_| "Invalid SoundCloud JSON response".to_string());
        }
        Err("SoundCloud rejected the request".into())
    }

    /// A request that changes the account; answers with the HTTP status.
    pub(super) fn write(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<u16, String> {
        if self.token.as_deref().is_some_and(session::needs_refresh) {
            self.renew(false)?;
        }
        let mut renewed = false;
        loop {
            let Some(token) = self.token.clone() else {
                return Err("not logged in to SoundCloud (Shift+L)".into());
            };
            let client_id = self.ensure_client_id()?;
            let url = api_url(&self.api_base, path, &client_id, &[])?;
            let auth = if token.starts_with("Bearer ") {
                token
            } else {
                format!("OAuth {token}")
            };
            let request = ureq::http::Request::builder()
                .method(method)
                .uri(url)
                .header("Authorization", auth)
                .header("Origin", "https://soundcloud.com")
                .header("Referer", WEB)
                .header("Content-Type", "application/json")
                .body(body.map(Value::to_string).unwrap_or_default())
                .map_err(|_| "Invalid SoundCloud address")?;
            let request = self
                .agent
                .configure_request(request)
                .http_status_as_error(false)
                .allow_non_standard_methods(true)
                .build();
            let mut response = self
                .agent
                .run(request)
                .map_err(|_| "SoundCloud is unreachable. Check your internet or VPN")?;
            let status = response.status().as_u16();
            if status == 401 && !renewed && self.store.is_some() {
                renewed = true;
                self.renew(true)?;
                continue;
            }
            // Its bot protection answers 403 with the address of a puzzle.
            if status == 403
                && response
                    .body_mut()
                    .read_json::<Value>()
                    .is_ok_and(|reply| reply.get("url").is_some())
            {
                return Err(BROWSER_CHECK.into());
            }
            return Ok(status);
        }
    }

    pub fn me(&mut self) -> Result<ScUser, String> {
        if self.token.is_none() {
            return Err("SoundCloud: sign in with an OAuth token (press L)".into());
        }
        let value = self.get_json("/me", &[], true)?;
        let user = parse_user(&value)
            .ok_or_else(|| "SoundCloud returned an invalid profile".to_string())?;
        self.user_id = Some(user.id.clone());
        Ok(user)
    }

    pub(super) fn ensure_user_id(&mut self) -> Result<String, String> {
        if let Some(id) = &self.user_id {
            return Ok(id.clone());
        }
        Ok(self.me()?.id)
    }

    pub fn search_tracks(&mut self, query: &str) -> Result<Vec<ScTrackItem>, String> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        if query.starts_with("https://soundcloud.com/")
            || query.starts_with("http://soundcloud.com/")
        {
            return self.resolve_url_tracks(query);
        }
        let limit = SEARCH_LIMIT.to_string();
        let value = self.get_json(
            "/search/tracks",
            &[
                ("q", query),
                ("limit", &limit),
                ("linked_partitioning", "1"),
            ],
            false,
        )?;
        Ok(collection(&value).iter().filter_map(parse_track).collect())
    }

    pub fn resolve_url_tracks(&mut self, target_url: &str) -> Result<Vec<ScTrackItem>, String> {
        let auth = self.optional_auth();
        let value = self.get_json("/resolve", &[("url", target_url)], auth)?;
        match value.get("kind").and_then(Value::as_str) {
            Some("track") => Ok(parse_track(&value).into_iter().collect()),
            Some("playlist") => self.extract_playlist_tracks(&value),
            _ => Err("No SoundCloud tracks found for this link".into()),
        }
    }

    pub fn search_playlists(&mut self, query: &str) -> Result<Vec<ScPlaylist>, String> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let limit = SEARCH_LIMIT.to_string();
        let value = self.get_json(
            "/search/playlists_without_albums",
            &[
                ("q", query),
                ("limit", &limit),
                ("linked_partitioning", "1"),
            ],
            false,
        )?;
        Ok(collection(&value)
            .iter()
            .filter_map(parse_playlist)
            .collect())
    }

    pub fn likes(&mut self) -> Result<Vec<ScTrackItem>, String> {
        if self.token.is_none() {
            return Err("Sign in to see SoundCloud likes (press L)".into());
        }
        let user_id = self.ensure_user_id()?;
        let limit = LIST_LIMIT.to_string();
        let value = self.get_json(
            &format!("/users/{user_id}/likes"),
            &[("limit", &limit), ("linked_partitioning", "1")],
            true,
        )?;
        Ok(collection(&value)
            .iter()
            .filter_map(|entry| entry.get("track").and_then(parse_track))
            .collect())
    }

    /// Every liked track, following `next_href` pages (newest first).
    pub fn likes_all(&mut self) -> Result<Vec<ScTrackItem>, String> {
        if self.token.is_none() {
            return Err("Sign in to see SoundCloud likes (press L)".into());
        }
        let user_id = self.ensure_user_id()?;
        let limit = "200".to_string();
        let mut value = self.get_json(
            &format!("/users/{user_id}/likes"),
            &[("limit", &limit), ("linked_partitioning", "1")],
            true,
        )?;
        let mut out = Vec::new();
        for _ in 0..100 {
            out.extend(
                collection(&value)
                    .iter()
                    .filter_map(|entry| entry.get("track").and_then(parse_track)),
            );
            let Some(next) = value
                .get("next_href")
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                break;
            };
            value = self.get_json(&next, &[], true)?;
        }
        Ok(out)
    }

    /// Fetches a small public resource such as artwork.
    pub fn fetch_bytes(&self, url: &str, limit: u64) -> Option<Vec<u8>> {
        match self.get_bytes(url, false, limit) {
            Ok((status, bytes)) if (200..300).contains(&status) && !bytes.is_empty() => Some(bytes),
            _ => None,
        }
    }

    /// Streams a resolved audio URL into `path`.
    pub fn download_to_file(&self, url: &str, path: &Path) -> Result<(), String> {
        // A whole track, maybe an hour long, on a slow line: the 45 s limit
        // of the other requests would cut it off.
        let mut response = self
            .agent
            .get(url)
            .config()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30 * 60)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .build()
            .call()
            .map_err(|_| "SoundCloud is unreachable. Check your internet or VPN".to_string())?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(sc_http_error(status));
        }
        let mut file = fs::File::create(path).map_err(|_| "Could not create file")?;
        std::io::copy(
            &mut response.body_mut().as_reader().take(1024 * 1024 * 1024),
            &mut file,
        )
        .map_err(|_| "SoundCloud download error")?;
        Ok(())
    }

    pub fn user_playlists(&mut self) -> Result<Vec<ScPlaylist>, String> {
        if self.token.is_none() {
            return Err(
                "Sign in (L) for personal SoundCloud collections, or search with /".into(),
            );
        }
        let user_id = self.ensure_user_id()?;
        let limit = LIST_LIMIT.to_string();
        let value = self.get_json(
            &format!("/users/{user_id}/playlists"),
            &[("limit", &limit), ("linked_partitioning", "1")],
            true,
        )?;
        let mut playlists: Vec<ScPlaylist> = collection(&value)
            .iter()
            .filter_map(parse_playlist)
            .collect();
        // Also include liked playlists from /users/{id}/playlist_likes
        if let Ok(liked) = self.get_json(
            &format!("/users/{user_id}/playlist_likes"),
            &[("limit", &limit), ("linked_partitioning", "1")],
            true,
        ) {
            for entry in collection(&liked) {
                if let Some(pl) = entry.get("playlist").and_then(parse_playlist)
                    && !playlists.iter().any(|existing| existing.id == pl.id)
                {
                    playlists.push(pl);
                }
            }
        }
        Ok(playlists)
    }

    /// The user's own playlists, without the liked ones.
    pub(super) fn own_playlists(&mut self) -> Result<Vec<ScPlaylist>, String> {
        let user_id = self.ensure_user_id()?;
        let value = self.get_json(
            &format!("/users/{user_id}/playlists"),
            &[("limit", "200"), ("linked_partitioning", "1")],
            true,
        )?;
        Ok(collection(&value).iter().filter_map(parse_playlist).collect())
    }

    pub fn playlist_tracks(&mut self, playlist_id: &str) -> Result<Vec<ScTrackItem>, String> {
        let auth = self.optional_auth();
        let value = self.get_json(&format!("/playlists/{playlist_id}"), &[], auth)?;
        self.extract_playlist_tracks(&value)
    }

    fn extract_playlist_tracks(&mut self, playlist: &Value) -> Result<Vec<ScTrackItem>, String> {
        let raw_tracks = playlist
            .get("tracks")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut missing_ids = Vec::new();
        for entry in raw_tracks {
            if entry.get("title").and_then(Value::as_str).is_none()
                && let Some(id) = json_id(entry.get("id"))
            {
                missing_ids.push(id);
            }
        }
        let hydrated = if missing_ids.is_empty() {
            HashMap::new()
        } else {
            self.hydrate_tracks(&missing_ids)?
        };
        let mut out = Vec::with_capacity(raw_tracks.len());
        for entry in raw_tracks {
            if let Some(track) = parse_track(entry) {
                out.push(track);
            } else if let Some(id) = json_id(entry.get("id"))
                && let Some(track) = hydrated.get(&id)
            {
                out.push(track.clone());
            }
        }
        Ok(out)
    }

    fn hydrate_tracks(&mut self, ids: &[String]) -> Result<HashMap<String, ScTrackItem>, String> {
        let mut map = HashMap::new();
        for chunk in ids.chunks(50) {
            let joined = chunk.join(",");
            let auth = self.optional_auth();
            if let Ok(value) = self.get_json("/tracks", &[("ids", &joined)], auth) {
                for entry in value.as_array().map(Vec::as_slice).unwrap_or_default() {
                    if let Some(track) = parse_track(entry) {
                        map.insert(track.id.clone(), track);
                    }
                }
            }
        }
        Ok(map)
    }

    fn save_cover_sidecar(&self, item: &ScTrackItem, audio: &Path) {
        let Some(url) = item.artwork_url.as_deref() else {
            return;
        };
        let sidecar = crate::core::art::cover_sidecar_path(audio);
        if sidecar.is_file() {
            return;
        }
        let urls = [url.to_string(), url.replace("-t500x500.", "-large.")];
        for url in urls.iter() {
            if let Ok((200, bytes)) = self.get_bytes(url, false, 4 * 1024 * 1024)
                && !bytes.is_empty()
            {
                let _ = fs::write(&sidecar, &bytes);
                return;
            }
        }
    }

    pub fn resolve_audio(&mut self, item: &ScTrackItem) -> Result<ResolvedScAudio, String> {
        self.open_song(item).map_err(|refusal| refusal.message)
    }

    pub fn open_song(&mut self, item: &ScTrackItem) -> Result<ResolvedScAudio, Refusal> {
        let track_id: String = item.id.chars().filter(char::is_ascii_digit).collect();
        let track_id = if track_id.is_empty() {
            item.id.as_str()
        } else {
            track_id.as_str()
        };
        let mut auth = self.optional_auth();
        let address = format!("/tracks/{track_id}");
        let mut track = self.get_json(&address, &[], auth)?;
        let mut candidates = stream_candidates(&track);
        // With a login SoundCloud may only offer the encrypted streams of its
        // own apps, and visitors a plain one.
        if candidates.is_empty()
            && auth
            && let Ok(open) = self.get_json(&address, &[], false)
        {
            candidates = stream_candidates(&open);
            if !candidates.is_empty() {
                (track, auth) = (open, false);
            }
        }
        if candidates.is_empty() {
            return Err(Refusal {
                message: format!("{NO_STREAM}: {}", why_locked(&track)),
                wanted: Some(wanted(&track, item)),
            });
        }
        let track_auth = track
            .get("track_authorization")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        // Prefer progressive HTTP streaming (instant start, zero disk cache).
        let mut last_error = None;
        for candidate in &candidates {
            if candidate.protocol == "progressive" {
                match self.resolve_transcoding_url(&candidate.url, &track_auth, auth) {
                    Ok(stream_url) => {
                        return Ok(ResolvedScAudio::Stream {
                            url: stream_url,
                            ext: candidate.ext.clone(),
                            codec: candidate.codec.clone(),
                        });
                    }
                    Err(err) => last_error = Some(err),
                }
            }
        }

        // Fallback to HLS segment assembly into bounded local cache.
        for candidate in &candidates {
            if candidate.protocol == "hls" {
                match self.download_hls_to_cache(item, candidate, &track_auth, auth) {
                    Ok(path) => {
                        // The cached file is played as a local track, which loses the
                        // artwork URL; keep the cover next to it for the art loader.
                        self.save_cover_sidecar(item, &path);
                        return Ok(ResolvedScAudio::CachedFile {
                            path,
                            ext: candidate.ext.clone(),
                            codec: candidate.codec.clone(),
                        });
                    }
                    Err(err) => last_error = Some(err),
                }
            }
        }

        Err(last_error
            .unwrap_or_else(|| "Could not open the SoundCloud stream".to_owned())
            .into())
    }

    fn resolve_transcoding_url(
        &mut self,
        transcoding_url: &str,
        track_auth: &str,
        auth: bool,
    ) -> Result<String, String> {
        let client_id = self.ensure_client_id()?;
        let mut url =
            Url::parse(transcoding_url).map_err(|_| "Invalid SoundCloud stream link")?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("client_id", &client_id);
            if !track_auth.is_empty() {
                q.append_pair("track_authorization", track_auth);
            }
        }
        let value = self.get_json(url.as_str(), &[], auth)?;
        value
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "SoundCloud returned no stream URL".into())
    }

    fn download_hls_to_cache(
        &mut self,
        item: &ScTrackItem,
        candidate: &TranscodingCandidate,
        track_auth: &str,
        auth: bool,
    ) -> Result<PathBuf, String> {
        fs::create_dir_all(&self.cache_dir)
            .map_err(|_| "Could not create the SoundCloud cache folder")?;
        let final_path =
            self.cache_dir
                .join(format!("sc-{}.{}", sanitize_id(&item.id), candidate.ext));
        if final_path.is_file() && fs::metadata(&final_path).is_ok_and(|meta| meta.len() > 1024) {
            super::save::ensure_unfragmented(&final_path);
            return Ok(final_path);
        }

        let playlist_url = self.resolve_transcoding_url(&candidate.url, track_auth, auth)?;
        let m3u8 = self.get_text(&playlist_url)?;
        let segments = parse_hls_segments(&m3u8, &playlist_url);
        if segments.is_empty() {
            return Err("The SoundCloud HLS playlist has no segments".into());
        }

        // The player and the auto-save fetch the same track at the same time:
        // each writes its own file and the finished one takes the name.
        static NEXT_PART: AtomicU64 = AtomicU64::new(0);
        let tmp_path = final_path.with_extension(format!(
            "{}-{}.part",
            std::process::id(),
            NEXT_PART.fetch_add(1, Ordering::Relaxed)
        ));
        let written = self.write_segments(&segments, &tmp_path).and_then(|()| {
            fs::rename(&tmp_path, &final_path)
                .map_err(|_| "Could not save the SoundCloud cache".to_string())
        });
        if let Err(error) = written {
            let _ = fs::remove_file(&tmp_path);
            return Err(error);
        }
        // Assembled HLS AAC is fragmented MP4; repack so the full length is known.
        super::save::ensure_unfragmented(&final_path);
        prune_cache_dir(&self.cache_dir, MAX_CACHE_BYTES);
        Ok(final_path)
    }
}

impl ScApi {
    fn write_segments(&self, segments: &[String], path: &Path) -> Result<(), String> {
        let mut file =
            fs::File::create(path).map_err(|_| "Could not write the SoundCloud cache file")?;
        for url in segments {
            let (status, bytes) = self.get_bytes(url, false, MAX_SEGMENT)?;
            if !(200..300).contains(&status) {
                return Err(sc_http_error(status));
            }
            file.write_all(&bytes)
                .map_err(|_| "SoundCloud cache write error")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TranscodingCandidate {
    protocol: String,
    url: String,
    ext: String,
    codec: String,
}

/// Streams there are, but none that is whole and plain.
fn is_locked(track: &Value) -> bool {
    let streams = track["media"]["transcodings"].as_array();
    track["policy"] == "BLOCK"
        || streams.is_some_and(|streams| !streams.is_empty()) && stream_candidates(track).is_empty()
}

fn why_locked(track: &Value) -> &'static str {
    let streams = track["media"]["transcodings"].as_array();
    let mut streams = streams.into_iter().flatten();
    if track["policy"] == "BLOCK" {
        "blocked in your country"
    } else if track["policy"] == "SNIP" || streams.clone().any(|stream| stream["snipped"] == true) {
        "30-second preview without Go+"
    } else if streams.any(|stream| {
        let protocol = stream["format"]["protocol"].as_str();
        protocol.is_some_and(|protocol| protocol.contains("encrypted"))
    }) {
        "encrypted for its own apps"
    } else {
        "no stream"
    }
}

/// What tells the song apart elsewhere. Labels say who made it and give the
/// recording's number; the uploader may be the label itself.
fn wanted(track: &Value, item: &ScTrackItem) -> Wanted {
    let label = &track["publisher_metadata"];
    let text = |name: &str| label[name].as_str().map(str::trim).filter(|text| !text.is_empty());
    let mut artists = vec![item.artist.clone()];
    if let Some(artist) = text("artist") {
        artists.insert(0, artist.to_owned());
    }
    artists.dedup();
    Wanted {
        title: item.title.clone(),
        artists,
        duration_ms: track["full_duration"].as_u64().or(item.duration_ms),
        explicit: label["explicit"].as_bool(),
        isrc: text("isrc").map(str::to_owned),
    }
}

fn stream_candidates(track: &Value) -> Vec<TranscodingCandidate> {
    let Some(transcodings) = track
        .get("media")
        .and_then(|m| m.get("transcodings"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in transcodings {
        let Some(url) = entry.get("url").and_then(Value::as_str) else {
            continue;
        };
        let format = entry.get("format");
        let protocol = format
            .and_then(|f| f.get("protocol"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mime = format
            .and_then(|f| f.get("mime_type"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let is_snipped = entry
            .get("snipped")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if is_snipped || protocol.contains("encrypted") {
            continue;
        }
        let (ext, codec) = if mime.contains("mpeg") {
            ("mp3", "mp3")
        } else if mime.contains("mp4") || mime.contains("aac") {
            ("m4a", "aac")
        } else if mime.contains("ogg") || mime.contains("opus") {
            ("ogg", "opus")
        } else {
            continue;
        };
        if protocol == "progressive" || protocol == "hls" {
            out.push(TranscodingCandidate {
                protocol: protocol.to_string(),
                url: url.to_string(),
                ext: ext.to_string(),
                codec: codec.to_string(),
            });
        }
    }
    // Prefer progressive mp3, then hls mp3, then hls m4a/ogg.
    out.sort_by_key(|c| match (c.protocol.as_str(), c.ext.as_str()) {
        ("progressive", "mp3") => 0,
        ("progressive", _) => 1,
        ("hls", "mp3") => 2,
        ("hls", "m4a") => 3,
        _ => 4,
    });
    out
}

pub(crate) fn find_client_id(source: &str) -> Option<String> {
    CLIENT_ID_RE
        .captures(source)
        .and_then(|cap| cap.get(1))
        .map(|m| m.as_str().to_string())
}

pub(crate) fn extract_asset_scripts(html: &str) -> Vec<String> {
    SCRIPT_SRC_RE
        .find_iter(html)
        .map(|m| m.as_str().to_string())
        .collect()
}

pub(crate) fn parse_hls_segments(m3u8: &str, base_url: &str) -> Vec<String> {
    let base = Url::parse(base_url).ok();
    let mut out = Vec::new();
    for line in m3u8.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("#EXT-X-MAP:") {
            if let Some(uri_part) = rest.split("URI=\"").nth(1)
                && let Some(uri) = uri_part.split('"').next()
                && let Some(resolved) = resolve_segment_url(uri, base.as_ref())
            {
                out.push(resolved);
            }
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some(resolved) = resolve_segment_url(trimmed, base.as_ref()) {
            out.push(resolved);
        }
    }
    out
}

fn resolve_segment_url(raw: &str, base: Option<&Url>) -> Option<String> {
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return Some(raw.to_string());
    }
    base.and_then(|b| b.join(raw).ok()).map(String::from)
}

fn api_url(
    base: &str,
    path: &str,
    client_id: &str,
    params: &[(&str, &str)],
) -> Result<String, String> {
    let mut url =
        Url::parse(&format!("{base}{path}")).map_err(|_| "Invalid SoundCloud address")?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", client_id);
        for (k, v) in params {
            q.append_pair(k, v);
        }
    }
    Ok(url.into())
}

fn with_client_id(href: &str, client_id: &str) -> Result<String, String> {
    let mut url = Url::parse(href).map_err(|_| "Invalid SoundCloud link")?;
    if !url
        .query_pairs()
        .any(|(k, _)| k.eq_ignore_ascii_case("client_id"))
    {
        url.query_pairs_mut().append_pair("client_id", client_id);
    }
    Ok(url.into())
}

pub(super) fn collection(value: &Value) -> &[Value] {
    value
        .get("collection")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

pub(super) fn json_id(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    }
}

fn parse_user(value: &Value) -> Option<ScUser> {
    let id = json_id(value.get("id"))?;
    let username = value
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or("SoundCloud user")
        .trim()
        .to_string();
    Some(ScUser { id, username })
}

pub(crate) fn parse_track(value: &Value) -> Option<ScTrackItem> {
    let id = json_id(value.get("id"))?;
    let title = value
        .get("title")
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    if title.is_empty() {
        return None;
    }
    let artist = value
        .get("user")
        .and_then(|u| u.get("username"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("SoundCloud")
        .to_string();
    let duration_ms = value
        .get("full_duration")
        .or_else(|| value.get("duration"))
        .and_then(Value::as_u64);
    let artwork_url = value
        .get("artwork_url")
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .get("user")
                .and_then(|u| u.get("avatar_url"))
                .and_then(Value::as_str)
        })
        .map(|url| url.replace("-large.", "-t500x500."));
    let permalink_url = value
        .get("permalink_url")
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(ScTrackItem {
        id,
        title,
        artist,
        duration_ms,
        artwork_url,
        permalink_url,
        locked: is_locked(value),
    })
}

pub(crate) fn parse_playlist(value: &Value) -> Option<ScPlaylist> {
    let id = json_id(value.get("id"))?;
    let title = value
        .get("title")
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    if title.is_empty() {
        return None;
    }
    let author = value
        .get("user")
        .and_then(|u| u.get("username"))
        .and_then(Value::as_str)
        .unwrap_or("SoundCloud")
        .trim()
        .to_string();
    let track_count = value
        .get("track_count")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or_default();
    let artwork_url = value
        .get("artwork_url")
        .and_then(Value::as_str)
        .map(|url| url.replace("-large.", "-t500x500."));
    Some(ScPlaylist {
        id,
        title,
        author,
        track_count,
        artwork_url,
    })
}

fn sanitize_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if cleaned.is_empty() {
        "track".into()
    } else {
        cleaned
    }
}

fn prune_cache_dir(dir: &Path, max_bytes: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            Some((e.path(), meta.len(), modified))
        })
        .collect();
    let mut total: u64 = files.iter().map(|(_, len, _)| *len).sum();
    if total <= max_bytes {
        return;
    }
    files.sort_by_key(|(_, _, modified)| *modified);
    for (path, len, _) in files {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// Trims the token and strips a leading `OAuth ` (a leading `Bearer ` is kept
/// so the auth scheme survives storage).
/// Accepts whatever the user copied: the bare value, `OAuth <v>`, `Bearer <v>`,
/// an `Authorization:` header, `oauth_token=<v>`, a whole cookie header, a
/// copied DevTools cookie row, with or without quotes.
fn normalize_token(raw: &str) -> String {
    const SEP: &[char] = &['=', ':', ' ', '\t', '"', '\''];
    let mut text = raw.trim();
    if let Some(pos) = text.to_ascii_lowercase().find("oauth_token") {
        let rest = text[pos + "oauth_token".len()..].trim_start_matches(SEP);
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ';' | ',' | '"' | '\''))
            .unwrap_or(rest.len());
        return rest[..end].to_string();
    }
    if text.len() >= 14 && text[..14].eq_ignore_ascii_case("authorization:") {
        text = text[14..].trim();
    }
    text = text.trim_matches(|c| c == '"' || c == '\'').trim();
    if text.len() > 6 && text[..6].eq_ignore_ascii_case("oauth ") {
        text = text[6..].trim();
    }
    if text.len() > 7 && text[..7].eq_ignore_ascii_case("bearer ") {
        return format!("Bearer {}", text[7..].trim().trim_matches(|c| c == '"' || c == '\''));
    }
    text.trim_matches(|c| c == '"' || c == '\'').to_string()
}

fn percent_decode(input: &str) -> String {
    let b = input.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&input[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Turns whatever the user pasted into tokens worth trying. Newer SoundCloud
/// `oauth_token` cookies are a (possibly percent-encoded) JSON array of strings;
/// each element is a candidate, tried with both `OAuth` and `Bearer` schemes.
pub fn token_candidates(raw: &str) -> Vec<String> {
    let mut text = normalize_token(raw);
    let mut bearer = false;
    if let Some(rest) = text.strip_prefix("Bearer ") {
        text = rest.trim().to_string();
        bearer = true;
    }
    if text.contains('%') {
        text = percent_decode(&text);
    }
    let parts: Vec<String> = match serde_json::from_str::<Value>(&text) {
        Ok(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::to_string)
            .collect(),
        Ok(Value::String(one)) => vec![one],
        _ => vec![text],
    };
    let mut out = Vec::new();
    for part in parts.into_iter().filter(|p| !p.is_empty()) {
        if bearer {
            out.push(format!("Bearer {part}"));
            out.push(part);
        } else {
            out.push(part.clone());
            out.push(format!("Bearer {part}"));
        }
    }
    out
}

pub(super) fn sc_http_error(status: u16) -> String {
    match status {
        401 | 403 => format!("SoundCloud: sign-in required (L) or access restricted (HTTP {status})"),
        404 => "SoundCloud: track or collection not found".into(),
        429 => "SoundCloud: too many requests, try again shortly".into(),
        code => format!("SoundCloud: HTTP {code}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A track streamed as segments, served by the loopback; `/seg2` is slow,
    /// and missing when `broken`.
    fn hls_server(broken: bool) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let base = url.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let base = base.clone();
                std::thread::spawn(move || {
                    use std::io::BufRead;
                    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    let _ = reader.read_line(&mut first);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 2 {
                        line.clear();
                    }
                    let mut status = "200 OK";
                    let body = if first.starts_with("GET /stream") {
                        format!(r#"{{"url":"{base}/list.m3u8"}}"#)
                    } else if first.starts_with("GET /list") {
                        "#EXTM3U\nseg1\nseg2\n".into()
                    } else if first.starts_with("GET /seg1") {
                        "a".repeat(4096)
                    } else {
                        std::thread::sleep(Duration::from_millis(200));
                        if broken {
                            status = "500 Broken";
                        }
                        "b".repeat(4096)
                    };
                    let mut stream = stream;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        url
    }

    fn fetch_hls(dir: &Path, base: &str) -> Result<PathBuf, String> {
        let mut api = ScApi::new(dir.to_path_buf(), None);
        api.set_client_id("abc123");
        let item = parse_track(&serde_json::json!({"id": 1, "title": "t"})).unwrap();
        let candidate = TranscodingCandidate {
            protocol: "hls".into(),
            url: format!("{base}/stream"),
            ext: "mp3".into(),
            codec: "mp3".into(),
        };
        api.download_hls_to_cache(&item, &candidate, "", false)
    }

    #[test]
    fn the_same_stream_fetched_twice_at_once_is_whole_and_a_failed_one_leaves_nothing() {
        let dir = std::env::temp_dir().join(format!("mc-hls-{}", std::process::id()));
        let good = hls_server(false);
        std::thread::scope(|scope| {
            let fetches: Vec<_> = (0..2)
                .map(|n| {
                    let (dir, good) = (&dir, &good);
                    scope.spawn(move || {
                        std::thread::sleep(Duration::from_millis(n * 100));
                        fetch_hls(dir, good)
                    })
                })
                .collect();
            for fetch in fetches {
                let path = fetch.join().unwrap().unwrap();
                let bytes = fs::read(path).unwrap();
                assert_eq!(bytes, ["a".repeat(4096), "b".repeat(4096)].concat().as_bytes());
            }
        });
        fs::remove_dir_all(&dir).unwrap();
        assert!(fetch_hls(&dir, &hls_server(true)).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn token_candidates_split_cookie_array() {
        let raw = "%5B%22aaa%22%2C%22bbb%22%5D";
        assert_eq!(
            token_candidates(raw),
            vec!["aaa", "Bearer aaa", "bbb", "Bearer bbb"]
        );
        assert_eq!(token_candidates("OAuth 2-1-x"), vec!["2-1-x", "Bearer 2-1-x"]);
        for raw in [
            "2-1-x",
            "  \"2-1-x\"\n",
            "OAuth 2-1-x",
            "oauth 2-1-x",
            "Authorization: OAuth 2-1-x",
            "oauth_token=2-1-x",
            "oauth_token\t2-1-x\t.soundcloud.com\t/\t2027-01-01",
            "sc_anonymous_id=abc; oauth_token=2-1-x; datadome=zzz",
            "\"oauth_token\": \"2-1-x\"",
        ] {
            assert_eq!(token_candidates(raw), vec!["2-1-x", "Bearer 2-1-x"], "{raw:?}");
        }
        assert_eq!(token_candidates("Bearer 2-1-x"), vec!["Bearer 2-1-x", "2-1-x"]);
    }

    #[test]
    fn extracts_client_id_and_asset_scripts() {
        let js = r#"foo({client_id:"AbCdEf0123456789AbCdEf0123456789"})"#;
        assert_eq!(
            find_client_id(js).as_deref(),
            Some("AbCdEf0123456789AbCdEf0123456789")
        );
        let html = r#"<script src="https://a-v2.sndcdn.com/assets/0-1234abcd.js"></script>"#;
        assert_eq!(
            extract_asset_scripts(html),
            vec!["https://a-v2.sndcdn.com/assets/0-1234abcd.js"]
        );
    }

    #[test]
    fn selects_progressive_mp3_before_hls_and_skips_encrypted() {
        let track: Value = serde_json::json!({
            "media": {
                "transcodings": [
                    {
                        "url": "https://api-v2.soundcloud.com/media/hls-enc",
                        "format": {"protocol": "ctr-encrypted-hls", "mime_type": "audio/mp4"}
                    },
                    {
                        "url": "https://api-v2.soundcloud.com/media/hls-mp3",
                        "format": {"protocol": "hls", "mime_type": "audio/mpeg"}
                    },
                    {
                        "url": "https://api-v2.soundcloud.com/media/prog-mp3",
                        "format": {"protocol": "progressive", "mime_type": "audio/mpeg"}
                    }
                ]
            }
        });
        let list = stream_candidates(&track);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].protocol, "progressive");
        assert_eq!(list[0].ext, "mp3");
        assert_eq!(list[1].protocol, "hls");
    }

    #[test]
    fn parses_hls_init_map_and_segments() {
        let m3u8 = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:4.0,\nseg1.m4s\nhttps://cdn.test/seg2.m4s\n";
        let segs = parse_hls_segments(m3u8, "https://cdn.test/hls/index.m3u8");
        assert_eq!(
            segs,
            vec![
                "https://cdn.test/hls/init.mp4",
                "https://cdn.test/hls/seg1.m4s",
                "https://cdn.test/seg2.m4s",
            ]
        );
    }

    #[test]
    fn parses_track_and_playlist_json() {
        let raw_track = serde_json::json!({
            "id": 987654,
            "title": "Midnight Drive",
            "duration": 215000,
            "artwork_url": "https://i1.sndcdn.com/art-large.jpg",
            "user": {"username": "SynthArtist"}
        });
        let track = parse_track(&raw_track).unwrap();
        assert_eq!(track.id, "987654");
        assert_eq!(track.artist, "SynthArtist");
        assert_eq!(
            track.artwork_url.as_deref(),
            Some("https://i1.sndcdn.com/art-t500x500.jpg")
        );

        let raw_pl = serde_json::json!({
            "id": 555,
            "title": "Late Night Mix",
            "track_count": 12,
            "user": {"username": "Curator"}
        });
        let pl = parse_playlist(&raw_pl).unwrap();
        assert_eq!(pl.id, "555");
        assert_eq!(pl.track_count, 12);
    }
}
