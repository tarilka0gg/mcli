//! Images drawn under the cover's terminal text for the layered palettes:
//! half-size ASCII. Built at the terminal's own pixel size so
//! the terminal shows them without scaling, and transparent outside the cover.

use crate::core::art::{CoverTexture, linear_to_rgb, sample_cells};
use crate::core::types::{ArtLayer, CoverMode};
use image::{GrayImage, RgbaImage};
use std::sync::{LazyLock, Mutex};

/// Small glyphs, sorted by ink. The atlas holds them in this order, 48x96 each,
/// rendered once from JetBrains Mono Bold (SIL Open Font License 1.1).
const MINI_CHARS: usize = 12; // " .:ilcxoa08@"
const ATLAS_PNG: &[u8] = include_bytes!("../../assets/small-glyphs.png");
static ATLAS: LazyLock<GrayImage> = LazyLock::new(|| {
    image::load_from_memory(ATLAS_PNG)
        .expect("small glyph atlas")
        .to_luma8()
});
/// Glyph size and the atlas scaled to it.
type ScaledAtlas = ((u32, u32), Vec<GrayImage>);
/// The atlas scaled to the last glyph size asked for.
static SCALED: Mutex<Option<ScaledAtlas>> = Mutex::new(None);

pub struct LayerRequest<'a> {
    pub layer: ArtLayer,
    pub texture: &'a CoverTexture,
    pub cols: usize,
    pub rows: usize,
    /// Rows to draw from the top; the rest of the layout is cut off.
    pub keep_rows: usize,
    /// Terminal cell in pixels.
    pub cell: (u16, u16),
    pub mode: CoverMode,
    pub angle: f32,
}

pub fn build(req: &LayerRequest) -> RgbaImage {
    let (cw, ch) = (u32::from(req.cell.0), u32::from(req.cell.1));
    let mut image = RgbaImage::new(req.cols as u32 * cw, req.keep_rows as u32 * ch);
    match req.layer {
        ArtLayer::Mini => mini(req, &mut image, 1.3, 30.0),
        ArtLayer::MiniAlone => mini(req, &mut image, 1.4, 30.0),
    }
    image
}

fn srgb_luma(rgb: [u8; 3]) -> f32 {
    (0.2126 * f32::from(rgb[0]) + 0.7152 * f32::from(rgb[1]) + 0.0722 * f32::from(rgb[2])) / 255.0
}

/// 2x2 small glyphs per cell, picked by brightness.
fn mini(req: &LayerRequest, image: &mut RgbaImage, gain: f32, lift: f32) {
    let mut samples = Vec::new();
    sample_cells(
        req.texture,
        req.cols,
        req.rows,
        2,
        2,
        req.mode,
        req.angle,
        0.95,
        &mut samples,
    );
    let (cw, ch) = (u32::from(req.cell.0), u32::from(req.cell.1));
    let (glyph_w, glyph_h) = ((cw / 2).max(1), (ch / 2).max(1));
    let mut scaled = SCALED.lock().unwrap_or_else(|e| e.into_inner());
    if scaled
        .as_ref()
        .is_none_or(|(size, _)| *size != (glyph_w, glyph_h))
    {
        let cell = ATLAS.width() / MINI_CHARS as u32;
        let glyphs = (0..MINI_CHARS as u32)
            .map(|i| {
                let glyph = image::imageops::crop_imm(&*ATLAS, i * cell, 0, cell, ATLAS.height())
                    .to_image();
                image::imageops::resize(
                    &glyph,
                    glyph_w,
                    glyph_h,
                    image::imageops::FilterType::Triangle,
                )
            })
            .collect();
        *scaled = Some(((glyph_w, glyph_h), glyphs));
    }
    let glyphs = &scaled.as_ref().unwrap().1;
    let (gw, gh) = (req.cols * 2, req.keep_rows * 2);
    for y in 0..gh {
        for x in 0..gw {
            let (c, cov) = samples[y * gw + x];
            if cov <= 0.0 {
                continue;
            }
            let rgb = linear_to_rgb(c);
            let rgb = [rgb.r, rgb.g, rgb.b];
            let index = ((srgb_luma(rgb) * cov * MINI_CHARS as f32) as usize).min(MINI_CHARS - 1);
            if index == 0 {
                continue;
            }
            let col = rgb.map(|v| (f32::from(v) * gain + lift).min(255.0) as u8);
            let glyph = &glyphs[index];
            // glyph cells start at whole pixels inside the terminal cell
            let ox = (x as u32 / 2) * cw + (x as u32 % 2) * (cw / 2);
            let oy = (y as u32 / 2) * ch + (y as u32 % 2) * (ch / 2);
            for (gx, gy, a) in glyph.enumerate_pixels() {
                if a[0] > 0 {
                    let alpha = (f32::from(a[0]) * cov) as u8;
                    image.put_pixel(
                        ox + gx,
                        oy + gy,
                        image::Rgba([col[0], col[1], col[2], alpha]),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_fill_the_cover_and_leave_the_corners_clear() {
        let texture = CoverTexture::procedural(7);
        for layer in [ArtLayer::Mini, ArtLayer::MiniAlone] {
            let image = build(&LayerRequest {
                layer,
                texture: &texture,
                cols: 40,
                rows: 20,
                keep_rows: 20,
                cell: (10, 20),
                mode: CoverMode::StaticGlow,
                angle: 0.0,
            });
            assert_eq!(image.dimensions(), (400, 400));
            assert_eq!(image.get_pixel(0, 0)[3], 0, "{layer:?} corner");
            let drawn = image.pixels().filter(|p| p[3] > 0).count();
            assert!(drawn > 400 * 400 / 20, "{layer:?} drew only {drawn} pixels");
        }
    }

    #[test]
    fn a_cut_layer_keeps_the_full_layout() {
        let texture = CoverTexture::procedural(7);
        let req = |keep_rows| LayerRequest {
            layer: ArtLayer::Mini,
            texture: &texture,
            cols: 20,
            rows: 10,
            keep_rows,
            cell: (8, 16),
            mode: CoverMode::StaticGlow,
            angle: 0.0,
        };
        let (full, cut) = (build(&req(10)), build(&req(9)));
        assert_eq!(cut.dimensions(), (160, 144));
        for (x, y, p) in cut.enumerate_pixels() {
            assert_eq!(p, full.get_pixel(x, y));
        }
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    use base64::Engine as _;
    use std::time::Instant;

    /// cargo test --release layer_frame_cost -- --ignored --nocapture
    #[test]
    #[ignore]
    fn layer_frame_cost() {
        let texture = CoverTexture::procedural(7);
        for (cols, rows, cell) in [
            (46usize, 23usize, (20u16, 40u16)),
            (60, 30, (20, 40)),
            (46, 23, (10, 20)),
        ] {
            for layer in [ArtLayer::Mini, ArtLayer::MiniAlone] {
                let n = 40;
                let (mut t_build, mut t_zip, mut t_b64, mut bytes) = (0.0, 0.0, 0.0, 0);
                for i in 0..n {
                    let t = Instant::now();
                    let image = build(&LayerRequest {
                        layer,
                        texture: &texture,
                        cols,
                        rows,
                        keep_rows: rows,
                        cell,
                        mode: CoverMode::Disc,
                        angle: i as f32 * 0.05,
                    });
                    let t1 = Instant::now();
                    let packed = miniz_oxide::deflate::compress_to_vec_zlib(image.as_raw(), 1);
                    let t2 = Instant::now();
                    let text = base64::engine::general_purpose::STANDARD.encode(&packed);
                    let t3 = Instant::now();
                    t_build += (t1 - t).as_secs_f64();
                    t_zip += (t2 - t1).as_secs_f64();
                    t_b64 += (t3 - t2).as_secs_f64();
                    bytes += text.len();
                }
                let ms = |v: f64| v * 1000.0 / n as f64;
                println!(
                    "{layer:?} {cols}x{rows} cell {cell:?}: build {:.2} ms, zlib {:.2} ms, base64 {:.2} ms, {} KB/frame",
                    ms(t_build),
                    ms(t_zip),
                    ms(t_b64),
                    bytes / n / 1024
                );
            }
        }
    }
}
