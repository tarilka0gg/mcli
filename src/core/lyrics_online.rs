//! Extra online lyrics lookups: title clean-up for SoundCloud-style names
//! ("Artist - Song (sped up) [prod. X]") and Kugou as a second source.
//!
//! Every result from a fuzzy search is checked against the wanted artist and
//! title, so a search that falls back to some popular song never shows the
//! wrong lyrics.

use regex::Regex;
use serde::Deserialize;
use std::sync::OnceLock;

/// One artist/title pair worth searching for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub artist: String,
    pub title: String,
}

/// Words that mark a bracket group or a suffix as an edit tag, not part of the name.
const EDIT_WORDS: &str = r"sped|speed|slowed|reverb|remix|prod|phonk|official|audio|video|lyric|edit|version|bass|boost|nightcore|tiktok|hardtekk|hardstyle|funk|remaster|mix|loop|bootleg|pitched|explicit|extended|out on|free download|visuali[sz]er|instrumental|ver\.";

fn edit_groups() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(&format!(r"(?i)\s*[\(\[\{{][^\)\]\}}]*(?:{EDIT_WORDS})[^\)\]\}}]*[\)\]\}}]")).unwrap()
    })
}

fn trailing_tags() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\s+(?:ft\.?|feat\.?|prod\.?|prod by)\s.*$|\s+[-–—]\s*(?:sped up|slowed|speed up|nightcore)\b.*$")
            .unwrap()
    })
}

/// Strips edit tags, featured artists and decoration from a title.
pub fn clean_title(raw: &str) -> String {
    let mut text = raw.replace(['_', '|'], " ");
    // Bracket groups can nest one level ("(Remix (Extended))"); run twice.
    for _ in 0..2 {
        text = edit_groups().replace_all(&text, "").into_owned();
    }
    text = trailing_tags().replace(&text, "").into_owned();
    collapse(&text)
}

fn clean_artist(raw: &str) -> String {
    let text = trailing_tags().replace(raw, "").into_owned();
    collapse(&text)
}

fn collapse(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| c == '-' || c == '–' || c == '—' || c.is_whitespace())
        .to_string()
}

/// The searches to try for a track, best first. SoundCloud uploads often
/// carry the real artist inside the title ("Artist - Song") while the tag
/// artist is the uploader.
pub fn queries(artist: &str, title: &str) -> Vec<Query> {
    let mut out: Vec<Query> = Vec::new();
    let mut push = |artist: String, title: String| {
        if !title.is_empty() && !out.iter().any(|q| q.artist == artist && q.title == title) {
            out.push(Query { artist, title });
        }
    };
    let title_clean = clean_title(title);
    for sep in [" - ", " – ", " — "] {
        if let Some((left, right)) = title_clean.split_once(sep) {
            push(clean_artist(left), collapse(right));
            push(clean_artist(artist), title_clean.clone());
            // Funk/phonk uploads are often named "SONG - DJ NAME".
            push(clean_artist(right), collapse(left));
            return out;
        }
    }
    push(clean_artist(artist), title_clean);
    out
}

fn words(text: &str) -> Vec<String> {
    static BRACKETS: OnceLock<Regex> = OnceLock::new();
    let brackets = BRACKETS.get_or_init(|| Regex::new(r"[\(\[\{][^\)\]\}]*[\)\]\}]").unwrap());
    let text = brackets.replace_all(text, " ").to_lowercase();
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !matches!(*w, "ft" | "feat" | "the" | "x" | "explicit"))
        .map(str::to_string)
        .collect()
}

/// True when a search result is the song we asked for: its title words are
/// (nearly) all in the wanted title and the artists share a word.
pub fn matches(want: &Query, artist: &str, title: &str) -> bool {
    let want_title = words(&want.title);
    let got_title = words(title);
    if want_title.is_empty() || got_title.is_empty() {
        return false;
    }
    let shared = got_title.iter().filter(|w| want_title.contains(w)).count();
    let title_ok = shared == got_title.len()
        || shared as f32 / want_title.len() as f32 >= 0.7;
    let want_artist = words(&want.artist);
    let got_artist = words(artist);
    let artist_ok = want_artist.is_empty()
        || got_artist.is_empty()
        || got_artist.iter().any(|w| want_artist.contains(w));
    title_ok && artist_ok
}

/// Same title, word for word (edit tags and brackets aside).
pub fn same_title(want: &str, got: &str) -> bool {
    let want = words(want);
    !want.is_empty() && want == words(got)
}

/// What an online source found: raw LRC text and the length of the
/// recording it belongs to.
pub struct Found {
    pub lrc: String,
    pub duration_s: Option<f64>,
}

#[derive(Deserialize)]
struct KugouSearch {
    data: Option<KugouData>,
}
#[derive(Deserialize)]
struct KugouData {
    #[serde(default)]
    info: Vec<KugouSong>,
}
#[derive(Deserialize)]
struct KugouSong {
    hash: String,
    #[serde(default)]
    singername: String,
    #[serde(default)]
    songname: String,
    duration: Option<f64>,
}
#[derive(Deserialize)]
struct KugouCandidates {
    #[serde(default)]
    candidates: Vec<KugouCandidate>,
}
#[derive(Deserialize)]
struct KugouCandidate {
    id: serde_json::Value,
    accesskey: String,
}
#[derive(Deserialize)]
struct KugouDownload {
    #[serde(default)]
    content: String,
}

/// Kugou: big catalogue with synced lyrics, no account needed.
/// `Err` means the service could not be reached; `Ok(None)` means no match.
pub fn kugou(agent: &ureq::Agent, query: &Query) -> Result<Option<Found>, ()> {
    use base64::Engine;
    let keyword = format!("{} {}", query.artist, query.title);
    let mut url = url::Url::parse("https://mobileservice.kugou.com/api/v3/search/song").map_err(drop)?;
    url.query_pairs_mut()
        .append_pair("keyword", keyword.trim())
        .append_pair("page", "1")
        .append_pair("pagesize", "8")
        .append_pair("format", "json");
    let search: KugouSearch = agent
        .get(url.as_str())
        .call()
        .map_err(drop)?
        .body_mut()
        .read_json()
        .map_err(drop)?;
    let songs = search.data.map(|d| d.info).unwrap_or_default();
    for song in songs
        .iter()
        .filter(|s| matches(query, &s.singername, &s.songname))
        .take(2)
    {
        let mut url = url::Url::parse("https://krcs.kugou.com/search").map_err(drop)?;
        url.query_pairs_mut()
            .append_pair("ver", "1")
            .append_pair("man", "yes")
            .append_pair("client", "mobi")
            .append_pair("keyword", "")
            .append_pair("duration", "")
            .append_pair("hash", &song.hash);
        let Ok(mut response) = agent.get(url.as_str()).call() else {
            continue;
        };
        let Ok(found) = response.body_mut().read_json::<KugouCandidates>() else {
            continue;
        };
        let Some(candidate) = found.candidates.first() else {
            continue;
        };
        let id = match &candidate.id {
            serde_json::Value::String(id) => id.clone(),
            other => other.to_string(),
        };
        let mut url = url::Url::parse("https://krcs.kugou.com/download").map_err(drop)?;
        url.query_pairs_mut()
            .append_pair("ver", "1")
            .append_pair("client", "pc")
            .append_pair("id", &id)
            .append_pair("accesskey", &candidate.accesskey)
            .append_pair("fmt", "lrc")
            .append_pair("charset", "utf8");
        let Ok(mut response) = agent.get(url.as_str()).call() else {
            continue;
        };
        let Ok(download) = response.body_mut().read_json::<KugouDownload>() else {
            continue;
        };
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(download.content.trim()) else {
            continue;
        };
        let lrc = strip_credits(&String::from_utf8_lossy(&bytes));
        if has_words(&lrc) {
            return Ok(Some(Found {
                lrc,
                duration_s: song.duration,
            }));
        }
    }
    Ok(None)
}

/// Kugou puts writer/producer credits and a "pure music" note in the lyrics.
fn strip_credits(lrc: &str) -> String {
    const CREDITS: [&str; 8] = ["作词", "作曲", "编曲", "制作", "词：", "曲：", "Written by", "Composed by"];
    lrc.lines()
        .filter(|line| !CREDITS.iter().any(|c| line.contains(c)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether lyrics hold real text: a few lines, not just tags or "instrumental".
pub fn has_words(lrc: &str) -> bool {
    if lrc.contains("纯音乐") {
        return false;
    }
    static TAGS: OnceLock<Regex> = OnceLock::new();
    let tags = TAGS.get_or_init(|| Regex::new(r"\[[^\]]*\]").unwrap());
    tags.replace_all(lrc, "")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
        > 3
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(artist: &str, title: &str) -> Query {
        Query {
            artist: artist.into(),
            title: title.into(),
        }
    }

    #[test]
    fn cleans_soundcloud_style_titles() {
        assert_eq!(
            clean_title("Он Не Знает Ничего (HARDSTYLE REMIX BY SLAUGHTSLIDE)"),
            "Он Не Знает Ничего"
        );
        assert_eq!(clean_title("FREETATO (Brazilian Phonk_Funk)"), "FREETATO");
        assert_eq!(clean_title("Иван Дорн(speed up)"), "Иван Дорн");
        assert_eq!(clean_title("Close Eyes - Sped Up"), "Close Eyes");
        assert_eq!(clean_title("Slind prod. flacko66"), "Slind");
        assert_eq!(clean_title("Party Rock Anthem ft. Lauren Bennett"), "Party Rock Anthem");
        assert_eq!(clean_title("Самая самая"), "Самая самая");
    }

    #[test]
    fn soundcloud_title_with_artist_inside_is_tried_first() {
        assert_eq!(
            queries("Krasky uploads", "Краски - Он Не Знает Ничего (hardstyle remix)"),
            vec![
                q("Краски", "Он Не Знает Ничего"),
                q("Krasky uploads", "Краски - Он Не Знает Ничего"),
                q("Он Не Знает Ничего", "Краски"),
            ]
        );
        assert_eq!(queries("Егор Крид", "Самая самая"), vec![q("Егор Крид", "Самая самая")]);
    }

    #[test]
    fn rejects_search_results_for_other_songs() {
        let want = q("Егор Крид", "Самая самая");
        assert!(matches(&want, "Егор Крид", "Самая Самая"));
        assert!(!matches(&want, "PARTYNEXTDOOR", "Make It To The Morning"));
        assert!(!matches(&q("Tonio Moriarty", "Slind"), "LAUV", "Paris In The Rain"));
        assert!(matches(
            &q("DVRST", "Close Eyes"),
            "DVRST、Valerii Zaitsev",
            "Close Eyes (Explicit)"
        ));
    }

    #[test]
    fn same_title_ignores_case_and_edit_tags_only() {
        assert!(same_title("MY JEALOUSY", "My Jealousy"));
        assert!(same_title("MY JEALOUSY", "MY JEALOUSY (Explicit)"));
        assert!(!same_title("MY JEALOUSY", "Jealousy"));
    }

    #[test]
    fn credits_and_instrumental_notes_are_not_lyrics() {
        assert!(!has_words("[00:00.00]纯音乐，请欣赏"));
        let lrc = "[00:00.10]作词 : someone\n[00:01.00]one\n[00:02.00]two\n[00:03.00]three\n[00:04.00]four";
        let cleaned = strip_credits(lrc);
        assert!(!cleaned.contains("作词"));
        assert!(has_words(&cleaned));
    }
}
