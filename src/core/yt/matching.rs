//! Is a song found on YouTube the one that was looked for? A remix, a cover or
//! a sped-up copy is not: rather nothing than the wrong song.

use super::model::YtTrack;
use std::collections::BTreeSet;

/// What is known of the song SoundCloud does not play.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wanted {
    pub title: String,
    /// Who made it, and who uploaded it: often a label.
    pub artists: Vec<String>,
    pub duration_ms: Option<u64>,
    pub explicit: Option<bool>,
    /// The recording's number, the same everywhere.
    pub isrc: Option<String>,
}

/// Two uploads of one recording differ by the silence at their ends.
const SAME_LENGTH_MS: u64 = 4_000;
/// A video of it may have an opening scene.
pub const VIDEO_LENGTH_MS: u64 = 20_000;

/// Words that say nothing about which recording it is.
const NOISE: [&str; 24] = [
    "official", "video", "audio", "music", "lyric", "lyrics", "visualizer", "visualiser", "hd",
    "hq", "4k", "explicit", "remaster", "remastered", "album", "version", "single", "bonus",
    "track", "ost", "prod", "mv", "clip", "with",
];
/// A bracket or line end that starts so names guests, not another version.
const GUESTS: [&str; 5] = ["feat", "ft", "featuring", "with", "prod"];

/// Lower case without the accents of Latin letters.
fn fold(letter: char) -> char {
    match letter {
        'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'č' => 'c',
        'è'..='ë' | 'ē' | 'ę' | 'ě' => 'e',
        'ì'..='ï' | 'ī' | 'ı' => 'i',
        'ñ' | 'ń' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ō' | 'ő' => 'o',
        'ù'..='ü' | 'ū' | 'ů' | 'ű' => 'u',
        'ý' | 'ÿ' => 'y',
        'š' | 'ś' | 'ş' => 's',
        'ž' | 'ź' | 'ż' => 'z',
        'ł' => 'l',
        'ğ' => 'g',
        '$' => 's',
        other => other,
    }
}

fn words(text: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    for letter in text.chars().flat_map(char::to_lowercase).map(fold) {
        // don’t, don't and dont are one word; so are A$AP and ASAP
        if matches!(letter, '\'' | '’' | '‘' | '`') {
            continue;
        }
        if letter.is_alphanumeric() {
            words.last_mut().expect("never empty").push(letter);
        } else {
            words.push(String::new());
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

/// The title's words, without what does not tell recordings apart. "(Remix)"
/// and "(Live)" stay, and so does anything unknown.
fn name(title: &str) -> Vec<String> {
    let mut name = Vec::new();
    // cut at brackets and at " - ": each part stands for itself
    let parts = title.replace(" - ", "\n").replace(" | ", "\n");
    for (index, part) in parts.split(['(', ')', '[', ']', '\n']).enumerate() {
        let mut part = words(part);
        if let Some(guests) = part
            .iter()
            .enumerate()
            .position(|(at, word)| {
                GUESTS.contains(&word.as_str()) && (at == 0 && index > 0 || at > 0 && word != "with")
            })
        {
            part.truncate(guests);
        }
        let year = |word: &str| word.len() == 4 && word.bytes().all(|byte| byte.is_ascii_digit());
        let noise = |word: &String| NOISE.contains(&word.as_str());
        if part.iter().any(noise) && part.iter().all(|word| noise(word) || year(word)) {
            // a song may be called "Video" or "With": then that is its name
            if !(index == 0 && title.trim().split(['(', '[']).count() == 1) {
                continue;
            }
        }
        name.extend(part);
    }
    name
}

fn without(words: &[String], artists: &BTreeSet<String>) -> Vec<String> {
    let rest = words.iter().filter(|word| !artists.contains(*word));
    rest.cloned().collect()
}

impl Wanted {
    /// The song as somebody would type it.
    pub fn query(&self) -> String {
        let artist = self.artists.first().map_or("", String::as_str);
        format!("{artist} {}", self.title).trim().to_owned()
    }

    fn same_song(&self, found: &YtTrack) -> bool {
        let (wanted, title) = (name(&self.title), name(&found.title));
        let theirs: BTreeSet<_> = words(&found.artist).into_iter().collect();
        let known: Vec<BTreeSet<_>> = self
            .artists
            .iter()
            .flat_map(|artist| {
                std::iter::once(artist.as_str()).chain(artist.split([',', '&', '/']))
            })
            .map(|artist| words(artist).into_iter().collect::<BTreeSet<_>>())
            .filter(|artist| !artist.is_empty())
            .collect();
        // Named the same, or named in a title: "Artist - Song" by whoever.
        let title_words: BTreeSet<_> = words(&found.title).into_iter().collect();
        let wanted_words: BTreeSet<_> = words(&self.title).into_iter().collect();
        let by_them = known.iter().any(|artist| {
            artist.is_subset(&theirs)
                || artist.is_subset(&title_words) && !artist.is_subset(&wanted_words)
        }) || !theirs.is_empty()
            && (known.iter().any(|artist| theirs.is_subset(artist))
                || theirs.is_subset(&wanted_words) && !theirs.is_subset(&title_words));
        if !by_them || wanted.is_empty() {
            return false;
        }
        // Either title may have the artist in front, or be the artist's name.
        let artists: BTreeSet<_> = known.into_iter().flatten().chain(theirs).collect();
        wanted == title || {
            let (wanted, title) = (without(&wanted, &artists), without(&title, &artists));
            !wanted.is_empty() && wanted == title
        }
    }

    /// The songs that fit, best first.
    pub fn pick(&self, found: Vec<YtTrack>, longest_difference_ms: Option<u64>) -> Vec<YtTrack> {
        let allowed = longest_difference_ms.unwrap_or(SAME_LENGTH_MS);
        let mut fits: Vec<_> = found
            .into_iter()
            .filter_map(|track| {
                let apart = match (self.duration_ms, track.duration_ms) {
                    (Some(wanted), Some(found)) => wanted.abs_diff(found),
                    _ => 0,
                };
                let other_words = self.explicit.is_some_and(|explicit| explicit != track.explicit);
                (apart <= allowed && self.same_song(&track))
                    .then_some(((!track.official, other_words, apart / 1000), track))
            })
            .collect();
        fits.sort_by_key(|(rank, _)| *rank);
        let mut seen = BTreeSet::new();
        fits.retain(|(_, track)| seen.insert(track.id.clone()));
        fits.into_iter().map(|(_, track)| track).collect()
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn track(id: &str, title: &str, artist: &str, seconds: u64) -> YtTrack {
        YtTrack {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: String::new(),
            duration_ms: Some(seconds * 1000),
            cover_url: None,
            explicit: false,
            official: true,
        }
    }

    fn wanted(title: &str, artist: &str, seconds: u64) -> Wanted {
        Wanted {
            title: title.into(),
            artists: vec![artist.into()],
            duration_ms: Some(seconds * 1000),
            ..Wanted::default()
        }
    }

    fn fits(wanted: &Wanted, title: &str, artist: &str) -> bool {
        let seconds = wanted.duration_ms.unwrap() / 1000;
        !wanted.pick(vec![track("x", title, artist, seconds)], None).is_empty()
    }

    #[test]
    fn the_same_song_is_known_by_other_spellings() {
        for (title, artist, other, by) in [
            ("Starboy (feat. Daft Punk)", "The Weeknd", "Starboy (feat. Daft Punk)", "The Weeknd"),
            ("Starboy ft. Daft Punk", "The Weeknd", "Starboy", "The Weeknd & Daft Punk"),
            ("Bitch, Don’t Kill My Vibe", "Kendrick Lamar", "Bitch, Don't Kill My Vibe", "Kendrick Lamar"),
            ("The Weeknd - Blinding Lights (Official Audio)", "The Weeknd", "Blinding Lights", "The Weeknd"),
            ("Quebec", "Drake", "Drake - Quebec (Official Audio)", "octobersveryown"),
            ("One More Time [2011 Remaster]", "Daft Punk", "One More Time", "Daft Punk"),
            ("Déjà Vu", "Beyoncé", "Deja Vu", "Beyonce"),
            ("Океан Ельзи - Обійми", "Океан Ельзи", "Обійми", "Океан Ельзи"),
            ("Metallica", "Metallica", "Metallica", "Metallica"),
            ("With You", "Chris Brown", "With You", "Chris Brown"),
            ("Drake - NOKIA", "Some Label", "NOKIA", "Drake"),
        ] {
            assert!(fits(&wanted(title, artist, 200), other, by), "{title} / {other}");
        }
    }

    #[test]
    fn other_versions_and_other_songs_are_left_out() {
        for (title, artist, other, by) in [
            ("CHIHIRO", "Billie Eilish", "CHIHIRO (Isolated Vocals)", "Billie Eilish"),
            ("Trance", "Metro Boomin", "Trance (Arena Effect)", "Metro Boomin"),
            ("FATHER", "Kanye West", "FATHER (V5)", "Kanye West"),
            ("Starboy", "The Weeknd", "Starboy (Sped Up)", "The Weeknd"),
            ("Starboy", "The Weeknd", "Starboy (Kygo Remix)", "The Weeknd"),
            ("Starboy - Kygo Remix", "The Weeknd", "Starboy", "The Weeknd"),
            ("Starboy", "The Weeknd", "Starboy", "Boyce Avenue"),
            ("HUMBLE.", "Kendrick Lamar", "HUMBLE. (Instrumental)", "Kendrick Lamar"),
            ("HUMBLE.", "Kendrick Lamar", "DNA.", "Kendrick Lamar"),
            ("Song", "Artist", "", "Artist"),
            ("", "Artist", "Song", "Artist"),
            ("Song", "Artist", "Song", ""),
        ] {
            assert!(!fits(&wanted(title, artist, 200), other, by), "{title} / {other}");
        }
    }

    #[test]
    fn length_tells_versions_apart_and_the_official_upload_is_first() {
        let mut song = wanted("Lose Yourself", "Eminem", 320);
        song.explicit = Some(true);
        let mut clean = track("clean", "Lose Yourself", "Eminem", 320);
        let mut right = track("right", "Lose Yourself", "Eminem", 321);
        right.explicit = true;
        let mut video = track("video", "Eminem - Lose Yourself [HD]", "Somebody", 320);
        video.official = false;
        let mut opening = video.clone();
        (opening.id, opening.duration_ms) = ("opening".into(), Some(334_000));
        let extended = track("long", "Lose Yourself", "Eminem", 380);
        clean.explicit = false;
        let found = vec![video, clean, extended, right.clone(), right, opening];
        let ids = |found: Vec<YtTrack>| found.into_iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(ids(song.pick(found.clone(), None)), ["right", "clean", "video"]);
        assert_eq!(
            ids(song.pick(found, Some(VIDEO_LENGTH_MS))),
            ["right", "clean", "video", "opening"]
        );
    }
}
