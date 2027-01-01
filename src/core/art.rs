use crate::core::fft::NUM_BANDS;
use crate::core::types::{CoverMode, GlyphPalette, TrackId, TrackSource};
use crossbeam_channel::{Receiver, Sender, bounded};
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, RgbaImage};
use lofty::file::TaggedFileExt;
use lofty::picture::PictureType;
use lofty::probe::Probe;
use std::f32::consts::{PI, TAU};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const TEX_SIZE: u32 = 192;

/// Shape-aware 6-region ASCII glyph dictionary: [top-L, top-R, mid-L, mid-R, bot-L, bot-R].
/// Matching a 2x3 brightness vector per terminal cell recovers diagonal edges, curves, faces, and text
/// with 6x higher spatial clarity than 1D luminance ramps — with pure foreground glyphs (no bg fill).
struct ShapeGlyph {
    ch: char,
    w: [f32; 6],
}

const SHAPE_GLYPHS: &[ShapeGlyph] = &[
    // Dots & sparse accents
    ShapeGlyph {
        ch: '.',
        w: [0.00, 0.00, 0.00, 0.00, 0.18, 0.18],
    },
    ShapeGlyph {
        ch: ',',
        w: [0.00, 0.00, 0.00, 0.00, 0.12, 0.30],
    },
    ShapeGlyph {
        ch: '`',
        w: [0.28, 0.04, 0.00, 0.00, 0.00, 0.00],
    },
    ShapeGlyph {
        ch: '\'',
        w: [0.16, 0.24, 0.00, 0.00, 0.00, 0.00],
    },
    ShapeGlyph {
        ch: '"',
        w: [0.34, 0.34, 0.00, 0.00, 0.00, 0.00],
    },
    ShapeGlyph {
        ch: '^',
        w: [0.36, 0.36, 0.10, 0.10, 0.00, 0.00],
    },
    ShapeGlyph {
        ch: '_',
        w: [0.00, 0.00, 0.00, 0.00, 0.48, 0.48],
    },
    ShapeGlyph {
        ch: '-',
        w: [0.00, 0.00, 0.34, 0.34, 0.00, 0.00],
    },
    ShapeGlyph {
        ch: '~',
        w: [0.08, 0.08, 0.36, 0.36, 0.04, 0.04],
    },
    ShapeGlyph {
        ch: ':',
        w: [0.06, 0.06, 0.28, 0.28, 0.22, 0.22],
    },
    ShapeGlyph {
        ch: ';',
        w: [0.04, 0.04, 0.26, 0.26, 0.24, 0.36],
    },
    ShapeGlyph {
        ch: '=',
        w: [0.06, 0.06, 0.52, 0.52, 0.14, 0.14],
    },
    // Diagonals & verticals
    ShapeGlyph {
        ch: '/',
        w: [0.05, 0.58, 0.28, 0.34, 0.58, 0.05],
    },
    ShapeGlyph {
        ch: '\\',
        w: [0.58, 0.05, 0.34, 0.28, 0.05, 0.58],
    },
    ShapeGlyph {
        ch: '|',
        w: [0.28, 0.28, 0.42, 0.42, 0.28, 0.28],
    },
    ShapeGlyph {
        ch: '!',
        w: [0.34, 0.34, 0.36, 0.36, 0.24, 0.24],
    },
    ShapeGlyph {
        ch: '(',
        w: [0.12, 0.42, 0.46, 0.10, 0.12, 0.42],
    },
    ShapeGlyph {
        ch: ')',
        w: [0.42, 0.12, 0.10, 0.46, 0.42, 0.12],
    },
    ShapeGlyph {
        ch: '[',
        w: [0.58, 0.22, 0.56, 0.06, 0.58, 0.22],
    },
    ShapeGlyph {
        ch: ']',
        w: [0.22, 0.58, 0.06, 0.56, 0.22, 0.58],
    },
    ShapeGlyph {
        ch: '<',
        w: [0.08, 0.46, 0.52, 0.12, 0.08, 0.46],
    },
    ShapeGlyph {
        ch: '>',
        w: [0.46, 0.08, 0.12, 0.52, 0.46, 0.08],
    },
    // Asymmetric shapes (corners, halves, curves)
    ShapeGlyph {
        ch: 'r',
        w: [0.06, 0.08, 0.58, 0.42, 0.48, 0.06],
    },
    ShapeGlyph {
        ch: '7',
        w: [0.64, 0.68, 0.14, 0.52, 0.36, 0.14],
    },
    ShapeGlyph {
        ch: 'L',
        w: [0.56, 0.04, 0.56, 0.06, 0.68, 0.58],
    },
    ShapeGlyph {
        ch: 'J',
        w: [0.06, 0.56, 0.08, 0.56, 0.54, 0.64],
    },
    ShapeGlyph {
        ch: 'T',
        w: [0.68, 0.68, 0.32, 0.32, 0.28, 0.28],
    },
    ShapeGlyph {
        ch: 'Y',
        w: [0.62, 0.62, 0.44, 0.44, 0.26, 0.26],
    },
    ShapeGlyph {
        ch: 'v',
        w: [0.06, 0.06, 0.54, 0.54, 0.38, 0.38],
    },
    ShapeGlyph {
        ch: 'n',
        w: [0.06, 0.06, 0.62, 0.62, 0.52, 0.52],
    },
    ShapeGlyph {
        ch: 'u',
        w: [0.04, 0.04, 0.52, 0.52, 0.64, 0.64],
    },
    ShapeGlyph {
        ch: 'c',
        w: [0.06, 0.06, 0.62, 0.34, 0.58, 0.38],
    },
    ShapeGlyph {
        ch: 'o',
        w: [0.08, 0.08, 0.62, 0.62, 0.60, 0.60],
    },
    ShapeGlyph {
        ch: 'd',
        w: [0.08, 0.62, 0.58, 0.68, 0.62, 0.68],
    },
    ShapeGlyph {
        ch: 'b',
        w: [0.62, 0.08, 0.68, 0.58, 0.68, 0.62],
    },
    ShapeGlyph {
        ch: 'p',
        w: [0.10, 0.08, 0.68, 0.58, 0.66, 0.24],
    },
    ShapeGlyph {
        ch: 'q',
        w: [0.08, 0.10, 0.58, 0.68, 0.24, 0.66],
    },
    ShapeGlyph {
        ch: 'P',
        w: [0.76, 0.64, 0.74, 0.54, 0.58, 0.08],
    },
    ShapeGlyph {
        ch: 'F',
        w: [0.76, 0.68, 0.72, 0.48, 0.56, 0.06],
    },
    ShapeGlyph {
        ch: '+',
        w: [0.16, 0.16, 0.62, 0.62, 0.20, 0.20],
    },
    ShapeGlyph {
        ch: '*',
        w: [0.56, 0.56, 0.58, 0.58, 0.14, 0.14],
    },
    // High-density solids
    ShapeGlyph {
        ch: 'X',
        w: [0.68, 0.68, 0.66, 0.66, 0.68, 0.68],
    },
    ShapeGlyph {
        ch: 'H',
        w: [0.70, 0.70, 0.80, 0.80, 0.70, 0.70],
    },
    ShapeGlyph {
        ch: '%',
        w: [0.78, 0.42, 0.56, 0.56, 0.42, 0.78],
    },
    ShapeGlyph {
        ch: '#',
        w: [0.80, 0.80, 0.88, 0.88, 0.80, 0.80],
    },
    ShapeGlyph {
        ch: 'M',
        w: [0.88, 0.88, 0.86, 0.86, 0.74, 0.74],
    },
    ShapeGlyph {
        ch: 'W',
        w: [0.74, 0.74, 0.86, 0.86, 0.88, 0.88],
    },
    ShapeGlyph {
        ch: '@',
        w: [0.92, 0.92, 0.98, 0.98, 0.92, 0.92],
    },
];

#[derive(Debug, Clone, Copy, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0 };
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AsciiCell {
    pub ch: char,
    pub fg: Rgb,
    pub bg: Option<Rgb>,
}

impl AsciiCell {
    fn half_block(fg: Rgb, bg: Option<Rgb>) -> Self {
        Self { ch: '▀', fg, bg }
    }
}

impl Default for AsciiCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: Rgb::BLACK,
            bg: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AsciiFrame {
    pub width: usize,
    pub height: usize,
    pub cells: Vec<AsciiCell>,
}

impl AsciiFrame {
    pub fn resize(&mut self, width: usize, height: usize) {
        self.width = width;
        self.height = height;
        self.cells.clear();
        self.cells.resize(width * height, AsciiCell::default());
    }
}

#[derive(Debug, Clone)]
pub struct CoverTexture {
    pub track_id: TrackId,
    pub size: u32,
    /// Linear RGB float pixels [r, g, b] in 0.0..=1.0
    pub pixels: Vec<[f32; 3]>,
    pub accent: [f32; 3],
    pub accent_secondary: [f32; 3],
}

impl CoverTexture {
    pub fn from_image(track_id: TrackId, img: &DynamicImage) -> Self {
        let (w, h) = img.dimensions();
        let side = w.min(h).max(1);
        let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
        let resized: RgbaImage = cropped
            .resize_exact(TEX_SIZE, TEX_SIZE, FilterType::Lanczos3)
            .to_rgba8();

        let mut raw = Vec::with_capacity((TEX_SIZE * TEX_SIZE) as usize);
        let mut bright_colors: Vec<[f32; 3]> = Vec::new();

        for px in resized.pixels() {
            let mut lin = [
                srgb_to_linear(px[0]),
                srgb_to_linear(px[1]),
                srgb_to_linear(px[2]),
            ];
            lin = boost_saturation(lin, 1.22);
            raw.push(lin);

            let mx = lin[0].max(lin[1]).max(lin[2]);
            let mn = lin[0].min(lin[1]).min(lin[2]);
            let sat = if mx > 0.05 { (mx - mn) / mx } else { 0.0 };
            if mx > 0.18 && sat > 0.22 {
                bright_colors.push(lin);
            }
        }

        // Unsharp mask for crisp edges in pure ASCII & HD
        let pixels = sharpen_linear(&raw, TEX_SIZE as usize, TEX_SIZE as usize, 0.55);

        let (accent, accent_secondary) = extract_accents(&bright_colors, track_id);
        Self {
            track_id,
            size: TEX_SIZE,
            pixels,
            accent,
            accent_secondary,
        }
    }

    pub fn procedural(track_id: TrackId) -> Self {
        let hue1 = ((track_id % 360) as f32) / 360.0;
        let hue2 = (hue1 + 0.36) % 1.0;
        let c1 = hsv_to_linear(hue1, 0.78, 0.85);
        let c2 = hsv_to_linear(hue2, 0.82, 0.75);

        let mut pixels = Vec::with_capacity((TEX_SIZE * TEX_SIZE) as usize);
        let half = TEX_SIZE as f32 * 0.5;
        for y in 0..TEX_SIZE {
            for x in 0..TEX_SIZE {
                let nx = (x as f32 - half) / half;
                let ny = (y as f32 - half) / half;
                let r = (nx * nx + ny * ny).sqrt();
                let a = ny.atan2(nx);
                let swirl = ((r * 7.5 - a * 2.0).sin() * 0.5 + 0.5).powf(1.4);
                let ring = ((r * 14.0).cos() * 0.5 + 0.5) * 0.35;
                let t = (swirl * 0.75 + ring).clamp(0.0, 1.0);
                let radial = (1.05 - r * 0.65).clamp(0.15, 1.0);
                let col = [
                    (c1[0] * (1.0 - t) + c2[0] * t) * radial,
                    (c1[1] * (1.0 - t) + c2[1] * t) * radial,
                    (c1[2] * (1.0 - t) + c2[2] * t) * radial,
                ];
                pixels.push(col);
            }
        }
        Self {
            track_id,
            size: TEX_SIZE,
            pixels,
            accent: c1,
            accent_secondary: c2,
        }
    }

    #[inline]
    pub fn raster(&self, width: u32, height: u32, mode: CoverMode, angle: f32) -> image::RgbaImage {
        let w = width as f32 * 0.5;
        let h = height as f32 * 0.5;
        let projection = if mode == CoverMode::Spin3D {
            spin_projection_extent()
        } else {
            1.0
        };
        let scale = w.min(h) * 0.95 / projection;
        let spin = Spin::new(angle);
        image::RgbaImage::from_fn(width, height, |x, y| {
            let (color, coverage) = sample_mode(
                self,
                (x as f32 + 0.5 - w) / scale,
                (h - y as f32 - 0.5) / scale,
                spin,
                mode,
            );
            let alpha = (coverage * 255.0).round() as u8;
            if alpha == 0 {
                return image::Rgba([0, 0, 0, 0]);
            }
            let rgb = linear_to_rgb(color);
            image::Rgba([rgb.r, rgb.g, rgb.b, alpha])
        })
    }

    pub fn sample_uv(&self, u: f32, v: f32) -> [f32; 3] {
        let s = self.size as f32;
        let fx = (u.clamp(0.0, 0.9999) * (s - 1.0)).clamp(0.0, s - 1.001);
        let fy = (v.clamp(0.0, 0.9999) * (s - 1.0)).clamp(0.0, s - 1.001);
        let x0 = fx as u32;
        let y0 = fy as u32;
        let x1 = (x0 + 1).min(self.size - 1);
        let y1 = (y0 + 1).min(self.size - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let sz = self.size as usize;
        let c00 = self.pixels[y0 as usize * sz + x0 as usize];
        let c10 = self.pixels[y0 as usize * sz + x1 as usize];
        let c01 = self.pixels[y1 as usize * sz + x0 as usize];
        let c11 = self.pixels[y1 as usize * sz + x1 as usize];

        let mut out = [0.0f32; 3];
        for i in 0..3 {
            let top = c00[i] * (1.0 - tx) + c10[i] * tx;
            let bot = c01[i] * (1.0 - tx) + c11[i] * tx;
            out[i] = top * (1.0 - ty) + bot * ty;
        }
        out
    }
}

pub struct ArtRequest {
    pub track_id: TrackId,
    pub source: TrackSource,
}

pub struct ArtLoaded {
    pub track_id: TrackId,
    pub texture: Arc<CoverTexture>,
    /// Cover for desktop media widgets (MPRIS `mpris:artUrl`).
    pub art_url: Option<String>,
}

pub fn spawn_art_worker() -> (Sender<ArtRequest>, Receiver<ArtLoaded>) {
    let (req_tx, req_rx) = bounded::<ArtRequest>(16);
    let (res_tx, res_rx) = bounded::<ArtLoaded>(16);

    std::thread::Builder::new()
        .name("art-loader".into())
        .spawn(move || {
            while let Ok(mut req) = req_rx.recv() {
                while let Ok(newer) = req_rx.try_recv() {
                    req = newer;
                }
                let (tex, art_url) = load_cover_for_source(req.track_id, &req.source);
                let _ = res_tx.send(ArtLoaded {
                    track_id: req.track_id,
                    texture: Arc::new(tex),
                    art_url,
                });
            }
        })
        .ok();

    (req_tx, res_rx)
}

fn load_cover_for_source(
    track_id: TrackId,
    source: &TrackSource,
) -> (CoverTexture, Option<String>) {
    match source {
        TrackSource::Local(path) => {
            if let Some(img) = load_embedded_picture(path)
                .or_else(|| load_sidecar_picture(path))
                .or_else(|| load_folder_picture(path))
            {
                let url = write_media_cover(track_id, &img);
                return (CoverTexture::from_image(track_id, &img), url);
            }
        }
        TrackSource::HttpVod {
            cover_url: Some(url),
            ..
        }
        | TrackSource::Spotify {
            cover_url: Some(url),
            ..
        } => {
            if let Some(img) = load_http_picture(url) {
                // the address of a cover on the user's own server has the login in it
                let shown = if crate::core::subsonic::login::has_login(url) {
                    write_media_cover(track_id, &img)
                } else {
                    Some(url.clone())
                };
                return (CoverTexture::from_image(track_id, &img), shown);
            }
        }
        TrackSource::HttpVod {
            cover_url: None, ..
        }
        | TrackSource::Spotify {
            cover_url: None, ..
        } => {}
    }
    (CoverTexture::procedural(track_id), None)
}

/// Writes the cover as a small JPEG for desktop media widgets and returns its
/// `file://` URL. One file per track id so widgets reload on change; the
/// previous one is removed. Lives in `$XDG_RUNTIME_DIR` (tmpfs) when set.
fn write_media_cover(track_id: TrackId, img: &DynamicImage) -> Option<String> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(crate::config::app_data_dir);
    let path = dir.join(format!("mcli-cover-{track_id:016x}.jpg"));
    if !path.exists() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("mcli-cover-") && name.ends_with(".jpg") {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let small = img.thumbnail(512, 512).to_rgb8();
        small
            .save_with_format(&path, image::ImageFormat::Jpeg)
            .ok()?;
    }
    Some(format!("file://{}", path.display()))
}

/// Cover saved next to a cached stream file (e.g. SoundCloud HLS downloads).
pub(crate) fn cover_sidecar_path(audio_path: &Path) -> PathBuf {
    let mut name = audio_path.file_name().unwrap_or_default().to_os_string();
    name.push(".cover");
    audio_path.with_file_name(name)
}

fn load_sidecar_picture(audio_path: &Path) -> Option<DynamicImage> {
    let bytes = std::fs::read(cover_sidecar_path(audio_path)).ok()?;
    image::load_from_memory(&bytes).ok()
}

fn load_http_picture(url: &str) -> Option<DynamicImage> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(6)))
        .user_agent("term-player/0.1")
        .build()
        .new_agent();
    let mut request = agent.get(url);
    if crate::core::subsonic::login::has_login(url) {
        request = request.header("User-Agent", crate::core::subsonic::login::USER_AGENT);
    }
    let mut resp = request.call().ok()?;
    let mut bytes = Vec::new();
    use std::io::Read;
    resp.body_mut()
        .as_reader()
        .take(4 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    image::load_from_memory(&bytes).ok()
}

pub(crate) fn load_embedded_picture(path: &Path) -> Option<DynamicImage> {
    let tagged = Probe::open(path).ok()?.read().ok()?;
    for tag in tagged.tags() {
        if let Some(pic) = tag
            .pictures()
            .iter()
            .find(|p| p.pic_type() == PictureType::CoverFront)
            .or_else(|| tag.pictures().first())
        {
            if let Ok(img) = image::load_from_memory(pic.data()) {
                return Some(img);
            }
        }
    }
    None
}

fn load_folder_picture(audio_path: &Path) -> Option<DynamicImage> {
    let dir = audio_path.parent()?;
    let candidates = [
        "cover.jpg",
        "cover.jpeg",
        "cover.png",
        "cover.webp",
        "folder.jpg",
        "folder.jpeg",
        "folder.png",
        "front.jpg",
        "front.png",
        "album.jpg",
        "album.png",
    ];
    for name in candidates {
        let p: PathBuf = dir.join(name);
        if p.is_file() {
            if let Ok(img) = image::open(&p) {
                return Some(img);
            }
        }
    }
    None
}

pub struct CoverRenderer {
    pub texture: Arc<CoverTexture>,
    pub revision: u64,
    pub angle: f32,
    pub angular_vel: f32,
    pub transition_t: f32,
    pub transition_seed: u64,
    pub frame: AsciiFrame,
    /// The cells as last handed to the terminal, for colour hysteresis.
    shown: AsciiFrame,
}

impl CoverRenderer {
    pub fn new() -> Self {
        Self {
            texture: Arc::new(CoverTexture::procedural(42)),
            revision: 0,
            angle: 0.0,
            angular_vel: 0.0,
            transition_t: 1.0,
            transition_seed: 1,
            frame: AsciiFrame::default(),
            shown: AsciiFrame::default(),
        }
    }

    pub fn set_texture(&mut self, tex: Arc<CoverTexture>, animate_particles: bool) {
        self.transition_seed = tex.track_id.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5;
        self.texture = tex;
        self.revision += 1;
        self.transition_t = if animate_particles { 0.0 } else { 1.0 };
    }

    pub fn accent_rgb(&self) -> (Rgb, Rgb) {
        (
            linear_to_rgb(self.texture.accent),
            linear_to_rgb(self.texture.accent_secondary),
        )
    }

    pub fn update(&mut self, dt_secs: f32, is_playing: bool, mode: CoverMode) {
        let target_vel = if !is_playing {
            0.0
        } else {
            match mode {
                CoverMode::Disc | CoverMode::Spin3D => 0.63,
                CoverMode::StaticGlow => 0.0,
            }
        };
        let tau = 0.32f32;
        let decay = (-dt_secs / tau).exp();
        self.angular_vel = target_vel + (self.angular_vel - target_vel) * decay;
        self.angle = (self.angle + self.angular_vel * dt_secs) % TAU;

        if self.transition_t < 1.0 {
            self.transition_t = (self.transition_t + dt_secs / 0.68).min(1.0);
        }
    }

    pub fn render(
        &mut self,
        width: usize,
        height: usize,
        mode: CoverMode,
        palette: GlyphPalette,
        _bass: f32,
        orbit_bands: Option<&[f32; NUM_BANDS]>,
    ) {
        self.frame.resize(width, height);
        let text = !matches!(palette, GlyphPalette::HalfBlock | GlyphPalette::Pixel);
        if width < 2 || height < 2 || (text && (width < 6 || height < 4)) {
            return;
        }

        let margin = if orbit_bands.is_some() { 0.64 } else { 0.95 };
        let CellGeometry {
            cx,
            cy,
            scale,
            aspect,
        } = CellGeometry::new(width, height, mode, margin, CellGeometry::TEXT_ASPECT);

        match palette {
            GlyphPalette::HalfBlock | GlyphPalette::Pixel => {
                self.render_half_block(width, height, cx, cy, scale, aspect, mode);
            }
            GlyphPalette::Ascii | GlyphPalette::AsciiMini => {
                self.render_shape_ascii(width, height, cx, cy, scale, aspect, mode);
            }
            // The image under the text is the whole picture.
            GlyphPalette::Mini => return,
        }

        // Particle assembly transition on track switch
        if self.transition_t < 0.999 {
            self.apply_particle_transition(width, height);
        }

        // Circular Orbit equalizer rays around the cover
        if let Some(bands) = orbit_bands.filter(|_| mode == CoverMode::Disc) {
            self.overlay_orbit_rays(width, height, cx, cy, scale, aspect, bands);
        }
        self.hold_small_colour_changes();
    }

    /// Lighting shifts every cell's colour a little on every frame. A terminal
    /// redraw costs ~20 bytes per cell, so a cell keeps the colour already on
    /// screen until its glyph changes or the colour moves visibly.
    fn hold_small_colour_changes(&mut self) {
        let close = |a: Rgb, b: Rgb| {
            a.r.abs_diff(b.r) <= COLOUR_HOLD
                && a.g.abs_diff(b.g) <= COLOUR_HOLD
                && a.b.abs_diff(b.b) <= COLOUR_HOLD
        };
        if self.shown.width == self.frame.width && self.shown.height == self.frame.height {
            for (cell, shown) in self.frame.cells.iter_mut().zip(&self.shown.cells) {
                if cell.ch != shown.ch {
                    continue;
                }
                if close(cell.fg, shown.fg) {
                    cell.fg = shown.fg;
                }
                if let (Some(bg), Some(old)) = (cell.bg, shown.bg)
                    && close(bg, old)
                {
                    cell.bg = Some(old);
                }
            }
        }
        self.shown.clone_from(&self.frame);
    }

    /// 6-region shape-matching pure ASCII renderer (no background fill, crisp contours & details).
    #[allow(clippy::too_many_arguments)]
    fn render_shape_ascii(
        &mut self,
        width: usize,
        height: usize,
        cx: f32,
        cy: f32,
        scale: f32,
        aspect: f32,
        mode: CoverMode,
    ) {
        let step_x = aspect / scale;
        let step_y = 1.0 / scale;

        // 2x3 sub-cell sample offsets: top-L, top-R, mid-L, mid-R, bot-L, bot-R
        const SUB_OFFSETS: [(f32, f32); 6] = [
            (-0.25, 0.33),
            (0.25, 0.33),
            (-0.25, 0.00),
            (0.25, 0.00),
            (-0.25, -0.33),
            (0.25, -0.33),
        ];

        let spin = Spin::new(self.angle);
        for row in 0..height {
            for col in 0..width {
                let bx = (col as f32 + 0.5 - cx) * step_x;
                let by = (cy - (row as f32 + 0.5)) * step_y;

                let mut sub_luma = [0.0f32; 6];
                let mut weighted_col = [0.0f32; 3];
                let mut total_w = 0.0f32;
                let mut max_sub = 0.0f32;
                let mut cov_sum = 0.0f32;

                for (k, &(ox, oy)) in SUB_OFFSETS.iter().enumerate() {
                    let sx = bx + ox * step_x;
                    let sy = by + oy * step_y;
                    let (c, cov) = sample_mode(&self.texture, sx, sy, spin, mode);
                    cov_sum += cov;
                    if cov > 0.01 {
                        // Perceptual brightness curve so dark hair/eyes & bright highlights both stay distinct
                        let y = (pow_054(luma(c)) * cov).clamp(0.0, 1.0);
                        sub_luma[k] = y;
                        if y > max_sub {
                            max_sub = y;
                        }
                        // Weight color by brightness so edge glyphs pick the foreground subject color
                        let cw = (y + 0.12) * cov;
                        weighted_col[0] += c[0] * cw;
                        weighted_col[1] += c[1] * cw;
                        weighted_col[2] += c[2] * cw;
                        total_w += cw;
                    }
                }

                if cov_sum < 0.35 || max_sub < 0.03 {
                    continue;
                }

                // Local directional contrast enhancement inside the 2x3 cell
                let mut shaped = sub_luma;
                if max_sub > 0.08 {
                    let inv_max = 1.0 / max_sub;
                    for v in &mut shaped {
                        let rel = *v * inv_max;
                        // Sharpen shape vector while preserving overall cell brightness
                        *v = (pow_155(rel) * max_sub).clamp(0.0, 1.0);
                    }
                }

                let ch = match_shape_glyph(&shaped);

                // Boost foreground color slightly because pure ASCII glyphs cover ~45% of cell area
                let inv_w = 1.0 / total_w.max(1e-5);
                let fg_lin = [
                    (weighted_col[0] * inv_w * 1.28).min(1.0),
                    (weighted_col[1] * inv_w * 1.28).min(1.0),
                    (weighted_col[2] * inv_w * 1.28).min(1.0),
                ];

                self.frame.cells[row * width + col] = AsciiCell {
                    ch,
                    fg: linear_to_rgb(fg_lin),
                    bg: None,
                };
            }
        }
    }

    fn apply_particle_transition(&mut self, width: usize, height: usize) {
        let trans = self.transition_t;
        let len = width * height;
        let src = self.frame.cells.clone();
        self.frame.cells.fill(AsciiCell::default());

        for row in 0..height {
            for col in 0..width {
                let idx = row * width + col;
                let cell = src[idx];
                if cell.ch == ' ' {
                    continue;
                }
                let h = cell_hash(col as u32, row as u32, self.transition_seed);
                let jitter_delay = (h & 0xFF) as f32 / 255.0 * 0.35;
                let local_t = ((trans - jitter_delay) / (1.0 - jitter_delay)).clamp(0.0, 1.0);
                let eased = smoothstep(local_t);
                if eased <= 0.02 {
                    continue;
                }
                let scatter_ang = ((h >> 8) & 0xFFFF) as f32 / 65535.0 * TAU;
                let scatter_rad = (0.28 + ((h >> 24) & 0xFF) as f32 / 255.0 * 0.85) * (1.0 - eased);
                let dc = (col as f32 + scatter_ang.cos() * scatter_rad * (width as f32 * 0.22))
                    .round() as isize;
                let dr = (row as f32 + scatter_ang.sin() * scatter_rad * (height as f32 * 0.22))
                    .round() as isize;
                if dc >= 0 && dc < width as isize && dr >= 0 && dr < height as isize {
                    let dst = dr as usize * width + dc as usize;
                    if dst < len {
                        let scale = eased;
                        let fg = Rgb::new(
                            (cell.fg.r as f32 * scale) as u8,
                            (cell.fg.g as f32 * scale) as u8,
                            (cell.fg.b as f32 * scale) as u8,
                        );
                        let bg = cell.bg.map(|b| {
                            Rgb::new(
                                (b.r as f32 * scale) as u8,
                                (b.g as f32 * scale) as u8,
                                (b.b as f32 * scale) as u8,
                            )
                        });
                        self.frame.cells[dst] = AsciiCell {
                            ch: cell.ch,
                            fg,
                            bg,
                        };
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn overlay_orbit_rays(
        &mut self,
        width: usize,
        height: usize,
        cx: f32,
        cy: f32,
        scale: f32,
        aspect: f32,
        bands: &[f32; NUM_BANDS],
    ) {
        let inner_r = 1.08f32;
        let max_ray = 0.56f32;
        let c1 = self.texture.accent;
        let c2 = self.texture.accent_secondary;

        for row in 0..height {
            for col in 0..width {
                let x = (col as f32 + 0.5 - cx) * aspect / scale;
                let y = (cy - (row as f32 + 0.5)) / scale;
                let r = (x * x + y * y).sqrt();
                if r < inner_r || r > inner_r + max_ray {
                    continue;
                }
                let idx = row * width + col;
                if self.frame.cells[idx].ch != ' ' {
                    continue;
                }

                let ang = y.atan2(x);
                let norm_ang = (ang.abs() / PI).clamp(0.0, 0.9999);
                let band_f = norm_ang * (NUM_BANDS - 1) as f32;
                let b0 = band_f.floor() as usize;
                let b1 = (b0 + 1).min(NUM_BANDS - 1);
                let frac = band_f - b0 as f32;
                let amp = (bands[b0] * (1.0 - frac) + bands[b1] * frac).clamp(0.0, 1.0);

                let tip = inner_r + 0.04 + amp * (max_ray - 0.04);
                if r <= tip {
                    let t = ((r - inner_r) / max_ray).clamp(0.0, 1.0);
                    let intensity = (0.45 + amp * 0.75) * (1.0 - t * 0.35);
                    let col_lin = [
                        ((c1[0] * (1.0 - t) + c2[0] * t) * intensity).min(1.0),
                        ((c1[1] * (1.0 - t) + c2[1] * t) * intensity).min(1.0),
                        ((c1[2] * (1.0 - t) + c2[2] * t) * intensity).min(1.0),
                    ];
                    let ch = if r > tip - 0.08 && amp > 0.12 {
                        '▪'
                    } else if t < 0.25 {
                        '█'
                    } else if t < 0.6 {
                        '▓'
                    } else {
                        '▒'
                    };
                    self.frame.cells[idx] = AsciiCell {
                        ch,
                        fg: linear_to_rgb(col_lin),
                        bg: None,
                    };
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_half_block(
        &mut self,
        width: usize,
        height: usize,
        cx: f32,
        cy: f32,
        scale: f32,
        aspect: f32,
        mode: CoverMode,
    ) {
        let step_x = aspect / scale;
        let step_y = 1.0 / scale;
        let spin = Spin::new(self.angle);
        for row in 0..height {
            for col in 0..width {
                let x = (col as f32 + 0.5 - cx) * step_x;
                let y_top = (cy - (row as f32 + 0.25)) * step_y;
                let y_bot = (cy - (row as f32 + 0.75)) * step_y;

                let (c_top, cov_top) = sample_mode(&self.texture, x, y_top, spin, mode);
                let (c_bot, cov_bot) = sample_mode(&self.texture, x, y_bot, spin, mode);

                let idx = row * width + col;
                if cov_top <= 0.04 && cov_bot <= 0.04 {
                    continue;
                }
                let fg = if cov_top > 0.04 {
                    linear_to_rgb(c_top)
                } else {
                    Rgb::BLACK
                };
                let bg = if cov_bot > 0.04 {
                    Some(linear_to_rgb(c_bot))
                } else {
                    None
                };
                self.frame.cells[idx] = AsciiCell::half_block(fg, bg);
            }
        }
    }
}

/// Glyph shapes laid out per dimension so the nearest-glyph search vectorizes.
struct GlyphTable {
    weights: [[f32; GLYPH_COUNT]; 6],
    /// |w|^2 per glyph
    norms: [f32; GLYPH_COUNT],
    chars: [char; GLYPH_COUNT],
}

const GLYPH_COUNT: usize = SHAPE_GLYPHS.len();

static GLYPH_TABLE: std::sync::LazyLock<GlyphTable> = std::sync::LazyLock::new(|| {
    let mut table = GlyphTable {
        weights: [[0.0; GLYPH_COUNT]; 6],
        norms: [0.0; GLYPH_COUNT],
        chars: ['.'; GLYPH_COUNT],
    };
    for (index, glyph) in SHAPE_GLYPHS.iter().enumerate() {
        for (dim, weight) in glyph.w.iter().enumerate() {
            table.weights[dim][index] = *weight;
            table.norms[index] += weight * weight;
        }
        table.chars[index] = glyph.ch;
    }
    table
});

/// Nearest glyph by squared distance. |v - w|^2 = |v|^2 - 2 v.w + |w|^2 and
/// |v|^2 is the same for every glyph, so only |w|^2 - 2 v.w is compared.
#[inline]
fn match_shape_glyph(v: &[f32; 6]) -> char {
    let table = &*GLYPH_TABLE;
    let mut score = table.norms;
    for (dim, weights) in table.weights.iter().enumerate() {
        let factor = -2.0 * v[dim];
        for (score, weight) in score.iter_mut().zip(weights) {
            *score += factor * weight;
        }
    }
    let mut best = 0;
    for (index, value) in score.iter().enumerate().skip(1) {
        if *value < score[best] {
            best = index;
        }
    }
    table.chars[best]
}

/// Where the cover sits in a grid of terminal cells: the shared layout of the
/// ASCII renderers and of the images drawn under their text.
pub struct CellGeometry {
    pub cx: f32,
    pub cy: f32,
    /// Cover radius in cell heights.
    pub scale: f32,
    /// Cell width over cell height.
    pub aspect: f32,
}

impl CellGeometry {
    /// The cells of the terminal's text, taken as twice as tall as wide.
    pub const TEXT_ASPECT: f32 = 0.5;

    /// For a grid of cells `aspect` (width over height) in shape.
    pub fn new(width: usize, height: usize, mode: CoverMode, margin: f32, aspect: f32) -> Self {
        let projection = match mode {
            CoverMode::Spin3D => spin_projection_extent(),
            CoverMode::StaticGlow | CoverMode::Disc => 1.0,
        };
        Self {
            cx: width as f32 * 0.5,
            cy: height as f32 * 0.5,
            scale: (height as f32 * 0.5).min(width as f32 * 0.5 * aspect) * margin / projection,
            aspect,
        }
    }
}

/// Samples the cover `per_x` x `per_y` times per cell on a grid of cells
/// `aspect` (width over height) in shape, row by row: (linear colour, coverage).
/// The ASCII renderers' grid is `CellGeometry::TEXT_ASPECT`.
#[allow(clippy::too_many_arguments)]
pub fn sample_cells(
    tex: &CoverTexture,
    width: usize,
    height: usize,
    per_x: usize,
    per_y: usize,
    mode: CoverMode,
    angle: f32,
    margin: f32,
    aspect: f32,
    out: &mut Vec<([f32; 3], f32)>,
) {
    let g = CellGeometry::new(width, height, mode, margin, aspect);
    let (step_x, step_y) = (g.aspect / g.scale, 1.0 / g.scale);
    let spin = Spin::new(angle);
    out.clear();
    for y in 0..height * per_y {
        let cy = g.cy - (y as f32 + 0.5) / per_y as f32;
        for x in 0..width * per_x {
            let cx = (x as f32 + 0.5) / per_x as f32 - g.cx;
            out.push(sample_mode(tex, cx * step_x, cy * step_y, spin, mode));
        }
    }
}

/// Rotation of the cover for one frame: computed once, not per sample.
#[derive(Clone, Copy)]
struct Spin {
    /// cos(-angle)
    c: f32,
    /// sin(-angle)
    s: f32,
}

impl Spin {
    fn new(angle: f32) -> Self {
        let (s, c) = (-angle).sin_cos();
        Self { c, s }
    }
}

// Direction of the disc's specular highlight (0.65 rad).
const LIGHT_COS: f32 = 0.796_084;
const LIGHT_SIN: f32 = 0.605_186_4;

#[inline]
fn sample_mode(tex: &CoverTexture, x: f32, y: f32, spin: Spin, mode: CoverMode) -> ([f32; 3], f32) {
    match mode {
        CoverMode::Disc => sample_disc(tex, x, y, spin),
        CoverMode::Spin3D => sample_spin_3d(tex, x, y, spin),
        CoverMode::StaticGlow => sample_static(tex, x, y),
    }
}

fn sample_disc(tex: &CoverTexture, x: f32, y: f32, spin: Spin) -> ([f32; 3], f32) {
    let r2 = x * x + y * y;
    if r2 > 1.0 {
        return ([0.0; 3], 0.0);
    }
    let r = r2.sqrt();
    if r < 0.14 {
        return ([0.0; 3], 0.0);
    }
    if r < 0.19 {
        return ([0.28, 0.30, 0.34], 0.9);
    }
    if r > 0.96 {
        let rim = ((1.0 - r) / 0.04).clamp(0.0, 1.0);
        return ([0.25 * rim, 0.28 * rim, 0.33 * rim], rim);
    }

    let (ca, sa) = (spin.c, spin.s);
    let rx = x * ca - y * sa;
    let ry = x * sa + y * ca;
    let u = rx * 0.5 + 0.5;
    let v = 0.5 - ry * 0.5;

    let mut col = tex.sample_uv(u, v);

    let groove = 0.92 + 0.08 * (r * 38.0).sin();
    // |cos(atan2(y, x) - 0.65)|^8 without trigonometry.
    let t = ((x * LIGHT_COS + y * LIGHT_SIN) / r).abs();
    let t2 = t * t;
    let t4 = t2 * t2;
    let spec = t4 * t4 * 0.18 * (1.0 - (r - 0.55).abs());
    for c in &mut col {
        *c = (*c * groove + spec).clamp(0.0, 1.0);
    }
    (col, 1.0)
}

const SPIN_CAMERA_Z: f32 = 3.35;
const SPIN_HALF_FACE: f32 = 0.94;
const SPIN_HALF_DEPTH: f32 = 0.065;

// Bound the perspective projection for every rotation angle, including the case's depth.
fn spin_projection_extent() -> f32 {
    let radius = SPIN_HALF_FACE.hypot(SPIN_HALF_DEPTH);
    radius * SPIN_CAMERA_Z / (SPIN_CAMERA_Z - radius)
}

fn sample_spin_3d(tex: &CoverTexture, x: f32, y: f32, spin: Spin) -> ([f32; 3], f32) {
    let cam_z = SPIN_CAMERA_Z;
    let half_xy = SPIN_HALF_FACE;
    let half_z = SPIN_HALF_DEPTH;

    let mut dx = x;
    let dy = y;
    let mut dz = -cam_z;
    let inv_len = 1.0 / (dx * dx + dy * dy + dz * dz).sqrt();
    dx *= inv_len;
    let dy = dy * inv_len;
    dz *= inv_len;

    let (c, s) = (spin.c, spin.s);
    let ox = cam_z * s;
    let oy = 0.0f32;
    let oz = cam_z * c;

    let rdx = dx * c + dz * s;
    let rdy = dy;
    let rdz = -dx * s + dz * c;

    let (tx0, tx1) = slab(ox, rdx, -half_xy, half_xy);
    let (ty0, ty1) = slab(oy, rdy, -half_xy, half_xy);
    let (tz0, tz1) = slab(oz, rdz, -half_z, half_z);

    let t_enter = tx0.max(ty0).max(tz0);
    let t_exit = tx1.min(ty1).min(tz1);
    if t_enter > t_exit || t_exit < 0.0 {
        return ([0.0; 3], 0.0);
    }

    let t = t_enter.max(0.0);
    let hx = ox + rdx * t;
    let hy = oy + rdy * t;
    let hz = oz + rdz * t;

    let eps = 0.004;
    if (hz - half_z).abs() < eps {
        let u = (hx / half_xy) * 0.5 + 0.5;
        let v = 0.5 - (hy / half_xy) * 0.5;
        let mut col = tex.sample_uv(u, v);
        let light = 0.35 + 0.72 * c.abs();
        for ch in &mut col {
            *ch = (*ch * light).min(1.0);
        }
        (col, 1.0)
    } else if (hz + half_z).abs() < eps {
        let u = 0.5 - (hx / half_xy) * 0.5;
        let v = 0.5 - (hy / half_xy) * 0.5;
        let mut col = tex.sample_uv(u, v);
        let light = 0.28 + 0.58 * c.abs();
        for ch in &mut col {
            *ch = (*ch * light * 0.85).min(1.0);
        }
        (col, 1.0)
    } else {
        let a = tex.accent;
        (
            [
                (a[0] * 0.85 + 0.25).min(1.0),
                (a[1] * 0.85 + 0.25).min(1.0),
                (a[2] * 0.85 + 0.25).min(1.0),
            ],
            1.0,
        )
    }
}

fn sample_static(tex: &CoverTexture, x: f32, y: f32) -> ([f32; 3], f32) {
    if x.abs() > 0.96 || y.abs() > 0.96 {
        return ([0.0; 3], 0.0);
    }
    let u = (x / 0.96) * 0.5 + 0.5;
    let v = 0.5 - (y / 0.96) * 0.5;
    (tex.sample_uv(u, v), 1.0)
}

#[inline]
fn slab(origin: f32, dir: f32, mn: f32, mx: f32) -> (f32, f32) {
    if dir.abs() < 1e-6 {
        if origin >= mn && origin <= mx {
            (f32::NEG_INFINITY, f32::INFINITY)
        } else {
            (f32::INFINITY, f32::NEG_INFINITY)
        }
    } else {
        let inv = 1.0 / dir;
        let t0 = (mn - origin) * inv;
        let t1 = (mx - origin) * inv;
        if t0 < t1 { (t0, t1) } else { (t1, t0) }
    }
}

fn sharpen_linear(src: &[[f32; 3]], w: usize, h: usize, amount: f32) -> Vec<[f32; 3]> {
    let mut out = src.to_vec();
    for y in 1..(h - 1) {
        for x in 1..(w - 1) {
            let c = src[y * w + x];
            let l = src[y * w + (x - 1)];
            let r = src[y * w + (x + 1)];
            let u = src[(y - 1) * w + x];
            let d = src[(y + 1) * w + x];
            let mut res = [0.0f32; 3];
            for ch in 0..3 {
                let avg = (l[ch] + r[ch] + u[ch] + d[ch]) * 0.25;
                res[ch] = (c[ch] + (c[ch] - avg) * amount).clamp(0.0, 1.0);
            }
            out[y * w + x] = res;
        }
    }
    out
}

fn extract_accents(colors: &[[f32; 3]], seed: TrackId) -> ([f32; 3], [f32; 3]) {
    if colors.is_empty() {
        let h = ((seed % 360) as f32) / 360.0;
        return (
            hsv_to_linear(h, 0.75, 0.85),
            hsv_to_linear((h + 0.35) % 1.0, 0.75, 0.8),
        );
    }
    let mut avg = [0.0f32; 3];
    for c in colors {
        avg[0] += c[0];
        avg[1] += c[1];
        avg[2] += c[2];
    }
    let n = colors.len() as f32;
    let c1 = boost_saturation([avg[0] / n, avg[1] / n, avg[2] / n], 1.35);

    let mut best = c1;
    let mut best_d = -1.0f32;
    let step = (colors.len() / 64).max(1);
    for c in colors.iter().step_by(step) {
        let d = (c[0] - c1[0]).powi(2) + (c[1] - c1[1]).powi(2) + (c[2] - c1[2]).powi(2);
        if d > best_d {
            best_d = d;
            best = *c;
        }
    }
    (c1, boost_saturation(best, 1.25))
}

#[inline]
fn srgb_to_linear(v: u8) -> f32 {
    let x = v as f32 / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_exact(v: f32) -> u8 {
    let x = v.clamp(0.0, 1.0);
    let s = if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

const CURVE_STEPS: usize = 1024;

/// `x^exp` on 0..=1 by linear interpolation in a table; the renderer calls these
/// several times per character cell per frame.
fn curve_table(exp: f32) -> Box<[f32; CURVE_STEPS + 1]> {
    let mut table = Box::new([0.0f32; CURVE_STEPS + 1]);
    for (index, value) in table.iter_mut().enumerate() {
        *value = (index as f32 / CURVE_STEPS as f32).powf(exp);
    }
    table
}

#[inline]
fn curve_lookup(table: &[f32; CURVE_STEPS + 1], x: f32) -> f32 {
    let pos = x.clamp(0.0, 1.0) * CURVE_STEPS as f32;
    let index = (pos as usize).min(CURVE_STEPS - 1);
    let frac = pos - index as f32;
    table[index] + (table[index + 1] - table[index]) * frac
}

static POW_054: std::sync::LazyLock<Box<[f32; CURVE_STEPS + 1]>> =
    std::sync::LazyLock::new(|| curve_table(0.54));
static POW_155: std::sync::LazyLock<Box<[f32; CURVE_STEPS + 1]>> =
    std::sync::LazyLock::new(|| curve_table(1.55));

#[inline]
fn pow_054(x: f32) -> f32 {
    curve_lookup(&POW_054, x)
}

#[inline]
fn pow_155(x: f32) -> f32 {
    curve_lookup(&POW_155, x)
}

/// Largest per-channel colour change (of 255) a cover cell may skip.
const COLOUR_HOLD: u8 = 8;

const SRGB_LUT_SIZE: usize = 1 << 14;

/// `powf` per channel per pixel per frame dominated the cover renderer;
/// a 16 K table is within one 8-bit step of the exact curve.
static SRGB_LUT: std::sync::LazyLock<Box<[u8; SRGB_LUT_SIZE]>> = std::sync::LazyLock::new(|| {
    let mut table = Box::new([0u8; SRGB_LUT_SIZE]);
    for (index, value) in table.iter_mut().enumerate() {
        *value = linear_to_srgb_exact(index as f32 / (SRGB_LUT_SIZE - 1) as f32);
    }
    table
});

#[inline]
fn linear_to_srgb_u8(v: f32) -> u8 {
    let index = (v.clamp(0.0, 1.0) * (SRGB_LUT_SIZE - 1) as f32 + 0.5) as usize;
    SRGB_LUT[index.min(SRGB_LUT_SIZE - 1)]
}

#[inline]
pub fn linear_to_rgb(c: [f32; 3]) -> Rgb {
    Rgb::new(
        linear_to_srgb_u8(c[0]),
        linear_to_srgb_u8(c[1]),
        linear_to_srgb_u8(c[2]),
    )
}

#[inline]
fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

#[inline]
fn boost_saturation(c: [f32; 3], factor: f32) -> [f32; 3] {
    let y = luma(c);
    [
        (y + (c[0] - y) * factor).clamp(0.0, 1.0),
        (y + (c[1] - y) * factor).clamp(0.0, 1.0),
        (y + (c[2] - y) * factor).clamp(0.0, 1.0),
    ]
}

fn hsv_to_linear(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h6 = (h.fract() + 1.0).fract() * 6.0;
    let c = v * s;
    let x = c * (1.0 - ((h6 % 2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h6 as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [(r + m).powf(2.2), (g + m).powf(2.2), (b + m).powf(2.2)]
}

#[inline]
fn smoothstep(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn cell_hash(x: u32, y: u32, seed: u64) -> u64 {
    let mut v = seed ^ ((x as u64) << 32) ^ (y as u64);
    v = v.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    v ^= v >> 31;
    v = v.wrapping_mul(0x94D0_49BB_1331_11EB);
    v ^ (v >> 31)
}

#[cfg(test)]
mod tests {
    #[test]
    fn glyph_search_matches_brute_force_distance() {
        let brute = |v: &[f32; 6]| {
            let mut best = (f32::INFINITY, '.');
            for g in SHAPE_GLYPHS {
                let d: f32 = (0..6).map(|k| (v[k] - g.w[k]).powi(2)).sum();
                if d < best.0 {
                    best = (d, g.ch);
                }
            }
            best
        };
        let dist = |v: &[f32; 6], ch: char| {
            let g = SHAPE_GLYPHS.iter().find(|g| g.ch == ch).unwrap();
            (0..6).map(|k| (v[k] - g.w[k]).powi(2)).sum::<f32>()
        };
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..200_000 {
            let mut v = [0.0f32; 6];
            for x in &mut v {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *x = (seed >> 40) as f32 / (1u64 << 24) as f32;
            }
            let (best, expected) = brute(&v);
            let got = match_shape_glyph(&v);
            // Equal unless two glyphs are within float rounding of each other.
            assert!(
                got == expected || (dist(&v, got) - best).abs() < 1e-5,
                "{v:?}"
            );
        }
    }

    #[test]
    fn disc_sampler_matches_the_trigonometric_formula() {
        let tex = CoverTexture::procedural(7);
        for angle in [0.0f32, 0.4, 1.3, 2.9, 5.1] {
            for iy in -20..=20 {
                for ix in -20..=20 {
                    let (x, y) = (ix as f32 / 20.0, iy as f32 / 20.0);
                    let (fast, cov) = sample_disc(&tex, x, y, Spin::new(angle));
                    let r = (x * x + y * y).sqrt();
                    if !(0.19..=0.96).contains(&r) {
                        continue;
                    }
                    let (ca, sa) = ((-angle).cos(), (-angle).sin());
                    let (rx, ry) = (x * ca - y * sa, x * sa + y * ca);
                    let mut col = tex.sample_uv(rx * 0.5 + 0.5, 0.5 - ry * 0.5);
                    let groove = 0.92 + 0.08 * (r * 38.0).sin();
                    let spec = ((y.atan2(x) - 0.65).cos().abs()).powf(8.0)
                        * 0.18
                        * (1.0 - (r - 0.55).abs());
                    for c in &mut col {
                        *c = (*c * groove + spec).clamp(0.0, 1.0);
                    }
                    assert_eq!(cov, 1.0);
                    for k in 0..3 {
                        assert!((fast[k] - col[k]).abs() < 1e-4, "{x},{y},{angle}");
                    }
                }
            }
        }
    }

    #[test]
    fn curve_tables_track_powf() {
        for step in 0..=10_000u32 {
            let x = step as f32 / 10_000.0;
            assert!((pow_155(x) - x.powf(1.55)).abs() < 2e-3, "{x}");
            // x^0.54 is steep near zero; only the very first table step deviates noticeably.
            let tolerance = if x < 1.0 / CURVE_STEPS as f32 {
                0.03
            } else {
                2e-3
            };
            assert!((pow_054(x) - x.powf(0.54)).abs() < tolerance, "{x}");
        }
    }

    #[test]
    fn srgb_table_matches_the_exact_curve_within_one_step() {
        for step in 0..=100_000u32 {
            let v = step as f32 / 100_000.0;
            let (fast, exact) = (linear_to_srgb_u8(v), linear_to_srgb_exact(v));
            assert!(fast.abs_diff(exact) <= 1, "{v}: {fast} vs {exact}");
        }
        for byte in 0..=255u8 {
            assert_eq!(linear_to_srgb_u8(srgb_to_linear(byte)), byte);
        }
    }

    #[test]
    fn sidecar_cover_is_found_next_to_cached_stream() {
        let dir = std::env::temp_dir().join(format!("mc-sidecar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("sc-1.m4a");
        let img = image::RgbImage::from_pixel(4, 4, image::Rgb([200, 10, 10]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        std::fs::write(cover_sidecar_path(&audio), &png).unwrap();
        assert_eq!(cover_sidecar_path(&audio), dir.join("sc-1.m4a.cover"));
        assert!(load_sidecar_picture(&audio).is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    use super::*;

    #[test]
    fn animated_cover_rasters_have_transparent_corners() {
        let texture = CoverTexture::procedural(7);
        for mode in [CoverMode::Disc, CoverMode::Spin3D] {
            for angle in [0.0, std::f32::consts::FRAC_PI_4] {
                let raster = texture.raster(96, 72, mode, angle);
                for (x, y) in [(0, 0), (95, 0), (0, 71), (95, 71)] {
                    assert_eq!(raster.get_pixel(x, y).0, [0; 4], "{mode:?} at {angle}");
                }
                assert_eq!(raster.get_pixel(48, 24).0[3], 255, "{mode:?} at {angle}");
            }
        }
    }

    #[test]
    fn renders_all_modes_and_angles_without_panic() {
        let mut renderer = CoverRenderer::new();
        for mode in [CoverMode::Disc, CoverMode::Spin3D, CoverMode::StaticGlow] {
            for deg in [0.0f32, 45.0, 89.0, 90.0, 91.0, 180.0] {
                renderer.angle = deg.to_radians();
                renderer.render(60, 24, mode, GlyphPalette::Ascii, 0.6, None);
                let non_empty = renderer.frame.cells.iter().filter(|c| c.ch != ' ').count();
                assert!(
                    non_empty > 10,
                    "Expected visible glyphs for {mode:?} at {deg} deg, got {non_empty}"
                );
            }
        }
    }
}
