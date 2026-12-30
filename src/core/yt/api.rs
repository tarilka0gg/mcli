//! YouTube Music's lists, by the JSON interface its own site uses.

use super::login::{Cookies, Session, Source};
use super::model::{Page, YtPlaylist, YtTrack, page, text};
use super::streams::{YOUTUBE, agent, body, unreachable};
use ring::digest;
use serde_json::{Value, json};
use std::fmt::Write;
use std::time::{SystemTime, UNIX_EPOCH};

const MUSIC: &str = "https://music.youtube.com";
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
/// How each site names itself: name, number, version.
type Site = (&'static str, &'static str, &'static str);
const MUSIC_SITE: Site = ("WEB_REMIX", "67", "1.20251201.01.00");
const MAIN_SITE: Site = ("WEB", "1", "2.20251201.00.00");
/// A browser can be signed in to several Google accounts.
const ACCOUNTS: u32 = 6;

/// What to search for, as the site's filter buttons send it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Songs,
    Videos,
    Playlists,
}

impl Kind {
    fn filter(self) -> &'static str {
        match self {
            Self::Songs => "EgWKAQIIAWoKEAkQBRAKEAMQBA==",
            Self::Videos => "EgWKAQIQAWoKEAkQChAFEAMQBA==",
            Self::Playlists => "EgeKAQQoAEABagoQAxAEEAkQChAF",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub slot: u32,
    pub name: String,
}

pub struct Client {
    agent: ureq::Agent,
    /// Only tests ask somewhere else.
    elsewhere: Option<String>,
    login: Option<(Source, u32)>,
    cookies: Option<Cookies>,
}

impl Default for Client {
    fn default() -> Self {
        Self {
            agent: agent(USER_AGENT),
            elsewhere: None,
            login: None,
            cookies: None,
        }
    }
}

impl Client {
    #[cfg(test)]
    pub fn at(base: &str) -> Self {
        Self {
            elsewhere: Some(base.to_owned()),
            ..Self::default()
        }
    }

    pub fn use_login(&mut self, session: Option<&Session>) {
        self.login = session.map(|session| (session.source.clone(), session.slot));
        self.cookies = None;
    }

    /// The accounts of a login that may not be in use yet.
    pub fn accounts(&mut self, source: &Source) -> Result<Vec<Account>, String> {
        let cookies = source.cookies()?;
        let mut accounts: Vec<Account> = Vec::new();
        for slot in 0..ACCOUNTS {
            let sent = Some((&cookies, slot));
            let (status, answer) = self.send(MAIN_SITE, "account/accounts_list", &json!({}), sent)?;
            let name = answer.as_ref().ok().and_then(selected_account);
            match name {
                Some(name) => accounts.push(Account { slot, name }),
                None if slot == 0 && status != 401 => {
                    answer?;
                    break;
                }
                None => break,
            }
        }
        if accounts.is_empty() {
            return Err(source.refused());
        }
        Ok(accounts)
    }

    pub fn search<T>(
        &mut self,
        kind: Kind,
        query: &str,
        parse: impl Fn(&Value) -> Option<T>,
    ) -> Result<Page<T>, String> {
        let question = json!({"query": query, "params": kind.filter()});
        Ok(page(&self.ask("search", &question)?, parse))
    }

    pub fn browse<T>(
        &mut self,
        id: &str,
        parse: impl Fn(&Value) -> Option<T>,
    ) -> Result<Page<T>, String> {
        Ok(page(&self.ask("browse", &json!({"browseId": id}))?, parse))
    }

    /// The next part of a search or list.
    pub fn more<T>(
        &mut self,
        kind: Option<Kind>,
        next: &str,
        parse: impl Fn(&Value) -> Option<T>,
    ) -> Result<Page<T>, String> {
        let endpoint = if kind.is_some() { "search" } else { "browse" };
        Ok(page(&self.ask(endpoint, &json!({"continuation": next}))?, parse))
    }

    pub fn likes(&mut self) -> Result<Page<YtTrack>, String> {
        self.browse("VLLM", YtTrack::parse)
    }

    pub fn playlists(&mut self) -> Result<Page<YtPlaylist>, String> {
        self.browse("FEmusic_liked_playlists", YtPlaylist::parse)
    }

    /// With the login, if there is one: when it is not accepted it is read
    /// once more, as the browser may have renewed it.
    fn ask(&mut self, endpoint: &str, question: &Value) -> Result<Value, String> {
        let Some((source, slot)) = self.login.clone() else {
            return self.send(MUSIC_SITE, endpoint, question, None)?.1;
        };
        loop {
            let (cookies, fresh) = match self.cookies.take() {
                Some(cookies) => (cookies, false),
                None => (source.cookies()?, true),
            };
            let sent = Some((&cookies, slot));
            let (status, answer) = self.send(MUSIC_SITE, endpoint, question, sent)?;
            let refused = status == 401 || answer.as_ref().is_ok_and(signed_out);
            if !refused {
                self.cookies = Some(cookies);
                return answer;
            }
            if fresh {
                return Err(source.refused());
            }
        }
    }

    /// The HTTP status and what came with it.
    fn send(
        &self,
        (name, number, version): Site,
        endpoint: &str,
        question: &Value,
        login: Option<(&Cookies, u32)>,
    ) -> Result<(u16, Result<Value, String>), String> {
        let origin = if name == MAIN_SITE.0 { YOUTUBE } else { MUSIC };
        let base = self.elsewhere.as_deref().unwrap_or(origin);
        let mut question = question.clone();
        question["context"] = json!({
            "client": {"clientName": name, "clientVersion": version, "hl": "en"}
        });
        let mut request = self
            .agent
            .post(format!("{base}/youtubei/v1/{endpoint}?prettyPrint=false"))
            .header("Content-Type", "application/json")
            .header("Origin", origin)
            .header("X-Youtube-Client-Name", number)
            .header("X-Youtube-Client-Version", version);
        if let Some((cookies, slot)) = login {
            request = request
                .header("Authorization", proof(cookies, origin))
                .header("Cookie", &cookies.header)
                .header("X-Goog-AuthUser", slot.to_string());
        }
        let response = request.send(question.to_string()).map_err(unreachable)?;
        let status = response.status().as_u16();
        let answer = body(response).and_then(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|_| "YouTube sent something unreadable".to_owned())
        });
        Ok((status, answer))
    }
}

/// The time and the login's key, hashed for this site, as its pages do it.
fn proof(cookies: &Cookies, origin: &str) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let text = format!("{now} {} {origin}", cookies.key);
    let hash = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, text.as_bytes());
    let mut proof = format!("SAPISIDHASH {now}_");
    for byte in hash.as_ref() {
        let _ = write!(proof, "{byte:02x}");
    }
    proof
}

/// Whether the answer is one for a visitor.
fn signed_out(answer: &Value) -> bool {
    let services = answer["responseContext"]["serviceTrackingParams"].as_array();
    services
        .into_iter()
        .flatten()
        .flat_map(|service| service["params"].as_array().into_iter().flatten())
        .any(|param| param["key"] == "logged_in" && param["value"] == "0")
}

fn selected_account(value: &Value) -> Option<String> {
    match value {
        Value::Object(fields) => fields
            .get("accountItem")
            .filter(|account| account["isSelected"] == true)
            .map(|account| {
                let name = &account["accountName"];
                name["simpleText"].as_str().map_or_else(|| text(name), str::to_owned)
            })
            .filter(|name| !name.is_empty())
            .or_else(|| fields.values().find_map(selected_account)),
        Value::Array(items) => items.iter().find_map(selected_account),
        _ => None,
    }
}
