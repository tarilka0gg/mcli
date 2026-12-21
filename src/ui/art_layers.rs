//! Images drawn under the cover's terminal text for the layered palettes, drawn by
//! the `underlay` library. The cover is sampled here, with the same geometry and
//! rotation as the text, so the two layers line up; underlay turns the samples into
//! half-size ASCII at the terminal's own pixel size.

use crate::core::art::{CellGeometry, CoverTexture, linear_to_rgb, sample_cells};
use crate::core::types::{ArtLayer, CoverMode};
use image::RgbaImage;
use underlay::{Options, Samples, Style};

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
    if let ArtLayer::Fine(percent) = req.layer {
        return fine(req, f32::from(percent) / 100.0);
    }
    let (per_x, per_y) = Samples::PER_CELL;
    let mut points = Vec::new();
    sample_cells(
        req.texture,
        req.cols,
        req.rows,
        per_x,
        per_y,
        req.mode,
        req.angle,
        0.95,
        CellGeometry::TEXT_ASPECT,
        &mut points,
    );
    let width = req.cols * per_x;
    let samples = Samples::from_fn(req.cols, req.rows, |x, y| {
        let (linear, coverage) = points[y * width + x];
        let rgb = linear_to_rgb(linear);
        (
            [f32::from(rgb.r), f32::from(rgb.g), f32::from(rgb.b)],
            coverage,
        )
    });
    let style = match req.layer {
        ArtLayer::Mini => Style::OverMini,
        ArtLayer::MiniAlone | ArtLayer::Fine(_) => Style::Mini,
    };
    let mut options = Options::new(req.cols as u16, req.rows as u16, req.cell);
    options.layer_rows = Some(req.keep_rows as u16);
    // the frame hands its buffers back to underlay's pool when dropped
    let mut frame = underlay::render_samples(&samples, style, &options);
    frame.layer.take().unwrap_or_else(|| RgbaImage::new(0, 0))
}

/// Mini ASCII on a grid `scale` times finer than the terminal's (like
/// ytcli's `z`): the cover is sampled at that grid and drawn with letters of
/// the smaller cell, into an image of the cover's own pixel size.
fn fine(req: &LayerRequest, scale: f32) -> RgbaImage {
    let (cw, ch) = (f32::from(req.cell.0), f32::from(req.cell.1));
    let fine_cell = (
        ((cw / scale).round() as u16).max(2),
        ((ch / scale).round() as u16).max(4),
    );
    // whole fine cells that fit the cover's pixels, so nothing is scaled
    let cols = ((req.cols as f32 * cw) / f32::from(fine_cell.0)).floor().max(1.0) as usize;
    let rows = ((req.rows as f32 * ch) / f32::from(fine_cell.1)).floor().max(1.0) as usize;
    let keep = if req.keep_rows >= req.rows {
        rows
    } else {
        ((req.keep_rows as f32 * ch) / f32::from(fine_cell.1)).floor() as usize
    };
    let (per_x, per_y) = Samples::PER_CELL;
    let mut points = Vec::new();
    // no text lies over it: its grid is the fine cells' own shape (2 x 5
    // pixels at a 12 x 27 cell, where 1:2 made the cover a quarter too tall)
    let aspect = f32::from(fine_cell.0) / f32::from(fine_cell.1);
    sample_cells(req.texture, cols, rows, per_x, per_y, req.mode, req.angle, 0.95, aspect, &mut points);
    let width = cols * per_x;
    let samples = Samples::from_fn(cols, rows, |x, y| {
        let (linear, coverage) = points[y * width + x];
        let rgb = linear_to_rgb(linear);
        ([f32::from(rgb.r), f32::from(rgb.g), f32::from(rgb.b)], coverage)
    });
    let mut options = Options::new(cols as u16, rows as u16, fine_cell);
    options.layer_rows = Some(keep as u16);
    options.max_layer_pixels = 8_000_000;
    let mut frame = underlay::render_samples(&samples, Style::Mini, &options);
    let drawn = frame.layer.take().unwrap_or_else(|| RgbaImage::new(0, 0));
    // the cover's own size: the terminal shows the layer pixel for pixel
    let mut image = RgbaImage::new(req.cols as u32 * u32::from(req.cell.0), req.keep_rows as u32 * u32::from(req.cell.1));
    let (ox, oy) = ((image.width().saturating_sub(drawn.width())) / 2, (image.height().saturating_sub(drawn.height())) / 2);
    image::imageops::overlay(&mut image, &drawn, i64::from(ox), if req.keep_rows >= req.rows { i64::from(oy) } else { 0 });
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_fill_the_cover_and_leave_the_corners_clear() {
        let texture = CoverTexture::procedural(7);
        for layer in [ArtLayer::Mini, ArtLayer::MiniAlone, ArtLayer::Fine(400), ArtLayer::Fine(500)] {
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
