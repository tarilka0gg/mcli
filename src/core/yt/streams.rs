//! Sound addresses straight from YouTube's player API: one request, two for
//! the first song of a run. It asks as the visionOS client, whose addresses
//! need no JavaScript to work out. What that client is refused is left to
//! yt-dlp, if the user has it.

use super::model::valid_id;
use serde_json::{Value, json};
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const YOUTUBE: &str = "https://www.youtube.com";
const CLIENT: &str = "VISIONOS";
const CLIENT_ID: &str = "101";
const CLIENT_VERSION: &str = "1.02";
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
const MAX_BODY: u64 = 8 << 20;
/// How long one visitor id is used before asking for a new one.
const VISITOR_LIFE: Duration = Duration::from_secs(6 * 3600);
/// How the refusal of one song begins; the reason follows.
pub const NOT_PLAYED: &str = "YouTube does not play this song";
const UNREACHABLE: &str = "YouTube is unreachable. Check your internet";
/// It takes many requests from one address for a robot's.
pub const PAUSE: &str = "YouTube asks for a pause (too many requests), try later";
const HELPER_PATIENCE: Duration = Duration::from_secs(40);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stream {
    pub url: String,
    pub ext: String,
    pub codec: String,
    pub kbps: Option<u32>,
    pub headers: Vec<(String, String)>,
    pub duration_ms: Option<u64>,
    /// For a pasted link nothing else is known of.
    pub title: String,
    pub channel: String,
}

pub struct Streams {
    agent: ureq::Agent,
    base: String,
    /// YouTube answers only with one.
    visitor: Option<(String, Instant)>,
    /// Asked for again: the address it got may not have worked.
    last: String,
    helper: bool,
}

/// The body of an answer, unless it is an error.
pub(super) fn body(mut response: ureq::http::Response<ureq::Body>) -> Result<Vec<u8>, String> {
    match response.status().as_u16() {
        200..300 => {}
        403 | 429 => return Err(PAUSE.into()),
        status => return Err(format!("YouTube answered HTTP {status}")),
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_BODY)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read YouTube's answer")?;
    Ok(bytes)
}

pub(super) fn agent(user_agent: &str) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_global(Some(Duration::from_secs(20)))
        .user_agent(user_agent)
        .http_status_as_error(false)
        .build()
        .new_agent()
}

impl Default for Streams {
    fn default() -> Self {
        Self {
            helper: true,
            ..Self::at(YOUTUBE)
        }
    }
}

impl Streams {
    /// Without yt-dlp, from this address.
    pub fn at(base: &str) -> Self {
        Self {
            agent: agent(USER_AGENT),
            base: base.to_owned(),
            visitor: None,
            last: String::new(),
            helper: false,
        }
    }

    pub fn open(&mut self, id: &str) -> Result<Stream, String> {
        let id = valid_id(id).ok_or("This is no YouTube song")?;
        if std::mem::replace(&mut self.last, id.to_owned()) == id {
            self.visitor = None;
        }
        self.ask(id).or_else(|refusal| {
            // it would be refused too, and make the pause longer
            if self.helper && refusal != PAUSE && refusal != UNREACHABLE {
                yt_dlp(id).ok_or(refusal)
            } else {
                Err(refusal)
            }
        })
    }

    fn ask(&mut self, id: &str) -> Result<Stream, String> {
        for retry in [false, true] {
            if retry {
                self.visitor = None;
            }
            let answer = self.player(id)?;
            // an old or refused visitor id: once more with a new one
            if retry || answer["playabilityStatus"]["status"] != "LOGIN_REQUIRED" {
                return parse(&answer);
            }
        }
        unreachable!("the second answer is always used")
    }

    /// From a small file, much lighter than a page of the site.
    fn visitor(&mut self) -> Result<String, String> {
        if let Some((id, at)) = &self.visitor
            && at.elapsed() < VISITOR_LIFE
        {
            return Ok(id.clone());
        }
        let address = format!("{}/sw.js_data", self.base);
        let bytes = body(self.agent.get(&address).call().map_err(unreachable)?)?;
        // the JSON comes after a `)]}'` line
        let start = bytes.iter().position(|&byte| byte == b'\n').map_or(0, |at| at + 1);
        let data: Value = serde_json::from_slice(&bytes[start..]).unwrap_or_default();
        let id = data[0][2][0][0][13]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("YouTube has changed: mcli needs an update to play from it")?
            .to_owned();
        self.visitor = Some((id.clone(), Instant::now()));
        Ok(id)
    }

    fn player(&mut self, id: &str) -> Result<Value, String> {
        let visitor = self.visitor()?;
        let question = json!({
            "context": {"client": {
                "clientName": CLIENT, "clientVersion": CLIENT_VERSION,
                "deviceMake": "Apple", "deviceModel": "RealityDevice17,1",
                "userAgent": USER_AGENT, "osName": "visionOS", "osVersion": "26.5.23O471",
                "hl": "en", "visitorData": visitor,
            }},
            "videoId": id,
            "contentCheckOk": true,
            "racyCheckOk": true,
        });
        let response = self
            .agent
            .post(format!("{}/youtubei/v1/player?prettyPrint=false", self.base))
            .header("Content-Type", "application/json")
            .header("Origin", YOUTUBE)
            .header("X-YouTube-Client-Name", CLIENT_ID)
            .header("X-YouTube-Client-Version", CLIENT_VERSION)
            .header("X-Goog-Visitor-Id", &visitor)
            .send(question.to_string())
            .map_err(unreachable)?;
        serde_json::from_slice(&body(response)?)
            .map_err(|_| "YouTube sent something unreadable".into())
    }
}

pub(super) fn unreachable(_: ureq::Error) -> String {
    UNREACHABLE.into()
}

/// Opus sounds best for its size, then AAC.
fn parse(answer: &Value) -> Result<Stream, String> {
    let status = &answer["playabilityStatus"];
    if status["status"] != "OK" {
        let reason = status["reason"].as_str().unwrap_or("no reason given");
        return Err(format!("{NOT_PLAYED}: {reason}"));
    }
    let formats = answer["streamingData"]["adaptiveFormats"].as_array();
    let best = formats
        .into_iter()
        .flatten()
        .filter_map(|format| {
            // The loudness-levelled copies are refused, dubbed voices are not
            // the song, and an encrypted stream is of no use here.
            if format["isDrc"] == true
                || format["drmFamilies"].is_array()
                || format["audioTrack"]["audioIsDefault"] == false
            {
                return None;
            }
            let url = format["url"].as_str()?;
            let kind = format["mimeType"].as_str()?;
            let (ext, codec) = match kind.split_once(';')? {
                ("audio/webm", codecs) if codecs.contains("opus") => ("webm", "Opus"),
                ("audio/mp4", codecs) if codecs.contains("mp4a") => ("m4a", "AAC"),
                _ => return None,
            };
            let rate = format["bitrate"].as_u64().unwrap_or(0);
            Some(((codec == "Opus", rate), url, ext, codec))
        })
        .max_by_key(|(rank, ..)| *rank);
    let Some(((_, rate), url, ext, codec)) = best else {
        return Err(format!("{NOT_PLAYED}: it gave no sound"));
    };
    let about = &answer["videoDetails"];
    let seconds = about["lengthSeconds"].as_str().and_then(|text| text.parse::<u64>().ok());
    let text = |name: &str| about[name].as_str().unwrap_or_default().to_owned();
    Ok(Stream {
        url: url.to_owned(),
        ext: ext.into(),
        codec: codec.into(),
        kbps: u32::try_from(rate / 1000).ok().filter(|rate| *rate > 0),
        headers: Vec::new(),
        duration_ms: seconds.filter(|seconds| *seconds > 0).map(|seconds| seconds * 1000),
        title: text("title"),
        channel: text("author").trim_end_matches(" - Topic").to_owned(),
    })
}

/// The same from yt-dlp, which keeps up with YouTube's changes; `None` if it
/// is not installed or fails too.
fn yt_dlp(id: &str) -> Option<Stream> {
    let mut child = Command::new("yt-dlp")
        .args(["--ignore-config", "--no-playlist", "--no-warnings", "--quiet", "--dump-json"])
        .args(["--format", "bestaudio[ext=webm]/bestaudio[ext=m4a]", "--"])
        .arg(format!("{YOUTUBE}/watch?v={id}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?.take(MAX_BODY);
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        out.read_to_end(&mut bytes).map(|_| bytes)
    });
    let until = Instant::now() + HELPER_PATIENCE;
    while !reader.is_finished() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    let finished = reader.is_finished();
    if !finished {
        let _ = child.kill();
    }
    let _ = child.wait();
    let bytes = reader.join().ok()?.ok().filter(|_| finished)?;
    parse_yt_dlp(&serde_json::from_slice(&bytes).ok()?)
}

fn parse_yt_dlp(answer: &Value) -> Option<Stream> {
    let text = |name: &str| answer[name].as_str().map(str::to_owned);
    let headers = answer["http_headers"].as_object();
    let ext = text("ext").filter(|ext| matches!(ext.as_str(), "webm" | "m4a"))?;
    Some(Stream {
        url: text("url").filter(|url| url.starts_with("https://"))?,
        codec: if ext == "webm" { "Opus" } else { "AAC" }.into(),
        ext,
        kbps: answer["abr"].as_f64().map(|rate| rate as u32),
        headers: headers
            .into_iter()
            .flatten()
            .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
            .collect(),
        duration_ms: answer["duration"].as_f64().map(|seconds| (seconds * 1000.0) as u64),
        title: text("title").unwrap_or_default(),
        channel: text("uploader").unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer() -> Value {
        json!({
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {"title": "HUMBLE.", "author": "Kendrick Lamar - Topic", "lengthSeconds": "177"},
            "streamingData": {"adaptiveFormats": [
                {"mimeType": "video/mp4; codecs=\"avc1\"", "url": "v", "bitrate": 9_000_000},
                {"mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "url": "aac", "bitrate": 131_160},
                {"mimeType": "audio/webm; codecs=\"opus\"", "url": "low", "bitrate": 60_097},
                {"mimeType": "audio/webm; codecs=\"opus\"", "url": "best", "bitrate": 130_089},
                {"mimeType": "audio/webm; codecs=\"opus\"", "url": "level", "bitrate": 150_000, "isDrc": true},
                {"mimeType": "audio/webm; codecs=\"opus\"", "url": "dub", "bitrate": 151_000,
                 "audioTrack": {"audioIsDefault": false}},
                {"mimeType": "audio/webm; codecs=\"opus\"", "url": "locked", "bitrate": 152_000,
                 "drmFamilies": ["WIDEVINE"]}
            ]}
        })
    }

    #[test]
    fn the_best_plain_sound_is_taken() {
        let stream = parse(&answer()).unwrap();
        assert_eq!((stream.url.as_str(), stream.ext.as_str()), ("best", "webm"));
        assert_eq!((stream.kbps, stream.duration_ms), (Some(130), Some(177_000)));
        assert_eq!(stream.channel, "Kendrick Lamar");
        let mut only_aac = answer();
        only_aac["streamingData"]["adaptiveFormats"].as_array_mut().unwrap().truncate(2);
        assert_eq!(parse(&only_aac).unwrap().url, "aac");
        only_aac["streamingData"]["adaptiveFormats"].as_array_mut().unwrap().truncate(1);
        assert!(parse(&only_aac).is_err());
    }

    #[test]
    fn a_refusal_says_why() {
        let refused = json!({"playabilityStatus": {"status": "ERROR", "reason": "Video unavailable"}});
        assert_eq!(
            parse(&refused).unwrap_err(),
            "YouTube does not play this song: Video unavailable"
        );
    }

    #[test]
    fn yt_dlp_answers_are_read() {
        let stream = parse_yt_dlp(&json!({
            "url": "https://r1.example/a", "ext": "webm", "abr": 129.6, "duration": 177.0,
            "http_headers": {"User-Agent": "x"}, "title": "T", "uploader": "U"
        }))
        .unwrap();
        assert_eq!(stream.kbps, Some(129));
        assert_eq!(stream.headers, [("User-Agent".to_owned(), "x".to_owned())]);
        assert!(parse_yt_dlp(&json!({"url": "file:///etc/passwd", "ext": "webm"})).is_none());
    }
}
