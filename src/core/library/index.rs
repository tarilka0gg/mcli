use super::sanitize_text;
use crate::core::types::{TrackId, TrackMeta, TrackSource};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const NO_ALBUM: &str = "No album";
pub const UNKNOWN_ARTIST: &str = "Unknown artist";

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
pub struct AlbumKey {
    title: String,
    artist: String,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
pub struct ArtistKey(String);

#[derive(Default)]
pub struct FolderNode {
    pub children: BTreeSet<PathBuf>,
    pub playlists: BTreeSet<PathBuf>,
    pub tracks: Vec<TrackId>,
}

pub struct Album {
    pub title: String,
    pub artist: String,
    pub tracks: Vec<TrackId>,
}

#[derive(Default)]
pub struct Artist {
    pub name: String,
    pub albums: BTreeMap<AlbumKey, Vec<TrackId>>,
    pub loose: Vec<TrackId>,
}

#[derive(Default)]
pub struct LibraryIndex {
    pub roots: Vec<PathBuf>,
    pub folders: BTreeMap<PathBuf, FolderNode>,
    pub albums: BTreeMap<AlbumKey, Album>,
    pub artists: BTreeMap<ArtistKey, Artist>,
}

pub fn path_label(path: &Path) -> String {
    sanitize_text(
        &path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy(),
    )
}

pub fn deduplicate_roots(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    let usable: Vec<_> = roots
        .iter()
        .map(|root| super::real_directory(root) || super::regular_file(root))
        .collect();
    let identities: Vec<_> = roots
        .iter()
        .map(|root| {
            root.canonicalize()
                .or_else(|_| std::path::absolute(root))
                .unwrap_or_else(|_| root.clone())
        })
        .collect();
    roots
        .into_iter()
        .enumerate()
        .filter_map(|(i, root)| {
            let path = &identities[i];
            let covered = identities.iter().enumerate().any(|(j, other)| {
                usable[j]
                    && ((path == other && (j < i || !usable[i]))
                        || (path != other && path.starts_with(other)))
            });
            (!covered).then_some(root)
        })
        .collect()
}

fn normalized(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub fn deduplicated_track_ids<'a>(
    roots: &[PathBuf],
    tracks: impl IntoIterator<Item = &'a TrackMeta>,
) -> HashSet<TrackId> {
    let mut ranked: Vec<_> = tracks
        .into_iter()
        .filter_map(|track| match &track.source {
            TrackSource::Local(path) => Some((track, path)),
            _ => None,
        })
        .collect();
    ranked.sort_by_cached_key(|&(track, path)| {
        let depth = roots
            .iter()
            .filter_map(|root| path.strip_prefix(root).ok())
            .map(|relative| relative.components().count())
            .min()
            .unwrap_or(usize::MAX);
        (depth, Reverse(track.quality_score()), path, track.id)
    });

    fn representative(groups: &mut [usize], mut index: usize) -> usize {
        while groups[index] != index {
            groups[index] = groups[groups[index]];
            index = groups[index];
        }
        index
    }

    fn merge(groups: &mut [usize], a: usize, b: usize) {
        let a = representative(groups, a);
        let b = representative(groups, b);
        groups[a.max(b)] = a.min(b);
    }

    let mut groups: Vec<_> = (0..ranked.len()).collect();
    let mut filenames = HashMap::new();
    let mut tags = HashMap::<_, Vec<_>>::new();
    let unknown_artist = normalized(UNKNOWN_ARTIST);
    for (index, (track, _)) in ranked.iter().enumerate() {
        let filename = (track.file_name.to_lowercase(), track.file_size);
        if let Some(previous) = filenames.insert(filename, index) {
            merge(&mut groups, previous, index);
        }
        let artist = normalized(&track.artist);
        let title = normalized(&track.title);
        if !title.is_empty()
            && !artist.is_empty()
            && artist != unknown_artist
            && !matches!(artist.as_str(), "unknown" | "unknown artist")
        {
            tags.entry((artist, title))
                .or_default()
                .push((track.duration_ms, index));
        }
    }

    // Adjacent durations are enough to connect all pairs within the tolerance.
    for matches in tags.values_mut() {
        matches.sort_unstable();
        for pair in matches.windows(2) {
            let [(a_duration, a), (b_duration, b)] = [pair[0], pair[1]];
            let same_duration = match (a_duration, b_duration) {
                (Some(a), Some(b)) => b - a <= 2_000,
                (None, None) => true,
                _ => false,
            };
            if same_duration {
                merge(&mut groups, a, b);
            }
        }
    }
    ranked
        .into_iter()
        .zip(groups)
        .enumerate()
        .filter_map(|(index, ((track, _), group))| (index == group).then_some(track.id))
        .collect()
}

fn primary_artist(artist: &str) -> &str {
    let lowercase = artist.to_ascii_lowercase();
    let end = [" feat.", " ft.", " featuring ", ",", ";", " & ", " x "]
        .iter()
        .filter_map(|separator| lowercase.find(separator))
        .min()
        .unwrap_or(artist.len());
    artist[..end].trim()
}

fn tagged_album_artist(track: &TrackMeta) -> Option<&str> {
    track
        .album_artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

impl LibraryIndex {
    pub fn build(
        roots: &[PathBuf],
        directories: &BTreeSet<PathBuf>,
        playlists: &BTreeSet<PathBuf>,
        tracks: &[TrackMeta],
    ) -> Self {
        let mut index = Self {
            roots: roots
                .iter()
                .filter(|root| directories.contains(*root) || super::real_directory(root))
                .cloned()
                .collect(),
            ..Self::default()
        };
        for root in &index.roots {
            index.folders.entry(root.clone()).or_default();
        }
        for directory in directories {
            index.add_directory(directory);
        }
        for path in playlists {
            if let Some(parent) = path.parent() {
                index.add_directory(parent);
                if let Some(folder) = index.folders.get_mut(parent) {
                    folder.playlists.insert(path.clone());
                }
            }
        }

        // Only infer an album artist from an unambiguous credit on the same album.
        let mut credits = HashMap::<_, HashMap<_, BTreeMap<_, _>>>::new();
        for track in tracks {
            if !matches!(track.source, TrackSource::Local(_)) {
                continue;
            }
            if let Some(credit) =
                tagged_album_artist(track).filter(|_| !track.album.trim().is_empty())
            {
                let album = credits.entry(normalized(&track.album)).or_default();
                let credit_key = normalized(credit);
                for artist in [
                    normalized(&track.artist),
                    normalized(primary_artist(&track.artist)),
                    credit_key.clone(),
                ] {
                    album
                        .entry(artist)
                        .or_default()
                        .insert(credit_key.clone(), credit);
                }
            }
        }

        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for track in tracks {
            let TrackSource::Local(path) = &track.source else {
                continue;
            };
            let parent = path.parent().unwrap_or(Path::new(""));
            index.add_directory(parent);
            if let Some(folder) = index.folders.get_mut(parent) {
                folder.tracks.push(track.id);
            }
            let title = normalized(&track.album);
            let primary = primary_artist(&track.artist);
            let album_artist = if title.is_empty() {
                ""
            } else {
                tagged_album_artist(track).unwrap_or_else(|| {
                    credits
                        .get(&title)
                        .and_then(|album| {
                            [normalized(&track.artist), normalized(primary)]
                                .iter()
                                .find_map(|artist| {
                                    let names = album.get(artist)?;
                                    names.get(artist).or_else(|| {
                                        names.values().next().filter(|_| names.len() == 1)
                                    })
                                })
                        })
                        .copied()
                        .unwrap_or(primary)
                })
            };
            let key = AlbumKey {
                title,
                artist: normalized(album_artist),
            };
            groups
                .entry(key)
                .or_default()
                .push((track, path, album_artist));
        }

        for (key, mut tracks) in groups {
            // Copies collapse within a release. The same song can belong to distinct albums.
            let unique = deduplicated_track_ids(roots, tracks.iter().map(|(track, _, _)| *track));
            tracks.retain(|(track, _, _)| unique.contains(&track.id));
            tracks.sort_by_cached_key(|(track, path, _)| {
                (
                    track.disc_number.unwrap_or(1),
                    track.track_number.unwrap_or(u32::MAX),
                    normalized(&track.title),
                    *path,
                )
            });
            let Some(&(first, _, album_artist)) = tracks.first() else {
                continue;
            };
            let no_album = key.title.is_empty();
            index.albums.insert(
                key.clone(),
                Album {
                    title: if no_album {
                        NO_ALBUM
                    } else {
                        first.album.trim()
                    }
                    .to_owned(),
                    artist: album_artist.to_owned(),
                    tracks: tracks.iter().map(|(track, _, _)| track.id).collect(),
                },
            );

            for (track, _, album_artist) in tracks {
                let track_artist = track.artist.trim();
                let track_artist = if track_artist.is_empty() {
                    UNKNOWN_ARTIST
                } else {
                    track_artist
                };
                let track_key = ArtistKey(normalized(track_artist));
                let credit = tagged_album_artist(track).unwrap_or(album_artist);
                let artists = std::iter::once((track_key.clone(), track_artist)).chain(
                    Some(credit)
                        .filter(|name| !name.is_empty())
                        .map(|name| (ArtistKey(normalized(name)), name))
                        .filter(|(key, _)| key != &track_key),
                );
                for (artist_key, name) in artists {
                    let artist = index.artists.entry(artist_key).or_insert_with(|| Artist {
                        name: name.to_owned(),
                        ..Artist::default()
                    });
                    if no_album {
                        artist.loose.push(track.id);
                    } else {
                        artist.albums.entry(key.clone()).or_default().push(track.id);
                    }
                }
            }
        }
        index
    }

    fn add_directory(&mut self, path: &Path) {
        let Some(root) = self.roots.iter().find(|root| path.starts_with(root)) else {
            return;
        };
        let mut child = path;
        while child != root {
            let parent = child.parent().expect("folder is under a configured root");
            self.folders.entry(child.to_path_buf()).or_default();
            if !self
                .folders
                .entry(parent.to_path_buf())
                .or_default()
                .children
                .insert(child.to_path_buf())
            {
                break;
            }
            child = parent;
        }
    }

    pub fn recursive_queue(
        &self,
        path: &Path,
        tracks: &HashMap<TrackId, TrackMeta>,
    ) -> Vec<TrackId> {
        let mut queue = Vec::new();
        let mut pending = vec![path];
        while let Some(path) = pending.pop() {
            if let Some(folder) = self.folders.get(path) {
                queue.extend(&folder.tracks);
                pending.extend(folder.children.iter().map(PathBuf::as_path));
            }
        }
        queue.sort_by(|a, b| {
            let source = |id| match &tracks[id].source {
                TrackSource::Local(path) => path.as_path(),
                _ => Path::new(""),
            };
            source(a).cmp(source(b)).then_with(|| a.cmp(b))
        });
        queue
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::library::tests::TestLibrary;

    #[test]
    fn duplicates_by_filename_and_size_prefer_the_root_copy() {
        let fixture = TestLibrary::new();
        let root = fixture.track("Song.mp3");
        let mut copy = fixture.track("playlist/song.MP3");
        copy.bitrate_kbps = Some(320);
        let mut different_size = fixture.track("other/song.mp3");
        different_size.file_size = 100;
        let unique = deduplicated_track_ids(
            std::slice::from_ref(&fixture.0),
            &[copy, different_size.clone(), root.clone()],
        );
        assert_eq!(unique, HashSet::from([root.id, different_size.id]));
    }

    #[test]
    fn tags_respect_duration_and_break_depth_ties_by_quality_then_path() {
        let fixture = TestLibrary::new();
        let make = |name, artist: &str, duration_ms| {
            let mut track = fixture.track(name);
            track.artist = artist.into();
            track.title = " Same   Song ".into();
            track.duration_ms = duration_ms;
            track
        };
        let early_path = make("a/early.mp3", "The Artist", Some(100_000));
        let high_quality = make("b/best.flac", " the   ARTIST ", Some(102_000));
        let tie = make("c/tie.flac", "The Artist", Some(101_000));
        let longer = make("d/long.mp3", "The Artist", Some(104_001));
        let unknown_length = make("a/no-length.mp3", "The Artist", None);
        let other_unknown_length = make("b/no-duration.mp3", "The Artist", None);
        let missing_tags = make("a/unknown.mp3", UNKNOWN_ARTIST, None);
        let missing_other_tags = make("b/unknown-artist.mp3", "Unknown Artist", None);
        let missing_same_artist = make("c/no-artist.mp3", UNKNOWN_ARTIST, None);
        let tracks = [
            longer.clone(),
            tie,
            missing_other_tags.clone(),
            other_unknown_length,
            early_path,
            unknown_length.clone(),
            high_quality.clone(),
            missing_tags.clone(),
            missing_same_artist.clone(),
        ];
        let expected = HashSet::from([
            high_quality.id,
            longer.id,
            unknown_length.id,
            missing_tags.id,
            missing_other_tags.id,
            missing_same_artist.id,
        ]);
        let roots = std::slice::from_ref(&fixture.0);
        assert_eq!(deduplicated_track_ids(roots, &tracks), expected);
        let mut reversed = tracks;
        reversed.reverse();
        assert_eq!(deduplicated_track_ids(roots, &reversed), expected);
    }

    #[test]
    fn albums_use_track_tags_across_folders_and_preserve_distinct_artists() {
        let fixture = TestLibrary::new();
        let make = |file, artist: &str, album_artist: &str, number, disc| {
            let mut track = fixture.track(file);
            track.album = "The Compilation".into();
            track.artist = artist.into();
            track.album_artist = Some(album_artist.into());
            track.track_number = number;
            track.disc_number = disc;
            track
        };
        let first = make("b.mp3", "Singer 1", "Various Artists", Some(2), Some(1));
        let mut second = make(
            "Playlist/CD9/a.mp3",
            "Singer 2",
            " various   ARTISTS ",
            Some(1),
            Some(2),
        );
        second.album = " the compilation ".into();
        let zero = make(
            "Original/CD 1/z.mp3",
            "Various ARTISTS",
            "Various Artists",
            Some(1),
            Some(1),
        );
        let third = make(
            "Original/Disk 03/c.mp3",
            "Singer 1 Feat. Guest",
            " ",
            Some(1),
            Some(3),
        );
        let explicit = make(
            "Original/Disk 01/d.mp3",
            "Singer 4",
            "Various Artists",
            Some(1),
            Some(4),
        );
        let other_artist = make("Other/b.mp3", "Different Artist", "", Some(1), None);
        let copied_file = fixture.track("Playlist/b.mp3");
        let copy = TrackMeta {
            id: copied_file.id,
            source: copied_file.source,
            ..first.clone()
        };
        let mut loose = fixture.track("loose.mp3");
        loose.artist.clear();
        let mut fallback = make("Different/b.mp3", "Solo Artist", " ", Some(1), None);
        fallback.album = "Independent".into();
        let tracks = [
            second.clone(),
            first.clone(),
            loose.clone(),
            other_artist.clone(),
            copy.clone(),
            zero.clone(),
            third.clone(),
            explicit.clone(),
            fallback.clone(),
        ];
        let index = LibraryIndex::build(
            std::slice::from_ref(&fixture.0),
            &BTreeSet::new(),
            &BTreeSet::new(),
            &tracks,
        );

        assert_eq!(index.albums.len(), 4);
        let groups: BTreeMap<_, _> = index
            .albums
            .values()
            .map(|group| (normalized(&group.artist), group))
            .collect();
        assert_eq!(
            groups["various artists"].tracks,
            [zero.id, first.id, second.id, third.id, explicit.id]
        );
        assert_eq!(groups["different artist"].tracks, [other_artist.id]);
        assert_eq!(groups["solo artist"].tracks, [fallback.id]);
        assert!(
            index.folders[&fixture.0.join("Playlist")]
                .tracks
                .contains(&copy.id)
        );
        let no_album = index
            .albums
            .values()
            .find(|album| album.title == NO_ALBUM)
            .unwrap();
        assert_eq!(no_album.tracks, [loose.id]);
        assert_eq!(
            index.artists[&ArtistKey(normalized(UNKNOWN_ARTIST))].loose,
            [loose.id]
        );
        let various = &index.artists[&ArtistKey("various artists".into())];
        assert_eq!(various.albums.len(), 1);
        assert_eq!(
            various
                .albums
                .values()
                .flatten()
                .filter(|&&id| id == zero.id)
                .count(),
            1
        );
        let singer = &index.artists[&ArtistKey("singer 1".into())];
        assert_eq!(
            singer
                .albums
                .values()
                .flatten()
                .copied()
                .collect::<Vec<_>>(),
            [first.id]
        );
        assert_eq!(
            index.artists[&ArtistKey("singer 1 feat. guest".into())]
                .albums
                .values()
                .next()
                .unwrap(),
            &[third.id]
        );
    }

    #[test]
    fn untagged_album_artists_group_by_primary_credit_and_then_title() {
        let fixture = TestLibrary::new();
        let mut collaboration = fixture.track("Collection/1.mp3");
        collaboration.album = " The   Album ".into();
        collaboration.artist = "Artist, Guest".into();
        collaboration.title = "Zebra".into();
        collaboration.track_number = Some(2);
        let mut solo = fixture.track("2.mp3");
        solo.album = "the album".into();
        solo.artist = "Artist".into();
        solo.title = "Aardvark".into();
        solo.track_number = Some(2);
        let index = LibraryIndex::build(
            std::slice::from_ref(&fixture.0),
            &BTreeSet::new(),
            &BTreeSet::new(),
            &[collaboration.clone(), solo.clone()],
        );
        assert_eq!(index.albums.len(), 1);
        let album = index.albums.values().next().unwrap();
        assert_eq!(album.artist, "Artist");
        assert_eq!(album.tracks, [solo.id, collaboration.id]);
    }

    #[test]
    fn overlapping_roots_and_recursive_queue_are_deterministic() {
        let fixture = TestLibrary::new();
        let a = fixture.track("a/first.mp3");
        let b = fixture.track("folder/b.mp3");
        let z = fixture.track("z.mp3");
        let roots = deduplicate_roots(vec![
            fixture.0.join("folder"),
            fixture.0.clone(),
            fixture.0.join("folder/.."),
        ]);
        assert_eq!(roots, [fixture.0.clone()]);
        for listed in [
            [z.clone(), b.clone(), a.clone()],
            [a.clone(), b.clone(), z.clone()],
        ] {
            let index = LibraryIndex::build(&roots, &BTreeSet::new(), &BTreeSet::new(), &listed);
            let lookup = listed.into_iter().map(|track| (track.id, track)).collect();
            assert_eq!(
                index.recursive_queue(&fixture.0, &lookup),
                [a.id, b.id, z.id]
            );
            assert_eq!(
                index.recursive_queue(&fixture.0.join("folder"), &lookup),
                [b.id]
            );
        }
    }
}
