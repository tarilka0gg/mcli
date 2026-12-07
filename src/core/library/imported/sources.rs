use super::OriginalTrack;
use crate::core::diagnostics::redact;
use crate::core::library::playlists::{self, EntrySource};
use crate::core::library::sanitize_text;
use serde::Deserialize;
use serde_json::Value;
use std::io::Read;
use std::path::Path;
use std::time::Duration;
use url::Url;

const MAX_SOURCE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TRACKS: usize = 10_000;
const SPOTIFY_CSV: &str = "For the full list, export the playlist to CSV and import the file.";

pub(super) struct Source {
    pub name: String,
    pub tracks: Vec<(OriginalTrack, Option<String>)>,
    pub note: Option<String>,
}

impl Source {
    fn new(name: String, tracks: Vec<OriginalTrack>) -> Self {
        Self {
            name,
            tracks: tracks.into_iter().map(|track| (track, None)).collect(),
            note: None,
        }
    }

    fn validate(mut self) -> Result<Self, String> {
        self.name = sanitize_text(&self.name);
        if self.name.is_empty() {
            self.name = "Imported playlist".into();
        }
        if self.tracks.is_empty() {
            return Err("The source has no tracks".into());
        }
        if self.tracks.len() > MAX_TRACKS {
            return Err(format!(
                "An import supports up to {MAX_TRACKS} tracks"
            ));
        }
        self.tracks.iter_mut().for_each(|(track, _)| track.clean());
        Ok(self)
    }
}

pub(super) fn read(input: &str) -> Result<Source, String> {
    let source = if input.starts_with("spotify:")
        || input.contains("://")
        || input.starts_with("open.spotify.com/")
    {
        let link = SpotifyLink::parse(input)
            .ok_or("Enter a Spotify playlist, album or track link, or a file path")?;
        fetch_spotify(&link)?
    } else {
        read_file(&crate::config::expand_user_path(input))?
    };
    source.validate()
}

fn read_file(path: &Path) -> Result<Source, String> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    if !matches!(
        extension.to_ascii_lowercase().as_str(),
        "m3u" | "m3u8" | "txt" | "csv" | "json"
    ) {
        return Err("Supported files: M3U, M3U8, CSV, TXT and JSON".into());
    }
    let file = std::fs::File::open(path)
        .map_err(|error| format!("Could not open file · {}", redact(&error.to_string())))?;
    let text = read_text(file).map_err(|error| format!("Could not read file · {error}"))?;
    parse_file(path, &text)
}

fn read_text(source: impl Read) -> Result<String, String> {
    let mut bytes = Vec::new();
    source
        .take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read data")?;
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err("The source exceeds the 8 MB limit".into());
    }
    String::from_utf8(bytes).map_err(|_| "Expected UTF-8 text".into())
}

fn parse_file(path: &Path, text: &str) -> Result<Source, String> {
    let name = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let text = text.trim_start_matches('\u{feff}');
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "m3u" | "m3u8" => m3u(path, text, name),
        "csv" => Ok(Source::new(name, csv_tracks(text)?)),
        "txt" => Ok(Source::new(
            name,
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(split_label)
                .collect(),
        )),
        "json" => parse_json(text, name),
        _ => Err("Unknown playlist format".into()),
    }
}

fn split_label(label: &str) -> OriginalTrack {
    let (artist, title) = label.split_once(" - ").unwrap_or(("", label));
    OriginalTrack {
        title: title.trim().into(),
        artist: artist.trim().into(),
        ..OriginalTrack::default()
    }
}

fn m3u(path: &Path, text: &str, name: String) -> Result<Source, String> {
    let parsed = playlists::parse(path, text).map_err(|_| "Could not parse M3U paths")?;
    let tracks = parsed
        .into_iter()
        .map(|entry| {
            let label = entry.title.as_deref().or_else(|| {
                if let EntrySource::Local(path) = &entry.source {
                    return path.file_stem().and_then(|name| name.to_str());
                }
                None
            });
            let mut track = label.map(split_label).unwrap_or_default();
            track.duration_ms = entry.duration_ms;
            let skip = match entry.source {
                EntrySource::Local(path) => {
                    track.path = Some(path);
                    None
                }
                EntrySource::Unsupported(_) if label.is_none() => {
                    Some("Unsupported M3U entry without a title in EXTINF".into())
                }
                EntrySource::Unsupported(_) => None,
            };
            (track, skip)
        })
        .collect();
    Ok(Source {
        name,
        tracks,
        note: None,
    })
}

fn csv_tracks(text: &str) -> Result<Vec<OriginalTrack>, String> {
    let first = text.lines().next().unwrap_or_default();
    // Exportify uses commas. Spreadsheet exports also commonly use semicolons or tabs.
    let mut best = None::<(
        usize,
        u8,
        usize,
        Option<usize>,
        Option<usize>,
        Option<usize>,
    )>;
    for delimiter in [b',', b';', b'\t'] {
        let Ok(headers) = csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .from_reader(first.as_bytes())
            .headers()
            .cloned()
        else {
            continue;
        };
        let headers = headers
            .iter()
            .map(|header| {
                header
                    .chars()
                    .filter(|ch| ch.is_ascii_alphanumeric())
                    .map(|ch| ch.to_ascii_lowercase())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        let find = |names: &[&str]| {
            headers
                .iter()
                .position(|header| names.contains(&header.as_str()))
        };
        let Some(title) = find(&[
            "trackname",
            "tracktitle",
            "songname",
            "title",
            "track",
            "name",
        ]) else {
            continue;
        };
        let artist = find(&[
            "artistnames",
            "artistname",
            "trackartist",
            "trackartists",
            "artist",
            "artists",
        ]);
        let album = find(&["albumname", "album", "albumtitle"]);
        let duration = find(&[
            "durationms",
            "trackdurationms",
            "lengthms",
            "durationmilliseconds",
            "duration",
        ]);
        let count = headers.len();
        if best.as_ref().is_none_or(|(fields, ..)| count > *fields) {
            best = Some((count, delimiter, title, artist, album, duration));
        }
    }
    let Some((_, delimiter, title, artist, album, duration)) = best else {
        return Err("The CSV needs a Track Name or Title column".into());
    };
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .trim(csv::Trim::All)
        .from_reader(text.as_bytes());
    reader
        .records()
        .map(|record| {
            let record =
                record.map_err(|error| format!("CSV error · {}", redact(&error.to_string())))?;
            let get = |idx: Option<usize>| idx.and_then(|idx| record.get(idx)).unwrap_or_default();
            Ok(OriginalTrack {
                title: get(Some(title)).into(),
                artist: get(artist).into(),
                album: get(album).into(),
                duration_ms: get(duration).parse::<u64>().ok(),
                path: None,
            })
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(untagged)]
enum JsonList {
    Tracks(Vec<JsonTrack>),
    Named {
        name: Option<String>,
        tracks: Vec<JsonTrack>,
    },
}

#[derive(Deserialize)]
struct JsonTrack {
    title: String,
    #[serde(default)]
    artist: String,
    #[serde(default)]
    album: String,
    duration_ms: Option<u64>,
}

fn parse_json(text: &str, fallback: String) -> Result<Source, String> {
    let raw: JsonList = serde_json::from_str(text).map_err(
        |_| "Expected a JSON track array or an object with a tracks field. Each track needs a title",
    )?;
    let (name, tracks) = match raw {
        JsonList::Tracks(tracks) => (fallback, tracks),
        JsonList::Named { name, tracks } => (name.unwrap_or(fallback), tracks),
    };
    Ok(Source::new(
        name,
        tracks
            .into_iter()
            .map(|track| OriginalTrack {
                title: track.title,
                artist: track.artist,
                album: track.album,
                duration_ms: track.duration_ms,
                path: None,
            })
            .collect(),
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpotifyKind {
    Playlist,
    Album,
    Track,
}

struct SpotifyLink {
    kind: SpotifyKind,
    id: String,
}

impl SpotifyLink {
    fn parse(input: &str) -> Option<Self> {
        let (kind, id) = if let Some(uri) = input.strip_prefix("spotify:") {
            let (kind, id) = uri.split_once(':')?;
            (kind.to_owned(), id.to_owned())
        } else {
            let url = if input.starts_with("open.spotify.com/") {
                Url::parse(&format!("https://{input}"))
            } else {
                Url::parse(input)
            }
            .ok()?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host_str() != Some("open.spotify.com")
                || !url.username().is_empty()
                || url.password().is_some()
                || url.port().is_some()
            {
                return None;
            }
            let mut segments = url
                .path_segments()?
                .filter(|segment| !segment.is_empty())
                .peekable();
            if segments.peek().is_some_and(|s| s.starts_with("intl-")) {
                segments.next();
            }
            if segments.peek() == Some(&"embed") {
                segments.next();
            }
            let result = (segments.next()?.to_owned(), segments.next()?.to_owned());
            if segments.next().is_some() {
                return None;
            }
            result
        };
        let kind = match kind.as_str() {
            "playlist" => SpotifyKind::Playlist,
            "album" => SpotifyKind::Album,
            "track" => SpotifyKind::Track,
            _ => return None,
        };
        (id.len() == 22 && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
            .then_some(Self { kind, id })
    }

    fn kind_name(&self) -> &'static str {
        match self.kind {
            SpotifyKind::Playlist => "playlist",
            SpotifyKind::Album => "album",
            SpotifyKind::Track => "track",
        }
    }
}

fn fetch_spotify(link: &SpotifyLink) -> Result<Source, String> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .max_redirects(0)
        .user_agent("Mozilla/5.0")
        .build()
        .new_agent();
    let url = format!(
        "https://open.spotify.com/embed/{}/{}",
        link.kind_name(),
        link.id
    );
    let response = agent.get(&url).call().map_err(|error| match error {
        ureq::Error::StatusCode(code) => spotify_http_error(code),
        _ => format!("Could not reach Spotify. {SPOTIFY_CSV}"),
    })?;
    if !response.status().is_success() {
        return Err(spotify_http_error(response.status().as_u16()));
    }
    let html = read_text(response.into_body().into_reader())
        .map_err(|error| format!("Spotify read error · {error}. {SPOTIFY_CSV}"))?;
    parse_spotify(link, &html)
}

fn spotify_http_error(code: u16) -> String {
    match code {
        401 | 403 | 404 | 410 => format!(
            "Spotify did not open this list ({code}). Check the link and access. {SPOTIFY_CSV}"
        ),
        _ => format!("Spotify returned HTTP {code}. {SPOTIFY_CSV}"),
    }
}

fn parse_spotify(link: &SpotifyLink, html: &str) -> Result<Source, String> {
    let invalid = || {
        format!(
            "Spotify did not return a track list. It may be private or the page changed. {SPOTIFY_CSV}"
        )
    };
    let marker = html
        .find("id=\"__NEXT_DATA__\"")
        .or_else(|| html.find("id='__NEXT_DATA__'"))
        .ok_or_else(invalid)?;
    let (_, payload) = html[marker..].split_once('>').ok_or_else(invalid)?;
    let (payload, _) = payload.split_once("</script>").ok_or_else(invalid)?;
    let root: Value = serde_json::from_str(payload).map_err(|_| invalid())?;
    let entity = root
        .pointer("/props/pageProps/state/data/entity")
        .ok_or_else(invalid)?;
    if entity["type"]
        .as_str()
        .is_some_and(|kind| kind != link.kind_name())
        || entity["id"].as_str().is_some_and(|id| id != link.id)
    {
        return Err(invalid());
    }
    let name = field(entity, "title")
        .or_else(|| field(entity, "name"))
        .ok_or_else(invalid)?;
    let (tracks, note) = match link.kind {
        SpotifyKind::Track => (vec![spotify_track(entity, "")], None),
        SpotifyKind::Playlist | SpotifyKind::Album => {
            let list = entity["trackList"].as_array().ok_or_else(invalid)?;
            let album = if link.kind == SpotifyKind::Album {
                name
            } else {
                ""
            };
            let reported_total = entity["totalTracks"]
                .as_u64()
                .or_else(|| entity["trackListTotal"].as_u64());
            let note = if reported_total.is_some_and(|total| total > list.len() as u64)
                || list.len() >= 50 && reported_total.is_none()
            {
                Some(format!(
                    "Spotify reports {} entries. The list may be truncated. {SPOTIFY_CSV}",
                    list.len()
                ))
            } else {
                None
            };
            (
                list.iter()
                    .map(|value| spotify_track(value, album))
                    .collect(),
                note,
            )
        }
    };
    Ok(Source {
        name: name.into(),
        tracks,
        note,
    })
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key].as_str().filter(|text| !text.trim().is_empty())
}

fn spotify_track(value: &Value, album: &str) -> (OriginalTrack, Option<String>) {
    let title = field(value, "title").or_else(|| field(value, "name"));
    let artist = field(value, "subtitle")
        .map(str::to_owned)
        .or_else(|| {
            value["artists"].as_array().map(|artists| {
                artists
                    .iter()
                    .filter_map(|artist| field(artist, "name"))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
        })
        .unwrap_or_default();
    let skip = if value["entityType"]
        .as_str()
        .is_some_and(|kind| kind != "track")
    {
        Some("The Spotify entry is not a music track".into())
    } else if title.is_none() {
        Some("Spotify did not show the track title".into())
    } else {
        None
    };
    (
        OriginalTrack {
            title: title.unwrap_or_default().into(),
            artist,
            album: value
                .pointer("/album/name")
                .and_then(Value::as_str)
                .or_else(|| field(value, "album"))
                .unwrap_or(album)
                .into(),
            duration_ms: value["duration"].as_u64(),
            path: None,
        },
        skip,
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::library::tests::TestLibrary;

    #[test]
    fn both_m3u_formats_parse_bom_relative_and_absolute_paths_and_extinf() {
        let fixture = TestLibrary::new();
        let music = fixture.file("music/Artist - Existing.flac", b"");
        let text = format!(
            "\u{feff}#EXTM3U\r\n#EXTINF:42.5,Artist - Title\r\n../music/Artist - Existing.flac\r\n#EXTINF:-1,Other\r\n{}\r\n#EXTINF:7,Song - From URL\r\nhttps://example.test/a.mp3\r\nftp://example.test/no-label\r\n",
            music.display()
        );
        for extension in ["m3u", "m3u8"] {
            let path = fixture.0.join(format!("lists/My list.{extension}"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let source = parse_file(&path, &text).unwrap().validate().unwrap();
            assert_eq!(source.name, "My list");
            assert_eq!(source.tracks[0].0.title, "Title");
            assert_eq!(source.tracks[0].0.artist, "Artist");
            assert_eq!(source.tracks[0].0.duration_ms, Some(42_500));
            assert_eq!(source.tracks[0].0.path.as_deref(), Some(music.as_path()));
            assert_eq!(source.tracks[1].0.path.as_deref(), Some(music.as_path()));
            assert_eq!(source.tracks[1].0.duration_ms, None);
            assert_eq!(source.tracks[2].0.title, "From URL");
            assert!(source.tracks[2].0.path.is_none());
            assert!(source.tracks[3].1.is_some());
        }
    }

    #[test]
    fn exportify_quotes_bom_and_alternative_headers() {
        let input = "\u{feff}Track URI,Track Name,Artist Name(s),Album Name,Duration (ms)\r\nspotify:track:test,\"Title, with comma\",\"А;Б\",\"Album \"\"Deluxe\"\"\",177321\r\n";
        let csv = parse_file(Path::new("Exportify.csv"), input)
            .unwrap()
            .validate()
            .unwrap();
        let track = &csv.tracks[0].0;
        assert_eq!(track.title, "Title, with comma");
        assert_eq!(track.artist, "А;Б");
        assert_eq!(track.album, "Album \"Deluxe\"");
        assert_eq!(track.duration_ms, Some(177321));

        let input = "Title;Artist;Album;duration_ms\nSong;Band;Record;7000";
        let csv = parse_file(Path::new("variant.CSV"), input)
            .unwrap()
            .validate()
            .unwrap();
        assert_eq!(csv.tracks[0].0.artist, "Band");
        assert_eq!(csv.tracks[0].0.duration_ms, Some(7000));
        assert!(parse_file(Path::new("bad.csv"), "artist,album\nA,B").is_err());
    }

    #[test]
    fn text_and_json_handle_optional_fields_and_names() {
        let source = parse_file(
            Path::new("Songs.txt"),
            "\u{feff}  Артист - Трек - Remix \n\n Solo \n",
        )
        .unwrap()
        .validate()
        .unwrap();
        assert_eq!(source.tracks[0].0.artist, "Артист");
        assert_eq!(source.tracks[0].0.title, "Трек - Remix");
        assert_eq!(source.tracks[1].0.title, "Solo");
        assert_eq!(source.tracks[1].0.artist, "");

        let path = Path::new("list.json");
        let source = parse_file(path, r#"{"name":"Mix","tracks":[{"title":"Song","artist":"Band","album":"Record","duration_ms":1000},{"title":"Another"}]}"#)
            .unwrap().validate().unwrap();
        assert_eq!(source.name, "Mix");
        assert_eq!(source.tracks[0].0.album, "Record");
        assert_eq!(source.tracks[1].0.duration_ms, None);
        let source = parse_file(path, r#"[{"title":"Solo"}]"#)
            .unwrap()
            .validate()
            .unwrap();
        assert_eq!(source.name, "list");
        assert!(parse_file(path, r#"{"tracks":[{"artist":"Band"}]}"#).is_err());
    }

    const PLAYLIST: &str = "spotify:playlist:37i9dQZF1DXcBWIGoYBM5M";
    const ALBUM: &str = "https://open.spotify.com/intl-en/album/4aawyAB9vmqN3uQ7FjRGTy?si=test";
    const TRACK: &str = "https://open.spotify.com/track/11dFghVXANMlKmJXsNCbNl";

    #[test]
    fn spotify_embed_fixtures_cover_playlist_album_track_and_unavailable() {
        let playlist = SpotifyLink::parse(PLAYLIST).unwrap();
        let source = parse_spotify(
            &playlist,
            include_str!("../../../../tests/fixtures/spotify/playlist.html"),
        )
        .unwrap()
        .validate()
        .unwrap();
        assert_eq!(source.tracks[0].0.artist, "Bad Bunny");
        assert_eq!(source.tracks[0].0.duration_ms, Some(237_117));
        assert!(
            source.tracks[1]
                .1
                .as_ref()
                .unwrap()
                .contains("music track")
        );
        assert!(source.note.unwrap().contains("CSV"));

        let album = SpotifyLink::parse(ALBUM).unwrap();
        let html = include_str!("../../../../tests/fixtures/spotify/album.html");
        let source = parse_spotify(&album, html).unwrap().validate().unwrap();
        assert_eq!(source.tracks[0].0.album, "Global Warming");
        assert_eq!(source.tracks[0].0.duration_ms, Some(85_400));
        assert!(source.note.is_none());
        assert!(parse_spotify(&playlist, html).is_err());

        let track = SpotifyLink::parse(TRACK).unwrap();
        let source = parse_spotify(
            &track,
            include_str!("../../../../tests/fixtures/spotify/track.html"),
        )
        .unwrap()
        .validate()
        .unwrap();
        assert_eq!(source.tracks.len(), 1);
        assert_eq!(source.tracks[0].0.artist, "Carly Rae Jepsen");
        assert_eq!(source.tracks[0].0.title, "Cut To The Feeling");

        let error = parse_spotify(
            &playlist,
            include_str!("../../../../tests/fixtures/spotify/unavailable.html"),
        )
        .err()
        .unwrap();
        assert!(error.contains("CSV"));
        assert!(spotify_http_error(403).contains("403"));
        assert!(spotify_http_error(429).contains("CSV"));
        assert!(
            SpotifyLink::parse(
                "https://open.spotify.com.example.test/playlist/37i9dQZF1DXcBWIGoYBM5M"
            )
            .is_none()
        );
        assert!(
            SpotifyLink::parse("https://user@open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M")
                .is_none()
        );
        assert!(SpotifyLink::parse("spotify:playlist:../../secret").is_none());
    }

    #[test]
    #[ignore = "uses the live public Spotify endpoints"]
    fn spotify_public_endpoints() {
        for input in [PLAYLIST, ALBUM, TRACK] {
            let source = read(input).unwrap();
            assert!(!source.tracks[0].0.title.is_empty());
            println!("{}: {} entries", source.name, source.tracks.len());
        }
        let error = read("spotify:playlist:0000000000000000000000")
            .err()
            .unwrap();
        assert!(error.contains("CSV"));
    }
}
