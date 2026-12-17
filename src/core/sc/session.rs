//! Keeping a SoundCloud login alive.
//!
//! The web login is a JWT access token (`oauth_token` cookie) that lives
//! 24 hours, plus a refresh token (`oauth_refresh_token` cookie). The refresh
//! token buys a new pair from `secure.soundcloud.com/oauth/token`, and every
//! renewal replaces it: the old one is spent. So renewals take a file lock and
//! re-read the stored session first; a thread or another `music` process that
//! already renewed has left the new pair there.

use super::secrets::{ScSecretStore, StoredScSession};
use base64::Engine;
use serde_json::Value;
use std::fs::OpenOptions;
use std::time::{SystemTime, UNIX_EPOCH};

const TOKEN_URL: &str = "https://secure.soundcloud.com/oauth/token";
/// Renew this long before the access token runs out.
const MARGIN_SECS: u64 = 15 * 60;
pub const EXPIRED: &str =
    "SoundCloud login expired. Press Shift+L and paste oauth_token and oauth_refresh_token again";

/// `exp` and `client_id` from a JWT access token; `None` for the older
/// opaque tokens, which do not expire.
pub fn jwt_claims(token: &str) -> Option<(u64, Option<String>)> {
    let token = token.strip_prefix("Bearer ").unwrap_or(token);
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    let exp = claims.get("exp")?.as_u64()?;
    let client = claims
        .get("client_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    Some((exp, client))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The token runs out within the margin (opaque tokens never do).
pub fn needs_refresh(token: &str) -> bool {
    jwt_claims(token).is_some_and(|(exp, _)| exp <= now() + MARGIN_SECS)
}

/// A fresh access token for `current`: the stored one if someone else has
/// renewed it meanwhile, else a renewal. `force` renews even a token that
/// looks valid (the server refused it).
pub fn refresh(
    store: &ScSecretStore,
    agent: &ureq::Agent,
    current: &str,
    force: bool,
) -> Result<StoredScSession, String> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(store.lock_path())
        .map_err(|_| "Could not lock the SoundCloud session".to_string())?;
    lock.lock()
        .map_err(|_| "Could not lock the SoundCloud session".to_string())?;
    let stored = match store.load() {
        Ok(Some(stored)) => stored,
        _ => return Err(EXPIRED.into()),
    };
    if stored.token != current && !needs_refresh(&stored.token) {
        return Ok(stored);
    }
    if !force && !needs_refresh(&stored.token) {
        return Ok(stored);
    }
    let Some(refresh_token) = stored.refresh_token.clone().filter(|t| !t.is_empty()) else {
        return Err(EXPIRED.into());
    };
    let Some(client_id) = jwt_claims(&stored.token).and_then(|(_, c)| c) else {
        return Err(EXPIRED.into());
    };
    let mut response = agent
        .post(TOKEN_URL)
        .config()
        .http_status_as_error(false)
        .build()
        .send_form([
            ("client_id", client_id.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.as_str()),
        ])
        .map_err(|_| "SoundCloud is unreachable. Check your internet or VPN".to_string())?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        // 400 invalid_grant: the refresh token was spent or revoked
        return Err(if status == 400 || status == 401 {
            EXPIRED.into()
        } else {
            format!("SoundCloud could not renew the login (HTTP {status})")
        });
    }
    let body: Value = response
        .body_mut()
        .read_json()
        .map_err(|_| "Invalid SoundCloud login response".to_string())?;
    let access = body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty());
    let Some(access) = access else {
        return Err("Invalid SoundCloud login response".into());
    };
    let renewed = StoredScSession {
        token: access.to_string(),
        refresh_token: body
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or(stored.refresh_token),
        user_id: stored.user_id,
        username: stored.username,
    };
    store
        .save(&renewed)
        .map_err(|_| "Could not save the renewed SoundCloud login".to_string())?;
    Ok(renewed)
}

/// `oauth_refresh_token` out of whatever was pasted: a cookie header, a
/// `name=value` pair, or the second of two whitespace-separated values.
pub fn pasted_refresh_token(raw: &str) -> Option<String> {
    const NAME: &str = "oauth_refresh_token";
    let lower = raw.to_ascii_lowercase();
    if let Some(pos) = lower.find(NAME) {
        let rest = raw[pos + NAME.len()..].trim_start_matches(['=', ':', ' ', '\t', '"', '\'']);
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ';' | ',' | '"' | '\''))
            .unwrap_or(rest.len());
        return Some(rest[..end].to_string()).filter(|t| !t.is_empty());
    }
    if lower.contains("oauth_token") {
        return None;
    }
    let parts: Vec<&str> = raw.split_whitespace().collect();
    match parts.as_slice() {
        [access, refresh] if access.contains('.') && !refresh.contains('.') => {
            Some((*refresh).to_string())
        }
        _ => None,
    }
}

/// The access-token part of a paste that may also hold the refresh token.
pub fn pasted_access_token(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("oauth_token") {
        // a cookie header: the token parser picks `oauth_token` out by name
        return raw.to_string();
    }
    let parts: Vec<&str> = raw.split_whitespace().collect();
    match parts.as_slice() {
        [access, refresh] if access.contains('.') && !refresh.contains('.') => {
            (*access).to_string()
        }
        _ => raw.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt(exp: u64) -> String {
        let enc = |v: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
        format!(
            "{}.{}.sig",
            enc(r#"{"alg":"RS256"}"#),
            enc(&format!(r#"{{"exp":{exp},"client_id":"abc123"}}"#))
        )
    }

    #[test]
    fn reads_expiry_and_client_from_jwt() {
        assert_eq!(jwt_claims(&jwt(42)), Some((42, Some("abc123".into()))));
        assert_eq!(jwt_claims("2-123456-789-abcdef"), None);
        assert!(needs_refresh(&jwt(now() + 60)));
        assert!(!needs_refresh(&jwt(now() + 3600)));
        assert!(!needs_refresh("2-123456-789-abcdef"));
    }

    /// Real renewal against SoundCloud on a real login:
    /// `MUSIC_SC_LIVE_DIR=~/.config/term-player cargo test live_renewal -- --ignored`
    #[test]
    #[ignore]
    fn live_renewal() {
        let dir = std::path::PathBuf::from(std::env::var("MUSIC_SC_LIVE_DIR").unwrap());
        let store = ScSecretStore::new(&dir);
        let before = store.load().unwrap().unwrap();
        let mut api = crate::core::sc::api::ScApi::new(
            std::env::temp_dir().join("mcli-live-cache"),
            Some(before.token.clone()),
        );
        api.set_store(store.clone());
        // the stored token may still be valid: force one renewal
        let renewed = refresh(
            &store,
            &ureq::Agent::new_with_defaults(),
            &before.token,
            true,
        )
        .unwrap();
        assert_ne!(renewed.token, before.token);
        let (exp, _) = jwt_claims(&renewed.token).unwrap();
        eprintln!(
            "renewed: valid for {} min, refresh token rotated: {}",
            (exp - now()) / 60,
            renewed.refresh_token != before.refresh_token
        );
        api.set_token(Some(renewed.token), renewed.user_id);
        let me = api.me().unwrap();
        eprintln!("profile ok: {}", !me.id.is_empty());
    }

    /// A dead login (expired, no refresh token) still plays public tracks:
    /// `MUSIC_SC_STALE_SESSION=<sc-session file> cargo test live_stale -- --ignored`
    #[test]
    #[ignore]
    fn live_stale_login_goes_as_guest() {
        let src = std::env::var("MUSIC_SC_STALE_SESSION").unwrap();
        let dir = std::env::temp_dir().join(format!("mcli-stale-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = ScSecretStore::new(&dir);
        let stale: StoredScSession = serde_json::from_slice(&std::fs::read(src).unwrap()).unwrap();
        assert!(needs_refresh(&stale.token) && stale.refresh_token.is_none());
        store.save(&stale).unwrap();
        let mut api = crate::core::sc::api::ScApi::new(dir.join("cache"), Some(stale.token));
        api.set_store(store);
        let tracks = api.resolve_url_tracks("https://soundcloud.com/forss/flickermood");
        let _ = std::fs::remove_dir_all(&dir);
        let tracks = tracks.unwrap();
        assert!(!tracks.is_empty());
        let audio = api.resolve_audio(&tracks[0]);
        eprintln!("resolved {} track(s), stream: {}", tracks.len(), audio.is_ok());
        assert!(audio.is_ok());
    }

    #[test]
    fn splits_pasted_pairs() {
        let access = jwt(1);
        let pair = format!("{access}  r3fr3sh");
        assert_eq!(pasted_refresh_token(&pair).as_deref(), Some("r3fr3sh"));
        assert_eq!(pasted_access_token(&pair), access);
        let header = format!(
            "sc_anonymous_id=x; oauth_token={access}; oauth_refresh_token=r3fr3sh; other=1"
        );
        assert_eq!(pasted_refresh_token(&header).as_deref(), Some("r3fr3sh"));
        assert_eq!(pasted_access_token(&header), header);
        assert_eq!(pasted_refresh_token(&access), None);
        assert_eq!(pasted_refresh_token("oauth_token=abc"), None);
    }
}
