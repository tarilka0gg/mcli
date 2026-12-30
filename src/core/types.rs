use crate::core::diagnostics::redact;
use crate::core::queue::QueueTransition;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub type TrackId = u64;
pub type RequestId = u64;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackSource {
    Local(PathBuf),
    HttpVod {
        url: String,
        ext: String,
        headers: Vec<(String, String)>,
        cover_url: Option<String>,
    },
    Spotify {
        uri: String,
        cover_url: Option<String>,
        /// The helper whose sound it is; none if Soloist plays it.
        #[serde(skip)]
        stream: crate::core::spotify::helper::Stream,
    },
}

impl std::fmt::Debug for TrackSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(path) => formatter
                .debug_tuple("Local")
                .field(&redact(&path.to_string_lossy()))
                .finish(),
            Self::HttpVod { ext, .. } => formatter
                .debug_struct("HttpVod")
                .field("ext", &redact(ext))
                .finish_non_exhaustive(),
            Self::Spotify { .. } => formatter.debug_struct("Spotify").finish_non_exhaustive(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackMeta {
    pub id: TrackId,
    pub source: TrackSource,
    pub file_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    #[serde(default)]
    pub year: Option<u16>,
    #[serde(default)]
    pub album_artist: Option<String>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub duration_ms: Option<u64>,
    pub container: String,
    pub codec: String,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub bit_depth: Option<u8>,
    pub bitrate_kbps: Option<u32>,
    pub file_size: u64,
    pub mtime_secs: u64,
    pub first_seen_secs: u64,
    pub search_haystack: String,
}

impl TrackMeta {
    pub fn quality_badge(&self) -> String {
        let codec = if self.codec.is_empty() {
            self.container.to_uppercase()
        } else {
            self.codec.to_uppercase()
        };
        match (self.bit_depth, self.sample_rate, self.bitrate_kbps) {
            (Some(bits), Some(sr), _) if bits >= 16 => {
                let khz = sr as f32 / 1000.0;
                if (khz - khz.round()).abs() < 0.05 {
                    format!("{codec} {bits}/{:.0}", khz)
                } else {
                    format!("{codec} {bits}/{:.1}", khz)
                }
            }
            (_, _, Some(kbps)) if kbps > 0 => format!("{codec} {kbps}k"),
            (_, Some(sr), _) => format!("{codec} {:.1}k", sr as f32 / 1000.0),
            _ => codec,
        }
    }

    pub fn quality_score(&self) -> u64 {
        let lossless_bonus = match self.codec.to_ascii_lowercase().as_str() {
            "flac" | "alac" | "wav" | "pcm" => 1_000_000_000,
            _ => 0,
        };
        let bits = self.bit_depth.unwrap_or(0) as u64 * 1_000_000;
        let sr = self.sample_rate.unwrap_or(0) as u64;
        let kbps = self.bitrate_kbps.unwrap_or(0) as u64 * 100;
        lossless_bonus + bits + sr + kbps
    }
}

#[derive(Debug, Clone)]
pub struct Playable {
    pub track_id: TrackId,
    pub source: TrackSource,
    pub duration_ms: Option<u64>,
}

impl From<&TrackMeta> for Playable {
    fn from(m: &TrackMeta) -> Self {
        Self {
            track_id: m.id,
            source: m.source.clone(),
            duration_ms: m.duration_ms,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SourceCapabilities {
    pub seekable: bool,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransportState {
    #[default]
    Stopped,
    Buffering,
    Playing,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OutputMode {
    #[default]
    Shared,
    Exclusive,
}

#[derive(Debug, Clone)]
pub struct OutputFormatInfo {
    pub device_name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub mode: OutputMode,
}

#[derive(Debug, Clone)]
pub enum AudioCommand {
    Open {
        playable: Playable,
        autoplay: bool,
        resume_ms: Option<u64>,
        request_id: RequestId,
        stream_open: Option<crate::core::stream::http_source::HttpOpenOptions>,
    },
    PrimeNext {
        playable: Option<Playable>,
        transition: Option<QueueTransition>,
    },
    SetPaused(bool),
    Seek {
        target_ms: u64,
        request_id: RequestId,
    },
    SetVolume(f32), // 0.0..=1.0
    SetEqualizer(crate::core::audio::eq::EqSettings),
    SetDevice {
        request_id: RequestId,
        device_name: Option<String>,
        mode: OutputMode,
    },
    RecoverOutput(String),
    Stop,
    Shutdown,
}

pub type AnalysisConsumer = ringbuf::HeapCons<(f32, f32)>;

pub enum AudioEvent {
    Opened {
        request_id: RequestId,
    },
    SeekCompleted {
        request_id: RequestId,
        actual_ms: u64,
    },
    TrackChanged {
        transition: QueueTransition,
        track_id: TrackId,
    },
    Ended {
        track_id: TrackId,
        request_id: RequestId,
    },
    SourceFailed {
        error: crate::core::audio::decode::DecodeError,
        request_id: RequestId,
        track_id: TrackId,
    },
    DeviceConfirmed {
        request_id: RequestId,
        format: OutputFormatInfo,
        analysis: AnalysisConsumer,
    },
    DeviceFailed {
        request_id: RequestId,
        active: Option<OutputFormatInfo>,
        analysis: Option<AnalysisConsumer>,
        message: String,
    },
    OutputRecovered {
        format: OutputFormatInfo,
        analysis: AnalysisConsumer,
        reason: String,
    },
    OutputUnavailable(String),
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct PlaybackSnapshot {
    pub track_id: Option<TrackId>,
    pub position_ms: u64,
    pub duration_ms: Option<u64>,
    pub state: TransportState,
    pub output_format: Option<OutputFormatInfo>,
    pub seekable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SortField {
    #[default]
    Artist,
    Title,
    Album,
    DateAdded,
    Duration,
    Quality,
}

impl SortField {
    pub fn next(self) -> Self {
        match self {
            Self::Artist => Self::Title,
            Self::Title => Self::Album,
            Self::Album => Self::DateAdded,
            Self::DateAdded => Self::Duration,
            Self::Duration => Self::Quality,
            Self::Quality => Self::Artist,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Artist => "Artist",
            Self::Title => "Title",
            Self::Album => "Album",
            Self::DateAdded => "Date",
            Self::Duration => "Length",
            Self::Quality => "Quality",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SortDir {
    #[default]
    Asc,
    Desc,
}

impl SortDir {
    pub fn toggle(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }

    pub fn arrow(self) -> &'static str {
        match self {
            Self::Asc => "↑",
            Self::Desc => "↓",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum IconSet {
    #[default]
    Unicode,
    Ascii,
}

impl IconSet {
    pub fn toggle(self) -> Self {
        match self {
            Self::Unicode => Self::Ascii,
            Self::Ascii => Self::Unicode,
        }
    }
}

impl RepeatMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SourceTab {
    #[default]
    Local,
    SoundCloud,
    /// Only shown while signed in, as the next.
    Spotify,
    YouTube,
}

/// What plays Spotify songs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SpotifyPlayer {
    /// librespot, in a helper program: equalizer, visualizer and seeking are
    /// mcli's own. Spotify refuses it for some accounts.
    #[default]
    BuiltIn,
    /// Spotify's own.
    Soloist,
}

impl SpotifyPlayer {
    pub fn next(self) -> Self {
        match self {
            Self::BuiltIn => Self::Soloist,
            Self::Soloist => Self::BuiltIn,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::BuiltIn => "Built in (librespot)",
            Self::Soloist => "Soloist (Spotify's own)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CoverMode {
    #[default]
    Disc,
    Spin3D,
    StaticGlow,
}

impl CoverMode {
    pub fn next(self) -> Self {
        match self {
            Self::Disc => Self::Spin3D,
            Self::Spin3D => Self::StaticGlow,
            Self::StaticGlow => Self::Disc,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Disc => "disc",
            Self::Spin3D => "3D axis",
            Self::StaticGlow => "static",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum GlyphPalette {
    /// Plain ASCII: only a fallback (compatibility mode, no kitty graphics). A saved
    /// "Ascii" from older versions loads as `AsciiMini`.
    #[serde(skip_deserializing)]
    Ascii,
    /// Half blocks: only the fallback for HD without terminal graphics.
    #[serde(skip_deserializing)]
    HalfBlock,
    /// The cover as a terminal image.
    #[serde(alias = "HalfBlock")]
    Pixel,
    /// ASCII text over half-size ASCII drawn as an image.
    #[default]
    #[serde(alias = "Ascii", alias = "AsciiBraille")]
    AsciiMini,
    /// Half-size ASCII alone.
    #[serde(alias = "EdgeMini")]
    Mini,
}

/// The image a layered palette draws under the terminal text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArtLayer {
    Mini,
    MiniAlone,
    /// Mini ASCII alone on a grid this many hundredths finer than the
    /// terminal's (`z`); no text over it.
    Fine(u16),
}

impl GlyphPalette {
    /// The `g` cycle: HD, ASCII over mini ASCII, mini ASCII.
    pub fn next(self) -> Self {
        match self {
            Self::Pixel | Self::HalfBlock => Self::AsciiMini,
            Self::AsciiMini | Self::Ascii => Self::Mini,
            Self::Mini => Self::Pixel,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ascii => "ascii",
            Self::HalfBlock => "pixel",
            Self::Pixel => "hd",
            Self::AsciiMini => "ascii+mini",
            Self::Mini => "mini",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Ascii => "ASCII",
            Self::HalfBlock => "Pixel",
            Self::Pixel => "HD",
            Self::AsciiMini => "ASCII + mini ASCII",
            Self::Mini => "Mini ASCII",
        }
    }

    /// The image under the text, for the layered palettes (kitty graphics only).
    pub fn under_layer(self) -> Option<ArtLayer> {
        match self {
            Self::AsciiMini => Some(ArtLayer::Mini),
            Self::Mini => Some(ArtLayer::MiniAlone),
            Self::Ascii | Self::HalfBlock | Self::Pixel => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VisualizerMode {
    #[default]
    Bars,
    #[serde(alias = "Orbit")]
    Perimeter,
    Off,
}

impl VisualizerMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Bars,
            Self::Bars => Self::Perimeter,
            Self::Perimeter => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bars => "Bars",
            Self::Perimeter => "Around cover",
            Self::Off => "Off",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PlayerView {
    #[default]
    Split,
    CoverLyrics,
    SideLyrics,
    CoverOnly,
}

impl PlayerView {
    pub fn is_centered_zen(self) -> bool {
        matches!(self, Self::CoverLyrics | Self::CoverOnly)
    }

    pub fn next(self) -> Self {
        match self {
            Self::Split => Self::CoverLyrics,
            Self::CoverLyrics => Self::SideLyrics,
            Self::SideLyrics => Self::CoverOnly,
            Self::CoverOnly => Self::Split,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Split => "Player and list",
            Self::CoverLyrics => "Cover + karaoke",
            Self::SideLyrics => "Cover | lyrics",
            Self::CoverOnly => "Cover only",
        }
    }

    pub fn zen_layout(self) -> Option<ZenLayout> {
        match self {
            Self::Split => None,
            Self::CoverLyrics => Some(ZenLayout::CoverLyrics),
            Self::SideLyrics => Some(ZenLayout::SideLyrics),
            Self::CoverOnly => Some(ZenLayout::CoverOnly),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ZenLayout {
    #[default]
    CoverLyrics,
    SideLyrics,
    CoverOnly,
    Towers, // Legacy config value, normalized when AppConfig is deserialized.
}

pub fn format_time_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins}:{secs:02}")
}
