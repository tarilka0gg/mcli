use crate::core::library::sanitize_text;
use crate::core::types::YtTrackItem;
use crate::core::ytm::thumbnails;
use image::{DynamicImage, ImageFormat};
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::TaggedFileExt;
use lofty::picture::{Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag, TagExt};
use serde::Deserialize;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

// Keep the helper's stdout small and omit stream URLs, cookies and headers.
pub(super) const PRINT: &str = "after_move:%(.{filepath,title,track,artist,artists,creator,uploader,album,release_year,release_date,upload_date,thumbnail})j";

#[derive(Deserialize)]
pub(super) struct DownloadInfo {
    pub filepath: PathBuf,
    title: Option<String>,
    track: Option<String>,
    artist: Option<String>,
    artists: Option<Vec<String>>,
    creator: Option<String>,
    uploader: Option<String>,
    album: Option<String>,
    release_year: Option<u32>,
    release_date: Option<String>,
    upload_date: Option<String>,
    thumbnail: Option<String>,
}

#[derive(Default)]
pub(crate) struct Tags {
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) year: Option<u32>,
    pub(crate) track: Option<u32>,
    pub(crate) album_artist: Option<String>,
}

fn first_text(candidates: &[Option<&str>]) -> String {
    candidates
        .iter()
        .flatten()
        .map(|value| sanitize_text(value))
        .find(|value| !value.is_empty() && value != "NA")
        .unwrap_or_default()
}

impl DownloadInfo {
    fn tags(&self, item: &YtTrackItem) -> Tags {
        let catalog_title = (!item.title.starts_with("YouTube · ")).then_some(item.title.as_str());
        let catalog_artist = (item.artist != "YouTube Music").then_some(item.artist.as_str());
        let artists = self.artists.as_ref().map(|names| names.join(", "));
        let year = self
            .release_year
            .filter(|year| (1000..=9999).contains(year))
            .or_else(|| {
                [self.release_date.as_deref(), self.upload_date.as_deref()]
                    .into_iter()
                    .flatten()
                    .filter_map(|date| date.get(..4)?.parse::<u32>().ok())
                    .find(|year| (1000..=9999).contains(year))
            });
        Tags {
            title: first_text(&[self.track.as_deref(), catalog_title, self.title.as_deref()]),
            artist: first_text(&[
                self.artist.as_deref(),
                artists.as_deref(),
                catalog_artist,
                self.creator.as_deref(),
                self.uploader.as_deref(),
            ]),
            album: first_text(&[self.album.as_deref()]),
            year,
            track: None,
            album_artist: None,
        }
    }

    pub(super) fn write_to(
        &self,
        path: &Path,
        item: &YtTrackItem,
        cancelled: &impl Fn() -> bool,
    ) -> Result<bool, String> {
        static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
        let cover = [item.thumbnail.as_deref(), self.thumbnail.as_deref()]
            .into_iter()
            .enumerate()
            .find_map(|(index, url)| {
                let url = url?;
                if cancelled() || index == 1 && item.thumbnail.as_deref() == Some(url) {
                    return None;
                }
                let bytes = thumbnails::download(AGENT.get_or_init(thumbnails::agent), url)?;
                front_cover(bytes)
            });
        if cancelled() {
            return Err(super::youtube_helper::HelperError::Cancelled
                .message()
                .into());
        }
        let has_cover = cover.is_some();
        let tags = self.tags(item);
        write_tags(path, &tags, cover).map_err(|_| "Не удалось записать теги в скачанный файл")?;
        Ok(has_cover)
    }
}

pub(crate) fn front_cover(bytes: Vec<u8>) -> Option<Picture> {
    let image = thumbnails::decode_image(&bytes)?;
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
    tag.save_to_path(path, WriteOptions::default())?;
    Ok(())
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::art::load_embedded_picture;
    use crate::core::library::{inspect_file, tests::TestLibrary};
    use crate::core::ytm::model::{YtmItem, track};
    use image::{Rgb, RgbImage};
    use std::collections::HashMap;

    pub(crate) const MP3: &[u8] = include_bytes!("../../../tests/fixtures/download/tone.mp3");
    const M4A: &[u8] = include_bytes!("../../../tests/fixtures/download/tone.m4a");
    const OPUS: &[u8] = include_bytes!("../../../tests/fixtures/download/tone.opus");
    const OGG: &[u8] = include_bytes!("../../../tests/fixtures/download/tone.ogg");
    const FLAC: &[u8] = include_bytes!("../../../tests/fixtures/download/tone.flac");
    const WEBM: &[u8] = include_bytes!("../../../tests/fixtures/download/tone.webm");
    const COLOR: [u8; 3] = [230, 120, 40];

    fn cover_bytes(format: ImageFormat) -> Vec<u8> {
        let image = RgbImage::from_pixel(8, 8, Rgb(COLOR));
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(image)
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    fn item(artist: &str) -> YtTrackItem {
        let YtmItem::Track { item, .. } = track(
            "ExampleId01",
            "Из каталога".into(),
            artist.into(),
            None,
            None,
            None,
        ) else {
            unreachable!()
        };
        item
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
        let downloaded = fixture.file("source.webm", WEBM);
        let converted = fixture.0.join("from-webm.opus");
        super::super::opus_remux::webm_to_ogg(&downloaded, &converted, &|| false).unwrap();
        let paths = [
            fixture.file("source.mp3", MP3),
            fixture.file("source.m4a", M4A),
            fixture.file("source.opus", OPUS),
            fixture.file("source.ogg", OGG),
            fixture.file("source.flac", FLAC),
            converted,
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
    fn unavailable_cover_still_writes_text_from_helper_and_catalog() {
        let fixture = TestLibrary::new();
        let path = fixture.file("test.mp3", MP3);
        let info: DownloadInfo = serde_json::from_value(serde_json::json!({
            "filepath": path, "title": "Video title", "track": "Song title",
            "artists": ["Artist One", "Artist Two"], "album": "Record",
            "release_date": "20231005", "upload_date": "20240101",
            "thumbnail": "http://example.test/unavailable"
        }))
        .unwrap();
        assert!(
            !info
                .write_to(&path, &item("Artist fallback"), &|| false)
                .unwrap()
        );
        let meta = inspect_file(&path, &HashMap::new()).unwrap();
        assert_eq!(meta.title, "Song title");
        assert_eq!(meta.artist, "Artist One, Artist Two");
        assert_eq!(meta.album, "Record");
        assert_eq!(meta.year, Some(2023));
        assert!(load_embedded_picture(&path).is_none());
        assert!(front_cover(b"invalid image".to_vec()).is_none());
    }

    #[test]
    fn webp_thumbnail_converts_to_a_picture_supported_by_mp4() {
        let image = front_cover(cover_bytes(ImageFormat::WebP)).unwrap();
        assert_eq!(image.mime_type(), Some(&lofty::picture::MimeType::Jpeg));
        assert_eq!(image.pic_type(), PictureType::CoverFront);
    }
}
