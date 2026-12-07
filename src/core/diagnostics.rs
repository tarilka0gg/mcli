use regex::Regex;
use std::sync::LazyLock;

const REDACTED: &str = "[redacted]";

static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s"'<>]+"#).unwrap());
static NETSCAPE_COOKIE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?mi)^(?:#HttpOnly_)?[^\s]+\t(?:TRUE|FALSE)\t[^\r\n]*").unwrap());
static SECRET_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(\b(?:cookie|set-cookie|authorization|proxy-authorization)\b["']?[ \t]*[:=])[^\r\n]*(?:\r?\n[ \t]+[^\r\n]*)*"#,
    )
    .unwrap()
});
static SECRET_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        (\b(?:
            (?:__secure-[13]p)?(?:sapisid|papisid|sid|hsid|ssid|apisid|sidts|sidcc)
            | access_token | refresh_token | client_secret | device_code | id_token
            | sig | lsig | signature | s | key | token | auth
        )\b["']?[\x20\t]*[:=])[\x20\t]*
        (?:\[redacted\]|"(?:\\.|[^"\\\r\n])*(?:"|$)|'(?:\\.|[^'\\\r\n])*(?:'|$)|[^\s&,;\#"'\}\]]+)
        "#,
    )
    .unwrap()
});

pub fn redact(message: &str) -> String {
    let message = NETSCAPE_COOKIE.replace_all(message, REDACTED);
    let message = SECRET_HEADER.replace_all(&message, "$1 [redacted]");
    let message = SECRET_FIELD.replace_all(&message, "$1[redacted]");
    URL.replace_all(&message, |captures: &regex::Captures<'_>| {
        let url = &captures[0];
        let visible = url.split(['?', '#']).next().unwrap_or(url);
        let (scheme, address) = visible.split_once("://").unwrap();
        let host_end = address.find('/').unwrap_or(address.len());
        if let Some((_, host)) = address[..host_end].rsplit_once('@') {
            return format!("{scheme}://{host}{}{REDACTED}", &address[host_end..]);
        }
        if visible.len() != url.len() {
            return format!("{visible}{REDACTED}");
        }
        url.to_owned()
    })
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_cookie_and_authorization_headers_including_unknown_cookies_and_folding() {
        let input = concat!(
            "HTTP 403\r\ncOoKiE: unknown=secret-one; SID=secret-two\r\n",
            "  session=secret-three\r\n",
            "SET-COOKIE: other=secret-four; HttpOnly\r\n",
            "Authorization: SAPISIDHASH secret-five\r\n",
            "Proxy-Authorization: Basic secret-six\r\n",
            r#"response {"Cookie": "anything=secret-seven"}"#,
            "\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tARBITRARY\tsecret-eight\n",
            "Try again"
        );
        let clean = redact(input);
        assert!(!clean.contains("secret-"), "{clean}");
        assert!(clean.contains("HTTP 403"), "{clean}");
        assert!(clean.ends_with("Try again"), "{clean}");
    }

    #[test]
    fn removes_each_secret_field_in_json_form_and_plain_text() {
        for key in [
            "SAPISID",
            "PAPISID",
            "SID",
            "HSID",
            "SSID",
            "APISID",
            "__Secure-3PSID",
            "__Secure-1PAPISID",
            "access_token",
            "refresh_token",
            "client_secret",
            "device_code",
            "id_token",
            "sig",
            "lsig",
            "s",
            "key",
            "token",
            "auth",
        ] {
            let json = format!(r#"{{"{key}": "first\" secret value", "status": 403}}"#);
            let form = format!("start&{key}=fixture%20secret&keep=ok");
            let text = format!("{key}: 'second secret value'; HTTP 401");
            for input in [&json, &form, &text] {
                let clean = redact(input);
                assert!(!clean.contains("secret value") && !clean.contains("fixture%20secret"));
                assert!(clean.contains(REDACTED), "{key}: {clean}");
            }
        }
        assert_eq!(redact("task=music; status=ok"), "task=music; status=ok");
    }

    #[test]
    fn removes_userinfo_queries_and_fragments_even_with_unknown_or_encoded_parameter_names() {
        let input = "HTTP 403 on <HTTPS://user:password@radio.test/live?%73ig=one&extra=two#three>";
        let clean = redact(input);
        assert_eq!(clean, "HTTP 403 on <HTTPS://radio.test/live[redacted]>");
        assert_eq!(redact(&clean), clean);
        assert_eq!(
            redact("Fetch http://radio.test/live then https://youtube.test/watch?v=id"),
            "Fetch http://radio.test/live then https://youtube.test/watch[redacted]"
        );
    }

    #[test]
    fn stream_and_catalog_debug_output_omits_raw_urls_headers_and_opaque_tokens() {
        use crate::core::types::{TrackSource, YtTrackItem};
        use crate::core::ytm::model::{BrowseTarget, Continuation, YtmItem};

        let url = "https://example.test/stream?unknown=fixture-private";
        let source = TrackSource::HttpVod {
            url: url.into(),
            ext: "m4a".into(),
            headers: vec![("Cookie".into(), "fixture-private".into())],
            cover_url: Some(url.into()),
        };
        let track = YtTrackItem {
            id: "VideoID1234".into(),
            title: "Track".into(),
            artist: "Artist".into(),
            webpage_url: url.into(),
            duration_ms: None,
            thumbnail: Some(url.into()),
        };
        let collection = YtmItem::Collection {
            title: "Collection".into(),
            subtitle: "Artist".into(),
            thumbnail: Some(url.into()),
            target: BrowseTarget::Browse {
                id: "fixture".into(),
                params: Some("fixture-private".into()),
            },
            editable: false,
        };
        let continuation = Continuation("fixture-private".into());
        let dump = format!("{source:?}, {track:?}, {collection:?}, {continuation:?}");
        assert!(dump.contains("m4a") && dump.contains("Collection"));
        assert!(!dump.contains("fixture-private"));
    }
}
