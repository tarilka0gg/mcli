use super::login::{self, Login, Proof};
use super::model::{Kind, SubList, SubRow, SubSong, many};
use crate::core::lyrics::{LyricLine, LyricsState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use ureq::ResponseExt;

/// A playlist of some ten thousand songs.
const MAX_ANSWER: u64 = 64 * 1024 * 1024;
/// As many as the API allows.
const ALBUMS: usize = 500;
/// The songs are what is looked for most; the others lead to more.
const FOUND: [(&str, &str); 3] = [("artistCount", "5"), ("albumCount", "10"), ("songCount", "200")];

/// What a list shows, and how to ask for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Place {
    Search(String),
    Starred,
    Playlists,
    Albums,
    Artists,
    In(SubList),
}

pub struct Page {
    pub rows: Vec<SubRow>,
    /// Where the next page starts.
    pub next: Option<usize>,
}

#[derive(Debug)]
pub enum Trouble {
    /// The server's own words, and the number of the error.
    Refused(u64, String),
    /// No answer, or none of such a server.
    Unreachable(String),
}

impl Trouble {
    pub fn message(self) -> String {
        match self {
            Self::Refused(44, _) => "The server does not know this API key".into(),
            Self::Refused(40 | 41, _) => "Wrong user or password".into(),
            Self::Refused(_, message) => format!("The server says: {message}"),
            Self::Unreachable(message) => message,
        }
    }
}

pub struct Client(ureq::Agent);

impl Default for Client {
    fn default() -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(8)))
            .timeout_global(Some(Duration::from_secs(40)))
            .user_agent(login::USER_AGENT)
            .http_status_as_error(false);
        Self(config.build().new_agent())
    }
}

/// Without the address, which has the login in it.
fn why(error: &ureq::Error) -> String {
    match error {
        ureq::Error::HostNotFound => "There is no server of this name".into(),
        ureq::Error::Timeout(_) => "The server does not answer".into(),
        ureq::Error::Rustls(_) | ureq::Error::Tls(_) => "The server's certificate is not trusted".into(),
        ureq::Error::Io(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
            "Nothing answers at this address. Is the server on, and the port right?".into()
        }
        // rustls hides in an io::Error
        ureq::Error::Io(error) if error.to_string().contains("certificate") => {
            "The server's certificate is not trusted".into()
        }
        _ => "The server cannot be reached. Check the address and your network".into(),
    }
}

impl Client {
    /// Where the server really is, after its redirects: from `http` to
    /// `https` at most places. Asks without the login.
    fn find(&self, server: &str) -> Result<String, Trouble> {
        let unreachable = |error: ureq::Error| Trouble::Unreachable(why(&error));
        let response = self.0.get(login::anonymous(server)).call().map_err(unreachable)?;
        let found = response.get_uri().to_string();
        match Self::read(response) {
            Ok(_) | Err(Trouble::Refused(..)) => {}
            Err(trouble) => return Err(trouble),
        }
        Ok(found.rsplit_once("/rest/").map_or(server.to_owned(), |(server, _)| server.to_owned()))
    }

    fn answer(&self, address: &str) -> Result<Value, Trouble> {
        let response = self.0.get(address).call();
        Self::read(response.map_err(|error| Trouble::Unreachable(why(&error)))?)
    }

    fn read(mut response: ureq::http::Response<ureq::Body>) -> Result<Value, Trouble> {
        let unreachable = |error: ureq::Error| Trouble::Unreachable(why(&error));
        let status = response.status();
        let body = response.body_mut().with_config().limit(MAX_ANSWER).read_to_vec().map_err(unreachable)?;
        let mut answer: Value = serde_json::from_slice(&body).unwrap_or_default();
        let answer = answer["subsonic-response"].take();
        if answer["status"] == "ok" {
            return Ok(answer);
        }
        let error = &answer["error"];
        if error.is_object() {
            let message = error["message"].as_str().filter(|message| !message.is_empty());
            let message = message.unwrap_or("an error without a reason").to_owned();
            return Err(Trouble::Refused(error["code"].as_u64().unwrap_or_default(), message));
        }
        Err(Trouble::Unreachable(if status.is_success() {
            "There is no Subsonic server at this address".into()
        } else {
            format!("There is no Subsonic server at this address (HTTP {})", status.as_u16())
        }))
    }

    fn call(&self, login: &Login, call: &str, fields: &[(&str, &str)]) -> Result<Value, Trouble> {
        self.answer(&login.address(call, fields))
    }

    /// Without a user the password is an API key.
    pub fn sign_in(&self, typed: &str, user: &str, password: &str) -> Result<Login, String> {
        let mut first = None;
        let mut found = None;
        for server in login::servers(typed)? {
            // nothing secret before it is known to be a server
            match self.find(&server) {
                Ok(server) => {
                    found = Some(server);
                    break;
                }
                Err(trouble) => first = first.or(Some(trouble.message())),
            }
        }
        let server = found.ok_or_else(|| first.unwrap_or_default())?;
        let user = user.trim().to_owned();
        if user.is_empty() {
            let proof = Proof::ApiKey(password.trim().to_owned());
            let mut login = Login { server, user, proof };
            self.call(&login, "ping", &[]).map_err(Trouble::message)?;
            if let Ok(answer) = self.call(&login, "tokenInfo", &[]) {
                login.user = answer["tokenInfo"]["username"].as_str().unwrap_or_default().to_owned();
            }
            return Ok(login);
        }
        let mut login = Login { server, user, proof: Proof::token(password) };
        match self.call(&login, "ping", &[]) {
            Ok(_) => Ok(login),
            // it cannot check a hash: its users are kept elsewhere
            Err(Trouble::Refused(41 | 42, _)) => {
                login.proof = Proof::Password(password.to_owned());
                self.call(&login, "ping", &[]).map_err(Trouble::message)?;
                Ok(login)
            }
            Err(trouble) => Err(trouble.message()),
        }
    }

    pub fn page(&self, login: &Login, place: &Place, from: usize) -> Result<Page, String> {
        let ask = |call: &str, fields: &[(&str, &str)]| self.call(login, call, fields).map_err(Trouble::message);
        let lists = |kind: Kind, items: &Value| -> Vec<SubRow> {
            let lists = many(items).iter().filter_map(|item| SubList::parse(kind, item));
            lists.map(SubRow::List).collect()
        };
        let songs = |items: &Value| -> Vec<SubRow> {
            let songs = many(items).iter().filter_map(|item| SubSong::parse(&login.server, item));
            songs.map(SubRow::Song).collect()
        };
        let mixed = |items: &Value| {
            [
                lists(Kind::Artist, &items["artist"]),
                lists(Kind::Album, &items["album"]),
                songs(&items["song"]),
            ]
            .concat()
        };
        let mut next = None;
        let rows = match place {
            Place::Search(query) => {
                let fields = [&[("query", query.as_str())][..], &FOUND[..]].concat();
                mixed(&ask("search3", &fields)?["searchResult3"])
            }
            Place::Starred => mixed(&ask("getStarred2", &[])?["starred2"]),
            Place::Playlists => lists(Kind::Playlist, &ask("getPlaylists", &[])?["playlists"]["playlist"]),
            Place::Artists => {
                let answer = ask("getArtists", &[])?;
                let letters = many(&answer["artists"]["index"]).iter();
                letters.flat_map(|letter| lists(Kind::Artist, &letter["artist"])).collect()
            }
            Place::Albums => {
                let (size, offset) = (ALBUMS.to_string(), from.to_string());
                let fields = [("type", "alphabeticalByArtist"), ("size", &*size), ("offset", &*offset)];
                let answer = ask("getAlbumList2", &fields)?;
                let albums = &answer["albumList2"]["album"];
                // some servers give fewer at a time than asked for
                next = Some(from + many(albums).len()).filter(|next| *next > from);
                lists(Kind::Album, albums)
            }
            Place::In(SubList { kind, id, .. }) => {
                let id = [("id", id.as_str())];
                match kind {
                    Kind::Artist => lists(Kind::Album, &ask("getArtist", &id)?["artist"]["album"]),
                    Kind::Album => songs(&ask("getAlbum", &id)?["album"]["song"]),
                    Kind::Playlist => songs(&ask("getPlaylist", &id)?["playlist"]["entry"]),
                }
            }
        };
        Ok(Page { rows, next })
    }

    /// Tells the server what plays, or has been played since `time`.
    pub fn scrobble(&self, login: &Login, id: &str, played_at: Option<u64>) {
        let time = played_at.unwrap_or_default().to_string();
        let fields: &[(&str, &str)] = match played_at {
            Some(_) => &[("id", id), ("submission", "true"), ("time", &time)],
            None => &[("id", id), ("submission", "false")],
        };
        let _ = self.call(login, "scrobble", fields);
    }
}

/// The song's lyrics as the server has them, for the address it plays from.
pub fn lyrics(agent: &ureq::Agent, stream: &str) -> Option<LyricsState> {
    let address = login::same_for(stream, "getLyricsBySongId")?;
    let request = agent.get(&address).header("User-Agent", login::USER_AGENT);
    let answer: Value = request.call().ok()?.body_mut().read_json().ok()?;
    parse_lyrics(&answer["subsonic-response"]["lyricsList"]["structuredLyrics"])
}

pub(super) fn parse_lyrics(found: &Value) -> Option<LyricsState> {
    let source = "music server".to_owned();
    let synced = |lyrics: &&Value| lyrics["synced"] == true;
    let found = many(found);
    if let Some(lyrics) = found.iter().find(synced) {
        // positive: the words come earlier
        let offset = lyrics["offset"].as_i64().unwrap_or_default();
        let lines = many(&lyrics["line"]).iter().filter_map(|line| {
            let time_ms = line["start"].as_i64()?.saturating_sub(offset).max(0).unsigned_abs();
            Some(LyricLine { time_ms, text: line["value"].as_str()?.trim().to_owned() })
        });
        let mut lines: Vec<_> = lines.collect();
        lines.sort_by_key(|line| line.time_ms);
        if !lines.is_empty() {
            return Some(LyricsState::Synced { lines, source });
        }
    }
    let lines = many(&found.first()?["line"]).iter();
    let lines: Vec<_> = lines.filter_map(|line| Some(line["value"].as_str()?.trim().to_owned())).collect();
    lines
        .iter()
        .any(|line| !line.is_empty())
        .then_some(LyricsState::Plain { lines, source })
}
