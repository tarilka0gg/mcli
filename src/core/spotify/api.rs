use super::login::{ACCOUNTS, Pending, Session, Store, new_device_id};
use super::model::{SpPlaylist, SpTrack};
use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::form_urlencoded::byte_serialize;

const API: &str = "https://api.spotify.com/v1";
/// Renewed this long before it runs out.
const MARGIN_SECS: u64 = 120;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// The login is over; only signing in again helps.
    SignedOut,
    /// Too many requests: when to ask again. `quota`: the app's daily share is
    /// used up, so asking again soon is pointless.
    Busy {
        wait: Duration,
        quota: bool,
    },
    Other(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SignedOut => {
                out.write_str("The Spotify login has ended. Sign in again in settings (o)")
            }
            Self::Busy { wait, .. } => {
                let minutes = wait.as_secs().div_ceil(60);
                write!(
                    out,
                    "Spotify wants a break from requests: try again in {minutes} min"
                )
            }
            Self::Other(message) => out.write_str(message),
        }
    }
}

type ApiResult<T> = Result<T, ApiError>;

pub struct Page<T> {
    pub items: Vec<T>,
    /// Where the next page starts, if there is one.
    pub next: Option<u64>,
}

pub struct Api {
    agent: ureq::Agent,
    api: String,
    accounts: String,
    pub store: Store,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

fn unreachable(_: ureq::Error) -> ApiError {
    ApiError::Other("Cannot reach Spotify. Check the internet connection".into())
}

fn body(response: ureq::http::Response<ureq::Body>) -> Value {
    response.into_body().read_json().unwrap_or(Value::Null)
}

impl Api {
    pub fn new(store: Store) -> Self {
        Self::at(API.into(), ACCOUNTS.into(), store)
    }

    pub fn at(api: String, accounts: String, store: Store) -> Self {
        Self {
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(20)))
                .http_status_as_error(false)
                .user_agent(concat!("mcli/", env!("CARGO_PKG_VERSION")))
                .build()
                .new_agent(),
            api,
            accounts,
            store,
        }
    }

    pub fn begin_login(&self, client_id: &str) -> Result<Pending, String> {
        Pending::start(&self.accounts, client_id)
    }

    /// Trades the browser's code for a login and saves it.
    pub fn finish_login(
        &self,
        client_id: &str,
        pending: &Pending,
        code: &str,
    ) -> ApiResult<Session> {
        let answer = self.token_request(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &pending.redirect),
            ("client_id", client_id),
            ("code_verifier", &pending.verifier),
        ])?;
        let refresh_token = answer["refresh_token"].as_str().unwrap_or_default();
        if refresh_token.is_empty() {
            return Err(ApiError::Other("Spotify sent no login. Try again".into()));
        }
        let mut session = Session {
            client_id: client_id.into(),
            refresh_token: refresh_token.into(),
            access_token: String::new(),
            expires_at: 0,
            name: String::new(),
            device_id: new_device_id(),
        };
        take_access_token(&mut session, &answer);
        // proves that the app may be used, before anything is kept
        let me = self.send(&session.access_token, "/me")?;
        session.name = me["display_name"]
            .as_str()
            .or(me["id"].as_str())
            .unwrap_or("Spotify")
            .to_owned();
        self.save(&session)?;
        Ok(session)
    }

    fn save(&self, session: &Session) -> ApiResult<()> {
        self.store
            .save(session)
            .map_err(|error| ApiError::Other(format!("Could not save the Spotify login: {error}")))
    }

    fn token_request(&self, form: &[(&str, &str)]) -> ApiResult<Value> {
        let response = self
            .agent
            .post(format!("{}/api/token", self.accounts))
            .send_form(form.iter().copied())
            .map_err(unreachable)?;
        let status = response.status().as_u16();
        let wait = retry_after(&response);
        let answer = body(response);
        match (status, answer["error"].as_str()) {
            (200, _) => Ok(answer),
            (_, Some("invalid_grant")) => Err(ApiError::SignedOut),
            (_, Some("invalid_client")) => Err(ApiError::Other(
                "Spotify does not know this client ID. Check it in the developer dashboard".into(),
            )),
            (429, _) => Err(ApiError::Busy { wait, quota: false }),
            (status, _) => Err(ApiError::Other(format!("Spotify login: error {status}"))),
        }
    }

    /// The saved login with a token that works for a while yet. `spent`: a
    /// token Spotify has just refused.
    pub fn session(&self, spent: Option<&str>) -> ApiResult<Session> {
        let good = |session: &Session| {
            session.expires_at > now() + MARGIN_SECS && Some(session.access_token.as_str()) != spent
        };
        let session = self.store.load().ok_or(ApiError::SignedOut)?;
        if good(&session) {
            return Ok(session);
        }
        // another mcli may be renewing it right now
        let _lock = self.store.lock();
        let mut session = self.store.load().ok_or(ApiError::SignedOut)?;
        if good(&session) {
            return Ok(session);
        }
        let answer = self.token_request(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &session.refresh_token),
            ("client_id", &session.client_id),
        ])?;
        if let Some(next) = answer["refresh_token"].as_str() {
            session.refresh_token = next.into();
        }
        take_access_token(&mut session, &answer);
        self.save(&session)?;
        Ok(session)
    }

    fn get(&self, path: &str) -> ApiResult<Value> {
        let session = self.session(None)?;
        match self.send(&session.access_token, path) {
            Err(ApiError::SignedOut) => {
                let session = self.session(Some(&session.access_token))?;
                self.send(&session.access_token, path)
            }
            answer => answer,
        }
    }

    fn send(&self, token: &str, path: &str) -> ApiResult<Value> {
        let response = self
            .agent
            .get(format!("{}{path}", self.api))
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .map_err(unreachable)?;
        let status = response.status().as_u16();
        let wait = retry_after(&response);
        let answer = body(response);
        let said = answer["error"]["message"].as_str().unwrap_or_default();
        match status {
            200 => Ok(answer),
            401 => Err(ApiError::SignedOut),
            403 => Err(ApiError::Other(format!(
                "Spotify does not allow this: {said}"
            ))),
            404 => Err(ApiError::Other(
                "Spotify has nothing there (or it is private)".into(),
            )),
            429 => Err(ApiError::Busy {
                wait,
                quota: answer["error"]["reason"] == "QUOTA_EXCEEDED",
            }),
            _ => Err(ApiError::Other(format!("Spotify: error {status} {said}"))),
        }
    }

    fn page<T>(
        &self,
        path: &str,
        offset: u64,
        limit: u64,
        list: impl Fn(&Value) -> &Value,
        parse: impl Fn(&Value) -> Option<T>,
    ) -> ApiResult<Page<T>> {
        let join = if path.contains('?') { '&' } else { '?' };
        let answer = self.get(&format!("{path}{join}limit={limit}&offset={offset}"))?;
        let list = list(&answer);
        Ok(Page {
            items: list["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(parse)
                .collect(),
            next: list["next"].is_string().then_some(offset + limit),
        })
    }

    pub fn search_tracks(&self, query: &str, offset: u64) -> ApiResult<Page<SpTrack>> {
        let query: String = byte_serialize(query.as_bytes()).collect();
        self.page(
            &format!("/search?type=track&q={query}"),
            offset,
            10,
            |answer| &answer["tracks"],
            SpTrack::parse,
        )
    }

    pub fn search_playlists(&self, query: &str, offset: u64) -> ApiResult<Page<SpPlaylist>> {
        let query: String = byte_serialize(query.as_bytes()).collect();
        self.page(
            &format!("/search?type=playlist&q={query}"),
            offset,
            10,
            |answer| &answer["playlists"],
            SpPlaylist::parse,
        )
    }

    pub fn likes(&self, offset: u64) -> ApiResult<Page<SpTrack>> {
        self.page(
            "/me/tracks",
            offset,
            50,
            |answer| answer,
            |item| SpTrack::parse(&item["track"]),
        )
    }

    pub fn playlists(&self, offset: u64) -> ApiResult<Page<SpPlaylist>> {
        self.page(
            "/me/playlists",
            offset,
            50,
            |answer| answer,
            SpPlaylist::parse,
        )
    }

    pub fn songs_of(&self, list: &SpPlaylist, offset: u64) -> ApiResult<Page<SpTrack>> {
        if list.album {
            // these songs come without their album
            let album = |item: &Value| {
                let mut track = SpTrack::parse(item)?;
                track.album.clone_from(&list.title);
                track.cover_url.clone_from(&list.cover_url);
                Some(track)
            };
            let path = format!("/albums/{}/tracks", list.id);
            return self.page(&path, offset, 50, |answer| answer, album);
        }
        let path = format!("/playlists/{}/items", list.id);
        self.page(
            &path,
            offset,
            100,
            |answer| answer,
            |entry| {
                // "track" is the older name of "item"
                SpTrack::parse(&entry["item"]).or_else(|| SpTrack::parse(&entry["track"]))
            },
        )
    }

    pub fn track(&self, id: &str) -> ApiResult<SpTrack> {
        SpTrack::parse(&self.get(&format!("/tracks/{id}"))?)
            .ok_or_else(|| ApiError::Other("Spotify: this is not a song".into()))
    }

    pub fn playlist(&self, id: &str) -> ApiResult<SpPlaylist> {
        SpPlaylist::parse(&self.get(&format!(
            "/playlists/{id}?fields=id,name,owner(display_name),items(total)"
        ))?)
        .ok_or_else(|| ApiError::Other("Spotify: this is not a playlist".into()))
    }

    pub fn album(&self, id: &str) -> ApiResult<SpPlaylist> {
        SpPlaylist::parse_album(&self.get(&format!("/albums/{id}"))?)
            .ok_or_else(|| ApiError::Other("Spotify: this is not an album".into()))
    }
}

fn take_access_token(session: &mut Session, answer: &Value) {
    session.access_token = answer["access_token"].as_str().unwrap_or_default().into();
    session.expires_at = now() + answer["expires_in"].as_u64().unwrap_or(3600);
}

fn retry_after(response: &ureq::http::Response<ureq::Body>) -> Duration {
    let seconds = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok()?.trim().parse().ok());
    Duration::from_secs(seconds.unwrap_or(5))
}
