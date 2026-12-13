//! Tags and front covers for saved tracks.

use image::{DynamicImage, ImageFormat};
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::TaggedFileExt;
use lofty::picture::{Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag, TagExt};
use std::io::Cursor;
use std::path::Path;

#[derive(Default)]
pub(crate) struct Tags {
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) year: Option<u32>,
    pub(crate) track: Option<u32>,
    pub(crate) album_artist: Option<String>,
}

pub(crate) fn front_cover(bytes: Vec<u8>) -> Option<Picture> {
    let image = image::load_from_memory(&bytes).ok()?;
    let bytes = match image::guess_format(&bytes).ok()? {
        ImageFormat::Jpeg | ImageFormat::Png => bytes,
        // MP4 cover atoms support JPEG/PNG. Convert WebP for all containers.
        _ => {
            let mut out = Cursor::new(Vec::new());
            DynamicImage::ImageRgb8(image.into_rgb8())
                .write_to(&mut out, ImageFormat::Jpeg)
                .ok()?;
            out.into_inner()
        }
    };
    let mut picture = Picture::from_reader(&mut bytes.as_slice()).ok()?;
    picture.set_pic_type(PictureType::CoverFront);
    Some(picture)
}

pub(crate) fn write_tags(
    path: &Path,
    tags: &Tags,
    cover: Option<Picture>,
) -> Result<(), Box<dyn std::error::Error>> {
    let tagged = Probe::open(path)?
        .options(ParseOptions::new().read_properties(false))
        .read()?;
    let mut tag = tagged
        .primary_tag()
        .cloned()
        .unwrap_or_else(|| Tag::new(tagged.primary_tag_type()));
    if cover.is_none() && already_tagged(&tag, tags) {
        // Re-syncs touch every saved file; leave the ones that are right alone.
        return Ok(());
    }
    if !tags.title.is_empty() {
        tag.set_title(tags.title.clone());
    }
    if !tags.artist.is_empty() {
        tag.set_artist(tags.artist.clone());
    }
    if !tags.album.is_empty() {
        tag.set_album(tags.album.clone());
    }
    if let Some(album_artist) = &tags.album_artist {
        tag.insert_text(ItemKey::AlbumArtist, album_artist.clone());
    }
    if let Some(track) = tags.track {
        tag.set_track(track);
    }
    if let Some(year) = tags.year {
        tag.insert_text(ItemKey::RecordingDate, year.to_string());
    }
    if let Some(cover) = cover {
        tag.remove_picture_type(PictureType::CoverFront);
        tag.push_picture(cover);
    }
    // lofty 0.25.5 can panic in its MP4 writer (assert in write_free_atom when
    // the size change is exactly 8 bytes). A failed tag write must not take
    // down a sync or print over the UI.
    match crate::core::diagnostics::catch_quiet(|| tag.save_to_path(path, WriteOptions::default())) {
        Some(result) => result?,
        None => return Err("tag writer panicked".into()),
    }
    Ok(())
}

fn already_tagged(tag: &Tag, tags: &Tags) -> bool {
    let same = |have: Option<std::borrow::Cow<'_, str>>, want: &str| {
        want.is_empty() || have.as_deref() == Some(want)
    };
    same(tag.title(), &tags.title)
        && same(tag.artist(), &tags.artist)
        && same(tag.album(), &tags.album)
        && tags
            .album_artist
            .as_deref()
            .is_none_or(|want| tag.get_string(ItemKey::AlbumArtist) == Some(want))
        && tags.track.is_none_or(|want| tag.track() == Some(want))
        && tags
            .year
            .is_none_or(|want| tag.get_string(ItemKey::RecordingDate) == Some(&*want.to_string()))
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::art::load_embedded_picture;
    use crate::core::library::{inspect_file, tests::TestLibrary};
    use image::{Rgb, RgbImage};
    use std::collections::HashMap;

    pub(crate) const MP3: &[u8] = include_bytes!("../../../tests/fixtures/download/tone.mp3");
    const M4A: &[u8] = include_bytes!("../../../tests/fixtures/download/tone.m4a");
    const OPUS: &[u8] = include_bytes!("../../../tests/fixtures/download/tone.opus");
    const OGG: &[u8] = include_bytes!("../../../tests/fixtures/download/tone.ogg");
    const FLAC: &[u8] = include_bytes!("../../../tests/fixtures/download/tone.flac");
    const COLOR: [u8; 3] = [230, 120, 40];

    fn cover_bytes(format: ImageFormat) -> Vec<u8> {
        let image = RgbImage::from_pixel(8, 8, Rgb(COLOR));
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(image)
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn embedded_tags_and_front_cover_round_trip_through_library_and_art() {
        let fixture = TestLibrary::new();
        let tags = Tags {
            title: "Трек".into(),
            artist: "Группа".into(),
            album: "Альбом".into(),
            year: Some(2024),
            track: None,
            album_artist: None,
        };
        let paths = [
            fixture.file("source.mp3", MP3),
            fixture.file("source.m4a", M4A),
            fixture.file("source.opus", OPUS),
            fixture.file("source.ogg", OGG),
            fixture.file("source.flac", FLAC),
        ];
        for path in paths {
            let cover = front_cover(cover_bytes(ImageFormat::Png)).unwrap();
            write_tags(&path, &tags, Some(cover))
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));

            let indexed = inspect_file(&path, &HashMap::new()).unwrap();
            assert_eq!(indexed.title, tags.title, "{}", path.display());
            assert_eq!(indexed.artist, tags.artist);
            assert_eq!(indexed.album, tags.album);
            assert_eq!(indexed.year, Some(2024));
            assert!(indexed.duration_ms.unwrap() >= 150);

            let image = load_embedded_picture(&path).unwrap().to_rgb8();
            assert_eq!(image.dimensions(), (8, 8));
            assert_eq!(image.get_pixel(4, 4), &Rgb(COLOR));
            let tagged = Probe::open(&path).unwrap().read().unwrap();
            let expected_type = if path.extension().and_then(|ext| ext.to_str()) == Some("m4a") {
                // MP4 covr atoms do not store a PictureType field.
                PictureType::Other
            } else {
                PictureType::CoverFront
            };
            assert_eq!(
                tagged.primary_tag().unwrap().pictures()[0].pic_type(),
                expected_type,
                "{}",
                path.display()
            );
        }
    }

    #[test]
    fn invalid_cover_bytes_are_rejected() {
        assert!(front_cover(b"invalid image".to_vec()).is_none());
    }

    #[test]
    fn webp_thumbnail_converts_to_a_picture_supported_by_mp4() {
        let image = front_cover(cover_bytes(ImageFormat::WebP)).unwrap();
        assert_eq!(image.mime_type(), Some(&lofty::picture::MimeType::Jpeg));
        assert_eq!(image.pic_type(), PictureType::CoverFront);
    }
}

#[cfg(test)]
mod real_files {
    use super::*;

    /// MCLI_TAGTEST_DIR=<dir of copies> cargo test --release real_files -- --ignored --nocapture
    #[test]
    #[ignore]
    fn rewriting_tags_never_panics() {
        let Ok(dir) = std::env::var("MCLI_TAGTEST_DIR") else { return };
        let (mut ok, mut failed, mut skipped) = (0, 0, 0);
        for (i, entry) in std::fs::read_dir(dir).unwrap().flatten().enumerate() {
            let path = entry.path();
            for (track, grow) in [(1u32, 0usize), (1, 8), (2, 8), (2, 16), (2, 0)] {
                let tags = Tags {
                    title: String::new(),
                    artist: String::new(),
                    album: format!("Likes{}", "x".repeat(grow)),
                    year: None,
                    track: Some(track),
                    album_artist: Some("SoundCloud".into()),
                };
                match write_tags(&path, &tags, None) {
                    Ok(()) => ok += 1,
                    Err(e) if e.to_string().contains("panicked") => {
                        failed += 1;
                        eprintln!("caught lofty panic: {}", path.display());
                    }
                    Err(_) => skipped += 1,
                }
            }
        }
        eprintln!("ok {ok}, caught panics {failed}, other errors {skipped}");
    }
}
