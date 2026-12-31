use super::streams::Stream;
use crate::core::types::{TrackId, TrackMeta, TrackSource};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// The id and the names are enough to play it: files from before 1.8.0 have no more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YtTrack {
    pub id: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub explicit: bool,
    /// The label's own upload, not somebody's video.
    #[serde(default)]
    pub official: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YtPlaylist {
    /// As YouTube names lists: `VL` and the id in the address.
    pub id: String,
    pub title: String,
    /// Whose it is and how long, in YouTube's words.
    pub info: String,
}

/// A part of a list, and what to ask for to get the next one.
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

/// Between the artist, the album and the length.
const DOT: &str = " • ";

/// The text of a `{runs: [{text}]}`.
pub fn text(value: &Value) -> String {
    let runs = value["runs"].as_array().into_iter().flatten();
    runs.filter_map(|run| run["text"].as_str()).collect()
}

/// `3:07` or `1:02:03`.
fn length(text: &str) -> Option<u64> {
    if !text.contains(':') {
        return None;
    }
    let mut seconds = 0u64;
    for part in text.split(':') {
        let number: u64 = part.parse().ok().filter(|number| *number < 100)?;
        seconds = seconds * 60 + number;
    }
    Some(seconds * 1000)
}

/// Ids go into addresses.
pub fn valid_id(id: &str) -> Option<&str> {
    let safe = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
    ((1..=128).contains(&id.len()) && id.bytes().all(safe)).then_some(id)
}

/// The cover, in a size fit for HD: Google draws the size asked for.
fn cover(row: &Value) -> Option<String> {
    let sizes = &row["thumbnail"]["musicThumbnailRenderer"]["thumbnail"]["thumbnails"];
    let url = sizes.as_array()?.last()?["url"].as_str()?;
    Some(match url.rsplit_once("=w") {
        Some((picture, _)) => format!("{picture}=w544-h544-l90-rj"),
        None => url.to_owned(),
    })
}

fn column(row: &Value, index: usize) -> &Value {
    &row["flexColumns"][index]["musicResponsiveListItemFlexColumnRenderer"]["text"]
}

impl YtTrack {
    /// A row of a search or a playlist; `None` for what cannot be played.
    pub fn parse(row: &Value) -> Option<Self> {
        let row = &row["musicResponsiveListItemRenderer"];
        if row["musicItemRendererDisplayPolicy"] == "MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT" {
            return None;
        }
        let title = column(row, 0);
        let watch = &title["runs"][0]["navigationEndpoint"]["watchEndpoint"];
        let id = row["playlistItemData"]["videoId"]
            .as_str()
            .or_else(|| watch["videoId"].as_str())?;
        let kind = &watch["watchEndpointMusicSupportedConfigs"]["watchEndpointMusicConfig"]
            ["musicVideoType"];

        // A search has "artist • album • 3:07" in one column, a playlist the
        // artist, the album and the length in three.
        let about = text(column(row, 1));
        let mut parts: Vec<&str> = about.split(DOT).collect();
        let mut duration_ms = None;
        if parts.len() > 1 {
            duration_ms = parts.last().and_then(|last| length(last));
            if duration_ms.is_some() {
                parts.pop();
            }
        }
        let own_column = &row["fixedColumns"][0]["musicResponsiveListItemFixedColumnRenderer"];
        let duration_ms = duration_ms.or_else(|| length(&text(&own_column["text"])));
        let views = |part: &&str| part.ends_with(" views") || part.ends_with(" plays");
        let album = parts.get(1).filter(|part| !views(part));
        let album = album.map_or_else(
            || Some(text(column(row, 2))).filter(|album| !views(&album.as_str())),
            |album| Some((*album).to_owned()),
        );
        Some(Self {
            id: valid_id(id)?.to_owned(),
            title: text(title),
            artist: parts.first().copied().unwrap_or_default().to_owned(),
            album: album.unwrap_or_default(),
            duration_ms,
            cover_url: cover(row),
            explicit: row["badges"].as_array().into_iter().flatten().any(|badge| {
                badge["musicInlineBadgeRenderer"]["icon"]["iconType"] == "MUSIC_EXPLICIT_BADGE"
            }),
            official: kind == "MUSIC_VIDEO_TYPE_ATV",
        })
    }

    pub fn track_id(&self) -> TrackId {
        let mut hasher = DefaultHasher::new();
        "youtube:".hash(&mut hasher);
        self.id.hash(&mut hasher);
        hasher.finish()
    }

    pub fn to_meta(&self, stream: Stream) -> TrackMeta {
        let search_haystack = format!("{} {} youtube", self.title, self.artist).to_lowercase();
        TrackMeta {
            id: self.track_id(),
            file_name: format!("yt-{}.{}", self.id, stream.ext),
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            year: None,
            album_artist: None,
            track_number: None,
            disc_number: None,
            duration_ms: self.duration_ms.or(stream.duration_ms),
            container: stream.ext.clone(),
            codec: format!("YouTube {}", stream.codec),
            sample_rate: None,
            channels: None,
            bit_depth: None,
            bitrate_kbps: stream.kbps,
            file_size: 0,
            mtime_secs: 0,
            first_seen_secs: 0,
            search_haystack,
            source: TrackSource::HttpVod {
                url: stream.url,
                ext: stream.ext,
                headers: stream.headers,
                cover_url: self.cover_url.clone(),
            },
        }
    }
}

impl YtPlaylist {
    /// A row of a search, or a card of the library.
    pub fn parse(item: &Value) -> Option<Self> {
        let card = &item["musicTwoRowItemRenderer"];
        let row = &item["musicResponsiveListItemRenderer"];
        let (renderer, title, info) = if card.is_object() {
            (card, text(&card["title"]), text(&card["subtitle"]))
        } else {
            (row, text(column(row, 0)), text(column(row, 1)))
        };
        let id = renderer["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str()?;
        Some(Self {
            id: valid_id(id).filter(|id| id.starts_with("VL"))?.to_owned(),
            title,
            info,
        })
    }
}

/// What holds the songs or lists of an answer, first page or later.
const SHELVES: [&str; 8] = [
    "musicShelfRenderer",
    "musicPlaylistShelfRenderer",
    "musicShelfContinuation",
    "musicPlaylistShelfContinuation",
    "gridRenderer",
    "gridContinuation",
    "appendContinuationItemsAction",
    "reloadContinuationItemsCommand",
];

fn shelves<'a>(value: &'a Value, found: &mut Vec<&'a Value>) {
    match value {
        Value::Object(fields) => {
            for (name, field) in fields {
                if SHELVES.contains(&name.as_str()) {
                    found.push(field);
                } else {
                    shelves(field, found);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| shelves(item, found)),
        _ => {}
    }
}

/// The songs or lists of an answer. "More" is only taken from the shelf
/// itself: the one around a playlist leads to suggestions.
pub fn page<T>(answer: &Value, parse: impl Fn(&Value) -> Option<T>) -> Page<T> {
    let mut found = Vec::new();
    shelves(answer, &mut found);
    let mut page = Page {
        items: Vec::new(),
        next: None,
    };
    for shelf in found {
        let items = ["contents", "items", "continuationItems"]
            .iter()
            .find_map(|name| shelf[name].as_array());
        let Some(items) = items else { continue };
        page.items.extend(items.iter().filter_map(&parse));
        let button = items.last().map(|last| {
            &last["continuationItemRenderer"]["continuationEndpoint"]["continuationCommand"]
        });
        let next = button
            .and_then(|button| button["token"].as_str())
            .or_else(|| shelf["continuations"][0]["nextContinuationData"]["continuation"].as_str());
        page.next = page.next.or_else(|| next.map(str::to_owned));
    }
    page
}

#[derive(Debug, PartialEq, Eq)]
pub enum Link {
    Track(String),
    Playlist(String),
}

/// A pasted address of YouTube or YouTube Music. A song in a list is the song.
pub fn parse_link(pasted: &str) -> Option<Link> {
    let url = url::Url::parse(pasted.trim()).ok()?;
    let host = url.host_str()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    let asked = |name: &str| {
        let value = url.query_pairs().find(|(key, _)| key == name)?.1;
        valid_id(&value).map(str::to_owned)
    };
    match (host, url.path()) {
        ("youtu.be", path) => {
            valid_id(path.trim_start_matches('/')).map(|id| Link::Track(id.to_owned()))
        }
        ("youtube.com" | "m.youtube.com" | "music.youtube.com", "/watch") => {
            asked("v").map(Link::Track)
        }
        ("youtube.com" | "m.youtube.com" | "music.youtube.com", "/playlist") => {
            asked("list").map(|id| Link::Playlist(format!("VL{id}")))
        }
        _ => None,
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;

    pub fn row(id: &str, title: &str, about: &str, kind: &str) -> Value {
        json!({"musicResponsiveListItemRenderer": {
            "playlistItemData": {"videoId": id},
            "thumbnail": {"musicThumbnailRenderer": {"thumbnail": {"thumbnails": [
                {"url": "https://yt3.example/abc=w60-h60-l90-rj"},
                {"url": "https://yt3.example/abc=w120-h120-l90-rj"}
            ]}}},
            "flexColumns": [
                {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{
                    "text": title,
                    "navigationEndpoint": {"watchEndpoint": {
                        "videoId": id,
                        "watchEndpointMusicSupportedConfigs": {
                            "watchEndpointMusicConfig": {"musicVideoType": kind}
                        }
                    }}
                }]}}},
                {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": about}]}}}
            ]
        }})
    }

    pub fn found(rows: Vec<Value>) -> Value {
        json!({"contents": {"tabs": [{"musicShelfRenderer": {"contents": rows}}]}})
    }

    #[test]
    fn a_found_song_and_a_playlist_row_are_read() {
        let mut song = row(
            "H4RELGc9su8",
            "HUMBLE.",
            "Kendrick Lamar • DAMN. • 2:57",
            "MUSIC_VIDEO_TYPE_ATV",
        );
        song["musicResponsiveListItemRenderer"]["badges"] = json!([
            {"musicInlineBadgeRenderer": {"icon": {"iconType": "MUSIC_EXPLICIT_BADGE"}}}
        ]);
        let track = YtTrack::parse(&song).unwrap();
        assert_eq!(
            (track.title.as_str(), track.artist.as_str(), track.album.as_str()),
            ("HUMBLE.", "Kendrick Lamar", "DAMN.")
        );
        assert_eq!(track.duration_ms, Some(177_000));
        assert!(track.explicit && track.official);
        assert_eq!(
            track.cover_url.as_deref(),
            Some("https://yt3.example/abc=w544-h544-l90-rj")
        );

        let video = row("a-_b", "Song", "Somebody • 1.1B views • 1:03:04", "MUSIC_VIDEO_TYPE_UGC");
        let video = YtTrack::parse(&video).unwrap();
        assert_eq!((video.album.as_str(), video.official), ("", false));
        assert_eq!(video.duration_ms, Some(3_784_000));

        let mut listed = row("x", "Voyager", "Daft Punk", "MUSIC_VIDEO_TYPE_ATV");
        let fields = &mut listed["musicResponsiveListItemRenderer"];
        fields["flexColumns"].as_array_mut().unwrap().push(json!(
            {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Discovery"}]}}}
        ));
        fields["fixedColumns"] = json!([
            {"musicResponsiveListItemFixedColumnRenderer": {"text": {"runs": [{"text": "3:48"}]}}}
        ]);
        let track = YtTrack::parse(&listed).unwrap();
        assert_eq!((track.album.as_str(), track.duration_ms), ("Discovery", Some(228_000)));

        listed["musicResponsiveListItemRenderer"]["musicItemRendererDisplayPolicy"] =
            json!("MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT");
        assert_eq!(YtTrack::parse(&listed), None);
        assert_eq!(YtTrack::parse(&row("../x", "t", "a", "")), None);
    }

    #[test]
    fn the_rest_of_a_list_is_found_but_not_its_suggestions() {
        let song = row("a", "A", "B", "");
        let more = json!({"continuationItemRenderer": {"continuationEndpoint": {
            "continuationCommand": {"token": "more"}
        }}});
        let around = json!([{"nextContinuationData": {"continuation": "suggestions"}}]);
        let list = |rows: Value| {
            json!({"sectionListRenderer": {
                "contents": [{"musicPlaylistShelfRenderer": {"contents": rows}}],
                "continuations": around
            }})
        };
        let first = page(&list(json!([song, more])), YtTrack::parse);
        assert_eq!((first.items.len(), first.next.as_deref()), (1, Some("more")));
        let only = page(&list(json!([song])), YtTrack::parse);
        assert_eq!((only.items.len(), only.next), (1, None));

        let later = json!({"onResponseReceivedActions": [
            {"appendContinuationItemsAction": {"continuationItems": [song, song]}}
        ]});
        assert_eq!(page(&later, YtTrack::parse).items.len(), 2);
        let search = json!({"musicShelfRenderer": {
            "contents": [song], "continuations": [{"nextContinuationData": {"continuation": "s"}}]
        }});
        assert_eq!(page(&search, YtTrack::parse).next.as_deref(), Some("s"));
    }

    #[test]
    fn library_cards_are_playlists_and_the_new_playlist_button_is_not() {
        let card = |id: Value| {
            json!({"musicTwoRowItemRenderer": {
                "title": {"runs": [{"text": "Phonk"}]},
                "subtitle": {"runs": [{"text": "Me"}, {"text": " • "}, {"text": "12 songs"}]},
                "navigationEndpoint": id
            }})
        };
        let open = |id: &str| card(json!({"browseEndpoint": {"browseId": id}}));
        let grid = json!({"gridRenderer": {"items": [
            card(json!({"createPlaylistEndpoint": {}})), open("VLPL123"), open("MPREb_album")
        ]}});
        let lists = page(&grid, YtPlaylist::parse).items;
        assert_eq!(lists.len(), 1);
        assert_eq!((lists[0].id.as_str(), lists[0].info.as_str()), ("VLPL123", "Me • 12 songs"));
    }

    #[test]
    fn links_are_understood() {
        let track = Some(Link::Track("H4RELGc9su8".into()));
        for pasted in [
            "https://music.youtube.com/watch?v=H4RELGc9su8&list=RDAMVM",
            " https://www.youtube.com/watch?v=H4RELGc9su8 ",
            "https://youtu.be/H4RELGc9su8?si=abc",
        ] {
            assert_eq!(parse_link(pasted), track, "{pasted}");
        }
        assert_eq!(
            parse_link("https://music.youtube.com/playlist?list=PLabc"),
            Some(Link::Playlist("VLPLabc".into()))
        );
        for other in [
            "lofi",
            "https://example.com/watch?v=abc",
            "https://youtube.com/watch",
            "https://youtu.be/../x",
        ] {
            assert_ne!(parse_link(other), track, "{other}");
        }
        assert_eq!(parse_link("https://youtube.com/watch?v=a%2Fb"), None);
    }
}
