use crate::app::App;
use crate::core::art::Rgb;
use crate::core::lyrics::{BREAK, LyricLine, LyricsState};
use crate::core::types::{
    CoverMode, GlyphPalette, PlayerView, TransportState, VisualizerMode, format_time_ms,
};
use crate::ui::art_widget::lerp_rgb;
use crate::ui::cover_pane;
use crate::ui::hitboxes::HitAction;
use crate::ui::icons::{ControlIcons, cells, fit_cells};
use crate::ui::player_pane::{aux_controls_width, draw_aux_controls};
use crate::ui::terminal_graphics::{PlacementRequest, RasterSource, Surface};
use image::{Rgba, RgbaImage};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use std::sync::{Arc, OnceLock};
use unicode_segmentation::UnicodeSegmentation;

const HAND_LEFT: &[u8] = include_bytes!("../../assets/hand_left.png");
const HAND_RIGHT: &[u8] = include_bytes!("../../assets/hand_right.png");
static LEFT_IMAGE: OnceLock<Arc<RgbaImage>> = OnceLock::new();
static RIGHT_IMAGE: OnceLock<Arc<RgbaImage>> = OnceLock::new();

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let buttons = cover_pane::mode_buttons(app, format!("Tab:{}", app.view_mode.label()));
    let modes_height = cover_pane::mode_bar_height(&buttons, area.width);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(modes_height), // Zen mode bar
            Constraint::Min(8),               // Main Zen body
            Constraint::Length(1),            // Spacer
            Constraint::Length(1),            // Compact now-playing + clickable progress bar
        ])
        .split(area);

    cover_pane::draw_mode_bar(frame, app, chunks[0], &buttons);

    match app.view_mode {
        PlayerView::CoverLyrics => draw_cover_and_lyrics(frame, app, chunks[1]),
        PlayerView::SideLyrics => draw_side_lyrics(frame, app, chunks[1]),
        PlayerView::CoverOnly => draw_centered_cover(frame, app, chunks[1]),
        PlayerView::Split => return,
    }

    draw_zen_transport(frame, app, chunks[3]);
}

fn draw_cover_and_lyrics(frame: &mut Frame, app: &mut App, area: Rect) {
    // a fifth of a high window, an odd number for a line in the middle
    let lyric_h = match area.height {
        ..24 => 3,
        height => (height / 5 | 1).clamp(5, 21),
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(6),
            Constraint::Length(1),
            Constraint::Length(lyric_h),
        ])
        .split(area);

    draw_centered_cover(frame, app, chunks[0]);
    draw_karaoke_block(frame, app, chunks[2], lyric_h as usize);
}

fn draw_centered_cover(frame: &mut Frame, app: &mut App, area: Rect) {
    let mut layout = cover_pane::layout_for(app, area);
    if !app.zen_hands || !app.view_mode.is_centered_zen() || layout.cover.is_empty() {
        cover_pane::draw_layout(frame, app, layout);
        return;
    }

    let native = app.graphics.enabled();
    let (cell_w, cell_h) = if native {
        app.graphics.caps().cell_size().unwrap_or((1, 2))
    } else {
        (1, 2)
    };
    let aspect = f32::from(cell_w) / f32::from(cell_h);
    let padding = layout.side_padding() + 2;
    let mut cover = layout.cover;
    if layout.perimeter.is_none() {
        // The cover is already square inside a full-width canvas. Keep only the
        // center of that canvas so the native raster can't cover the hands.
        // Leave extra space in the canvas for the text-mode Disc's orbit rays.
        let width = ((f32::from(cover.height) / aspect).ceil() as u16)
            .saturating_add(
                if !native
                    && app.config.cover_mode == CoverMode::Disc
                    && app.config.visualizer_mode == VisualizerMode::Perimeter
                {
                    (f32::from(cover.height) * 0.06 / aspect).ceil() as u16
                } else {
                    0
                },
            )
            .min(cover.width);
        cover.x += (cover.width - width) / 2;
        cover.width = width;
    }
    let left = cover
        .left()
        .saturating_sub(area.left())
        .saturating_sub(padding);
    let right = area
        .right()
        .saturating_sub(cover.right())
        .saturating_sub(padding);
    if left.min(right) < 8 {
        cover_pane::draw_layout(frame, app, layout);
        return;
    }
    layout.cover = cover;
    cover_pane::draw_layout(frame, app, layout);
    if app.has_modal() {
        return;
    }

    for (surface, slot, bytes, available, texture_key) in [
        (Surface::HandLeft, &LEFT_IMAGE, HAND_LEFT, left, 1),
        (Surface::HandRight, &RIGHT_IMAGE, HAND_RIGHT, right, 2),
    ] {
        let image = slot.get_or_init(|| {
            Arc::new(
                image::load_from_memory(bytes)
                    .expect("embedded Zen hand PNG")
                    .into_rgba8(),
            )
        });
        let rows_per_column = aspect * image.height() as f32 / image.width() as f32;
        let width = available.min((f32::from(cover.height) / rows_per_column).floor() as u16);
        if width < 8 {
            continue;
        }
        let height = (f32::from(width) * rows_per_column).round().max(1.0) as u16;
        let x = if surface == Surface::HandLeft {
            area.x
        } else {
            area.right() - width
        };
        let rect = Rect::new(x, cover.y + (cover.height - height) / 2, width, height);
        let layer = app.cover_layer();
        let ready = native
            && app.graphics.request(PlacementRequest {
                surface,
                rect,
                mode: CoverMode::StaticGlow,
                angle: 0.0,
                texture_key,
                source: RasterSource::Thumbnail(Arc::clone(image)),
                layer,
            });
        // Only this style has letters of the terminal over its layer.
        if !ready || app.cover_palette() == GlyphPalette::AsciiMini {
            draw_hand(
                frame.buffer_mut(),
                rect,
                image,
                !matches!(
                    app.requested_palette(),
                    GlyphPalette::HalfBlock | GlyphPalette::Pixel
                ),
            );
        }
    }
}

fn draw_hand(buffer: &mut Buffer, rect: Rect, image: &RgbaImage, ascii: bool) {
    let rows = u32::from(rect.height) * 2;
    let columns = u32::from(rect.width);
    let sample = |x: u16, row: u32| {
        *image.get_pixel(
            (2 * u32::from(x) + 1) * image.width() / (2 * columns),
            (2 * row + 1) * image.height() / (2 * rows),
        )
    };
    let color = |Rgba([r, g, b, _])| Color::Rgb(r, g, b);
    for y in 0..rect.height {
        for x in 0..rect.width {
            let top = sample(x, u32::from(y) * 2);
            let bottom = sample(x, u32::from(y) * 2 + 1);
            let top_visible = top[3] >= 32;
            let bottom_visible = bottom[3] >= 32;
            if !top_visible && !bottom_visible {
                continue;
            }
            let cell = &mut buffer[(rect.x + x, rect.y + y)];
            if ascii {
                let pixel = if top[3] >= bottom[3] { top } else { bottom };
                let [r, g, b, _] = pixel.0.map(u32::from);
                let shades = b".:-=+*#%@";
                let shade = (r * 54 + g * 183 + b * 19) as usize * (shades.len() - 1) / (255 * 256);
                cell.set_char(char::from(shades[shade]))
                    .set_fg(color(pixel));
            } else if top_visible {
                cell.set_char('▀').set_fg(color(top));
                if bottom_visible {
                    cell.set_bg(color(bottom));
                }
            } else {
                cell.set_char('▄').set_fg(color(bottom));
            }
        }
    }
}

#[cfg(test)]
mod hands_tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::ui::input::handle_event;
    use crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::{Terminal, backend::TestBackend};

    fn press(app: &mut App, ch: char) {
        handle_event(
            app,
            Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
        );
    }

    fn draw(terminal: &mut Terminal<TestBackend>, app: &mut App) -> Buffer {
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    #[test]
    fn hands_button_and_both_keyboard_layouts_work_only_in_centered_zen() {
        let (mut app, _, _) = App::for_test(AppConfig::default());
        let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
        app.config.cover_mode = CoverMode::StaticGlow;
        app.config.visualizer_mode = VisualizerMode::Off;
        for palette in [
            GlyphPalette::Ascii,
            GlyphPalette::HalfBlock,
            GlyphPalette::Pixel,
        ] {
            app.config.glyph_palette = palette;
            for view in [PlayerView::CoverLyrics, PlayerView::CoverOnly] {
                app.view_mode = view;
                let off = draw(&mut terminal, &mut app);
                let button = app
                    .hitboxes
                    .target(&HitAction::ToggleZenHands)
                    .unwrap()
                    .rect;
                let label: String = (button.left()..button.right())
                    .map(|x| off[(x, button.y)].symbol())
                    .collect();
                assert_eq!(label, "h:hands");
                handle_event(
                    &mut app,
                    Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: button.x,
                        row: button.y,
                        modifiers: KeyModifiers::NONE,
                    }),
                );
                assert!(app.zen_hands && app.config.zen_hands);
                let on = draw(&mut terminal, &mut app);
                assert_ne!(on[(button.x, button.y)].fg, off[(button.x, button.y)].fg);
                let side_drawn = |buffer: &Buffer, columns: std::ops::Range<u16>| {
                    columns
                        .into_iter()
                        .any(|x| (4..22).any(|y| buffer[(x, y)].symbol() != " "))
                };
                for columns in [0..20, 100..120] {
                    assert!(!side_drawn(&off, columns.clone()));
                    assert!(side_drawn(&on, columns));
                }

                app.show_help = true;
                press(&mut app, 'h');
                let modal = draw(&mut terminal, &mut app);
                assert!(app.zen_hands);
                assert!(app.hitboxes.target(&HitAction::ToggleZenHands).is_none());
                assert!(!side_drawn(&modal, 0..20));
                assert!(!side_drawn(&modal, 100..120));
                app.show_help = false;
                for key in ['h', 'р', 'H', 'Р'] {
                    let old = app.zen_hands;
                    press(&mut app, key);
                    assert_eq!(app.zen_hands, !old, "{view:?} {key}");
                }
                press(&mut app, 'h');
                assert!(!app.zen_hands && !app.config.zen_hands);
                assert_eq!(draw(&mut terminal, &mut app), off);
            }
        }

        app.view_mode = PlayerView::CoverOnly;
        press(&mut app, 'h');
        for view in [PlayerView::Split, PlayerView::SideLyrics] {
            app.view_mode = view;
            let on = draw(&mut terminal, &mut app);
            assert!(app.hitboxes.target(&HitAction::ToggleZenHands).is_none());
            for key in ['h', 'р', 'H', 'Р'] {
                press(&mut app, key);
                assert!(app.zen_hands);
            }
            app.zen_hands = false;
            assert_eq!(draw(&mut terminal, &mut app), on);
            app.zen_hands = true;
        }
    }

    #[test]
    fn narrow_zen_with_hands_enabled_keeps_the_cover_layout() {
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.view_mode = PlayerView::CoverOnly;
        app.config.visualizer_mode = VisualizerMode::Off;
        let mut terminal = Terminal::new(TestBackend::new(46, 28)).unwrap();
        let unadorned = draw(&mut terminal, &mut app);
        app.toggle_zen_hands();
        let with_hands = draw(&mut terminal, &mut app);
        for y in 4..23 {
            for x in 0..46 {
                assert_eq!(with_hands[(x, y)], unadorned[(x, y)]);
            }
        }
    }
}

/// Where the side view puts the cover, the line beside it, and the lyrics.
struct SideAreas {
    cover: Option<Rect>,
    divider: Option<Rect>,
    lyrics: Rect,
}

/// Side by side in a wide window, the cover on top in a narrow or upright one,
/// and the lyrics alone where both would be too small.
fn side_areas(area: Rect) -> SideAreas {
    let Rect { width, height, .. } = area;
    // cells are about twice as high as wide
    if width >= 70 && u32::from(width) * 2 >= u32::from(height) * 3 {
        let cols = Layout::horizontal([
            Constraint::Length(2),
            Constraint::Percentage(46),
            Constraint::Length(3),
            Constraint::Min(20),
            Constraint::Length(2),
        ])
        .split(area);
        return SideAreas {
            cover: Some(cols[1]),
            divider: Some(cols[2]),
            lyrics: cols[3],
        };
    }
    let margin = u16::from(width > 24);
    let inner = Rect::new(area.x + margin, area.y, width - 2 * margin, height);
    // no more than a square cover can use
    let cover_h = (height / 2).min(width / 2);
    if cover_h < 8 {
        return SideAreas {
            cover: None,
            divider: None,
            lyrics: inner,
        };
    }
    let rows = Layout::vertical([
        Constraint::Length(cover_h),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(inner);
    SideAreas {
        cover: Some(rows[0]),
        divider: None,
        lyrics: rows[2],
    }
}

/// Side lyrics mode: the cover, and the lyrics around the active line.
fn draw_side_lyrics(frame: &mut Frame, app: &mut App, area: Rect) {
    let areas = side_areas(area);
    if let Some(cover) = areas.cover {
        cover_pane::draw(frame, app, cover);
    }
    if let Some(divider) = areas.divider {
        let line = Span::styled(" │ ", Style::default().fg(Color::Rgb(42, 46, 56)));
        let rows = vec![Line::from(line); usize::from(divider.height)];
        frame.render_widget(Paragraph::new(rows), divider);
    }
    draw_side_focused_lyrics(frame, app, areas.lyrics);
}

fn draw_karaoke_block(frame: &mut Frame, app: &App, area: Rect, max_lines: usize) {
    let dim_near = Style::default().fg(Color::Rgb(110, 118, 134));
    let dim_far = Style::default().fg(Color::Rgb(68, 74, 88));

    let out_lines: Vec<Line<'static>> = match &app.lyrics {
        LyricsState::Idle => vec![],
        LyricsState::Loading => vec![Line::from(Span::styled(
            "searching for lyrics...",
            dim_near,
        ))],
        LyricsState::Instrumental => vec![Line::from(Span::styled("♪ instrumental", dim_near))],
        LyricsState::Unavailable => vec![Line::from(Span::styled("lyrics not found", dim_far))],
        LyricsState::Synced { lines, .. } => {
            draw_synced(frame, app, area, lines);
            return;
        }
        LyricsState::Plain { lines, .. } => {
            let start = app.lyrics_scroll.min(lines.len().saturating_sub(1));
            lines
                .iter()
                .skip(start)
                .take(max_lines)
                .map(|l| Line::from(Span::styled(l.clone(), dim_near)))
                .collect()
        }
    };

    frame.render_widget(
        Paragraph::new(out_lines)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true }),
        area,
    );
}

/// Lyrics shown above and below the active line.
const CONTEXT_LINES: f32 = 10.0;
/// Lines further out than this start to fade; the outermost is half gone.
const CLEAR_LINES: f32 = 7.0;
const CONTEXT_RGB: Rgb = Rgb::new(88, 95, 110);
const UPCOMING_RGB: Rgb = Rgb::new(128, 136, 152);
const SUNG_RGB: Rgb = Rgb::new(255, 255, 255);
/// Lyrics are shown this much early: lighting up takes time, and reading
/// along feels late otherwise.
const LEAD_MS: u64 = 150;
/// The lines start to move a little before the next one lights up.
const SCROLL_LEAD_MS: u64 = 100;
const SCROLL_MS: u64 = 480;
/// A line lights up, and the one before goes out, within this time.
const LIGHT_MS: u64 = 280;
/// Softness of the light that runs through the active line, and how far
/// behind it the accent color cools down, in cells.
const GLOW_FRONT: f32 = 5.0;
const GLOW_TAIL: f32 = 14.0;
/// A long pause after a line does not slow its light down.
const LONGEST_LINE_MS: u64 = 7500;
/// How long the note of a pause takes to light up and dim again.
const BREATH_MS: u64 = 2400;

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Lyrics around the active line, over the whole height of the side pane.
fn draw_side_focused_lyrics(frame: &mut Frame, app: &App, area: Rect) {
    let near = Color::Rgb(105, 114, 130);
    let far = Color::Rgb(70, 76, 90);
    let (text, color) = match &app.lyrics {
        LyricsState::Idle => ("pick a track", far),
        LyricsState::Loading => ("searching for lyrics...", near),
        LyricsState::Instrumental => ("♪ instrumental", near),
        LyricsState::Unavailable => ("lyrics not found", far),
        LyricsState::Synced { lines, .. } => return draw_synced(frame, app, area, lines),
        LyricsState::Plain { lines, .. } => {
            let at = app.lyrics_scroll.min(lines.len().saturating_sub(1));
            let texts: Vec<_> = lines.iter().map(String::as_str).collect();
            let look = |line, _, _, context| {
                if line == at {
                    (Rgb::new(255, 255, 255), true)
                } else {
                    (context, false)
                }
            };
            let behind = background(app);
            return draw_lines(frame.buffer_mut(), area, &texts, at as f32, behind, look);
        }
    };
    let middle = Rect::new(
        area.x,
        area.y + area.height / 2,
        area.width,
        area.height.min(1),
    );
    let line = Line::from(Span::styled(text, Style::default().fg(color)));
    frame.render_widget(Paragraph::new(line).alignment(Alignment::Center), middle);
}

fn background(app: &App) -> Rgb {
    let [r, g, b] = app.graphics.caps().background();
    Rgb::new(r, g, b)
}

/// Where the view is centered, in lines. Follows from the position alone, so
/// pausing holds the movement and seeking needs no care.
fn lyric_focus(lines: &[LyricLine], pos_ms: u64) -> f32 {
    let ahead = pos_ms + SCROLL_LEAD_MS;
    let to = lines.partition_point(|line| line.time_ms <= ahead);
    let Some(from) = to.checked_sub(2) else {
        return 0.0;
    };
    let start = lines[to - 1].time_ms;
    // quick lines: arrive before the next one leaves
    let gap = lines.get(to).map_or(SCROLL_MS, |next| next.time_ms - start);
    let time = SCROLL_MS.min(gap).max(1);
    from as f32 + smooth((ahead - start) as f32 / time as f32)
}

fn draw_synced(frame: &mut Frame, app: &App, area: Rect, lines: &[LyricLine]) {
    let pos_ms = app.snapshot.position_ms + LEAD_MS;
    let active = app.lyrics.active_synced_index(pos_ms);
    let (lit, sung) = active.map_or((0.0, 0.0), |at| {
        let start = lines[at].time_ms;
        let end = lines
            .get(at + 1)
            .map(|next| next.time_ms)
            .or(app.snapshot.duration_ms)
            .unwrap_or(start + 3500);
        // singers are done, and take a breath, before the next line starts
        let length = (end.saturating_sub(start) * 17 / 20).clamp(300, LONGEST_LINE_MS);
        let since = (pos_ms - start) as f32;
        (
            smooth(since / LIGHT_MS as f32),
            (since / length as f32).min(1.0),
        )
    });
    let (accent, _) = app.cover.accent_rgb();
    let accent = Rgb::new(accent.r.max(135), accent.g.max(135), accent.b.max(135));
    let texts: Vec<_> = lines
        .iter()
        .map(|line| match line.text.trim() {
            "" => BREAK,
            text => text,
        })
        .collect();
    // runs in from before the first letter and has passed the last one at the end
    let swept = |sung: f32, cell: f32, cells: f32| {
        let light = sung * (cells + GLOW_FRONT) - cell;
        let color = lerp_rgb(UPCOMING_RGB, accent, smooth(light / GLOW_FRONT));
        lerp_rgb(color, SUNG_RGB, smooth((light - GLOW_FRONT) / GLOW_TAIL))
    };
    // nothing to follow in a pause: the note breathes
    let breath = (pos_ms % BREATH_MS) as f32 / BREATH_MS as f32;
    let glow = 0.5 - 0.5 * (breath * std::f32::consts::TAU).cos();
    let breathing = lerp_rgb(CONTEXT_RGB, accent, glow);
    let look = |line: usize, cell: f32, cells: f32, context| {
        let color = |sung| {
            if texts[line] == BREAK {
                breathing
            } else {
                swept(sung, cell, cells)
            }
        };
        if active == Some(line) {
            (lerp_rgb(context, color(sung), lit), true)
        } else if active == Some(line + 1) {
            // goes out from the colors it ended with
            (lerp_rgb(color(1.0), context, lit), lit < 0.5)
        } else {
            (context, false)
        }
    };
    let focus = lyric_focus(lines, pos_ms);
    draw_lines(
        frame.buffer_mut(),
        area,
        &texts,
        focus,
        background(app),
        look,
    );
}

/// Draws lines so that `focus` (a line's index, or a place between two) is in
/// the middle, fading out towards both ends. `look` gives a letter's color and
/// weight from its line, its cell within the line, the line's length and the
/// color it has if nothing is special about it.
fn draw_lines(
    buffer: &mut Buffer,
    area: Rect,
    texts: &[&str],
    focus: f32,
    behind: Rgb,
    look: impl Fn(usize, f32, f32, Rgb) -> (Rgb, bool),
) {
    if area.is_empty() || texts.is_empty() {
        return;
    }
    // all lines first, then up to two blank rows between them
    let gaps = 2 * CONTEXT_LINES as usize;
    let spacing = (usize::from(area.height).saturating_sub(gaps + 1) / gaps).min(2);
    let focus = focus.clamp(0.0, (texts.len() - 1) as f32);
    let reach = CONTEXT_LINES as usize + 1;
    let first = (focus as usize).saturating_sub(reach);
    let last = (focus as usize + 1 + reach).min(texts.len() - 1);

    let mut lines = Vec::with_capacity(last - first + 1);
    let mut top = 0;
    for text in &texts[first..=last] {
        let rows = wrap_words(text, area.width);
        let height = rows.len();
        lines.push((top, rows));
        top += height + spacing;
    }
    let middle = |line: usize| {
        let (top, rows) = &lines[line.min(last) - first];
        *top as f32 + rows.len() as f32 / 2.0
    };
    let (from, to) = (middle(focus as usize), middle(focus as usize + 1));
    let camera = from + (to - from) * focus.fract();
    let origin = (f32::from(area.height) / 2.0 - camera).round() as i32;

    for (line, (top, rows)) in (first..).zip(&lines) {
        let distance = (line as f32 - focus).abs();
        let far = CONTEXT_LINES - CLEAR_LINES;
        let by_line = if distance <= CONTEXT_LINES {
            1.0 - 0.5 * ((distance - CLEAR_LINES) / far).max(0.0)
        } else {
            // the next one to come in, or the last to leave
            0.5 * (1.0 - (distance - CONTEXT_LINES)).max(0.0)
        };
        if by_line <= 0.0 {
            continue;
        }
        let length: u16 = rows.iter().map(|row| cells(row)).sum();
        let mut cell = 0;
        for (row, text) in (origin + *top as i32..).zip(rows) {
            let width = cells(text);
            if !(0..i32::from(area.height)).contains(&row) {
                cell += width;
                continue;
            }
            // in a low window the lines fade where it ends
            let margin = row.min(i32::from(area.height) - 1 - row) as f32;
            let by_edge = (0.5 + margin / (6 * (1 + spacing)) as f32).min(1.0);
            // but the nearest ones stay readable
            let strength = by_line.min(by_edge).max(2.0 - distance).min(1.0);
            let context = lerp_rgb(behind, CONTEXT_RGB, strength);
            let mut x = area.x + area.width.saturating_sub(width) / 2;
            for letter in text.graphemes(true) {
                let (Rgb { r, g, b }, bold) =
                    look(line, f32::from(cell), f32::from(length), context);
                let mut style = Style::default().fg(Color::Rgb(r, g, b));
                if bold {
                    style = style.add_modifier(Modifier::BOLD);
                }
                let room = usize::from(area.right().saturating_sub(x));
                buffer.set_stringn(x, area.y + row as u16, letter, room, style);
                x += cells(letter);
                cell += cells(letter);
            }
        }
    }
}

/// Breaks a text into rows of at most `width` cells; always at least one row.
fn wrap_words(text: &str, width: u16) -> Vec<String> {
    let mut rows = vec![String::new()];
    for word in text.split_whitespace() {
        let mut rest = word;
        while !rest.is_empty() {
            let row = rows.last_mut().expect("there is a row");
            let used = cells(row);
            let gap = u16::from(used > 0);
            if used > 0 && used + gap + cells(rest) > width {
                rows.push(String::new());
                continue;
            }
            // a word longer than a row (languages without spaces) is cut
            let part = match fit_cells(rest, width) {
                "" => rest,
                part => part,
            };
            if gap > 0 {
                row.push(' ');
            }
            row.push_str(part);
            rest = &rest[part.len()..];
        }
    }
    rows
}

#[cfg(test)]
mod side_lyrics_tests {
    use super::*;
    use crate::config::AppConfig;
    use ratatui::{Terminal, backend::TestBackend};

    const STEP: u64 = 4000;

    fn render(texts: &[String], pos_ms: u64, width: u16, height: u16) -> Buffer {
        let (mut app, _, _) = App::for_test(AppConfig::default());
        let lines = texts.iter().zip(0..).map(|(text, index)| LyricLine {
            time_ms: index * STEP,
            text: text.clone(),
        });
        app.lyrics = LyricsState::Synced {
            lines: lines.collect(),
            source: "test".into(),
        };
        app.snapshot.position_ms = pos_ms;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw_side_focused_lyrics(frame, &app, frame.area()))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    /// Each row with text: where it is, the text, and its first letter's brightness.
    fn rows(buffer: &Buffer) -> Vec<(usize, String, u8)> {
        let width = usize::from(buffer.area.width);
        let rows = buffer.content().chunks(width).enumerate();
        rows.filter_map(|(y, row)| {
            let text: String = row.iter().map(|cell| cell.symbol()).collect();
            let first = row.iter().find(|cell| cell.symbol() != " ")?;
            let Color::Rgb(_, green, _) = first.fg else {
                panic!("a color of its own")
            };
            Some((y, text.trim().to_owned(), green))
        })
        .collect()
    }

    fn numbered() -> Vec<String> {
        (0..50).map(|n| format!("line{n}")).collect()
    }

    #[test]
    fn ten_lines_show_on_both_sides_and_the_outer_ones_fade() {
        for height in [80, 50, 30] {
            let rows = rows(&render(&numbered(), 20 * STEP + 2000, 60, height));
            let texts: Vec<_> = rows.iter().map(|(_, text, _)| text.clone()).collect();
            assert_eq!(texts, numbered()[10..=30], "{height} rows");
            assert_eq!(rows[10].0, usize::from(height) / 2);
            let spacing = rows[11].0 - rows[10].0 - 1;
            assert_eq!(
                spacing,
                [2, 1, 0][[80, 50, 30].iter().position(|h| *h == height).unwrap()]
            );
            let light = |index: usize| rows[index].2;
            assert_eq!([light(9), light(11)], [CONTEXT_RGB.g; 2]);
            assert!(light(0) < light(1) && light(1) < light(2) && light(2) < light(3));
            assert!(light(20) < light(19) && light(19) < light(18) && light(18) < light(17));
        }
        // at the start there is nothing above, and it does not fade early
        let rows = rows(&render(&numbered(), STEP + 2000, 60, 80));
        assert_eq!((rows.len(), rows[0].2), (12, CONTEXT_RGB.g));
    }

    #[test]
    fn the_lines_glide_and_never_jump_or_flash() {
        let texts = numbered();
        let mut focus = 0.0;
        let mut before: Option<Buffer> = None;
        // one frame every 33 ms over a whole change of lines
        for pos in (20 * STEP - 600..21 * STEP - 300).step_by(33) {
            let lines: Vec<_> = texts
                .iter()
                .zip(0..)
                .map(|(text, index)| LyricLine {
                    time_ms: index * STEP,
                    text: text.clone(),
                })
                .collect();
            let now = lyric_focus(&lines, pos);
            assert!(
                now >= focus && (focus == 0.0 || now - focus < 0.12),
                "{focus} {now}"
            );
            focus = now;
            let buffer = render(&texts, pos, 40, 80);
            if let Some(before) = &before {
                let (old, new) = (rows(before), rows(&buffer));
                for (y, text, light) in &new {
                    if let Some((old_y, _, old_light)) = old.iter().find(|row| row.1 == *text) {
                        assert!(old_y - y <= 1, "{text} moved from {old_y} to {y}");
                        assert!(old_light.abs_diff(*light) < 40, "{text} at {pos}");
                    }
                }
            }
            before = Some(buffer);
        }
        assert_eq!(focus, 20.0);
    }

    #[test]
    fn the_light_runs_through_the_line_letter_by_letter() {
        let texts = ["a".repeat(40)];
        let lights = |pos| {
            let buffer = render(&texts, pos, 40, 9);
            let letter = |x| buffer[(x, 4)].fg;
            [letter(0), letter(20), letter(39)]
        };
        let upcoming = Color::Rgb(UPCOMING_RGB.r, UPCOMING_RGB.g, UPCOMING_RGB.b);
        let sung = Color::Rgb(SUNG_RGB.r, SUNG_RGB.g, SUNG_RGB.b);
        assert_eq!(lights(300)[1..], [upcoming; 2]);
        let middle = lights(2300);
        assert_eq!((middle[0], middle[2]), (sung, upcoming));
        assert!(middle[1] != sung && middle[1] != upcoming);
        assert!(lights(3500)[2] != upcoming);
    }

    #[test]
    fn the_side_view_fits_the_shape_of_the_window() {
        let areas = |width, height| side_areas(Rect::new(0, 0, width, height));
        let wide = areas(200, 50);
        assert!(wide.divider.is_some() && wide.lyrics.x > wide.cover.unwrap().right());
        for (width, height) in [(60, 40), (90, 80)] {
            let upright = areas(width, height);
            let cover = upright.cover.unwrap();
            assert!(upright.lyrics.y > cover.bottom() && upright.lyrics.height >= 15);
            assert!(upright.lyrics.width + 2 >= width);
        }
        let tiny = areas(40, 12);
        assert!(tiny.cover.is_none() && tiny.lyrics.height == 12);

        // the whole program, with the active line always on the screen
        let (mut app, _, _) = App::for_test(AppConfig::default());
        let lines = (0..50).map(|n| LyricLine {
            time_ms: n * STEP,
            text: format!("line{n}"),
        });
        app.lyrics = LyricsState::Synced {
            lines: lines.collect(),
            source: "test".into(),
        };
        app.snapshot.position_ms = 20 * STEP + 2000;
        for view in [PlayerView::SideLyrics, PlayerView::CoverLyrics] {
            app.view_mode = view;
            for (width, height) in [
                (365, 101),
                (120, 32),
                (80, 24),
                (60, 50),
                (90, 90),
                (40, 16),
            ] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
                let cells = terminal.backend().buffer().content();
                let text: String = cells.iter().map(|cell| cell.symbol()).collect();
                assert!(text.contains("line20"), "{view:?} {width}x{height}");
            }
            for width in 1..90 {
                for height in [1, 5, 9, 14, 20, 45] {
                    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                    terminal
                        .draw(|frame| crate::ui::draw(frame, &mut app))
                        .unwrap();
                }
            }
        }
    }

    #[test]
    fn small_windows_and_long_lines_keep_the_active_line() {
        let long: Vec<_> = (0..30)
            .map(|n| format!("some words of line{n} ไม่มีช่องว่างเลย漢字"))
            .collect();
        for height in 1..30 {
            for width in [1, 7, 20] {
                for pos in [0, 15 * STEP - 50, 15 * STEP + 100, 40 * STEP] {
                    render(&long, pos, width, height);
                }
            }
            let rows = rows(&render(&numbered(), 20 * STEP + 2000, 20, height));
            assert!(rows.iter().any(|(_, text, _)| text == "line20"), "{height}");
        }
        assert_eq!(wrap_words("one two three", 8), ["one two", "three"]);
        assert_eq!(wrap_words("", 8), [""]);
    }
}

fn draw_zen_transport(frame: &mut Frame, app: &mut App, area: Rect) {
    let icons = ControlIcons::for_set(app.icon_set());
    let icon = if app.snapshot.state == TransportState::Playing {
        icons.play
    } else {
        "||"
    };
    let track_label = match app.current_track() {
        Some(t) => format!("  {icon} {} — {}  ", t.artist, t.title),
        None => format!("  {icon} nothing playing  "),
    };
    let pos_ms = app.snapshot.position_ms;
    let dur_ms = app.snapshot.duration_ms.unwrap_or(0);
    let time_str = format!(" {} / {}  ", format_time_ms(pos_ms), format_time_ms(dur_ms));

    let aux_w = aux_controls_width(&icons) + 2;
    let aux_w = if area.width >= aux_w + 22 { aux_w } else { 0 };
    let remaining_w = area.width - aux_w;
    let left_w = cells(&track_label).min(remaining_w / 2);
    let right_w = cells(&time_str).min(remaining_w / 3);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(left_w),
            Constraint::Min(6),
            Constraint::Length(right_w),
            Constraint::Length(aux_w),
        ])
        .split(area);

    app.hitboxes.add(cols[1], HitAction::Progress);

    frame.render_widget(
        Paragraph::new(fit_cells(&track_label, cols[0].width)).style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        cols[0],
    );

    let bar_w = cols[1].width as usize;
    if bar_w > 0 {
        let ratio = if dur_ms > 0 {
            (pos_ms as f64 / dur_ms as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let knob = ((bar_w.saturating_sub(1)) as f64 * ratio).round() as usize;
        let line = Line::from(vec![
            Span::styled("━".repeat(knob), Style::default().fg(Color::White)),
            Span::styled(
                "●",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "─".repeat(bar_w.saturating_sub(knob + 1)),
                Style::default().fg(Color::Rgb(55, 62, 76)),
            ),
        ]);
        frame.render_widget(Paragraph::new(line), cols[1]);
    }

    frame.render_widget(
        Paragraph::new(fit_cells(&time_str, cols[2].width))
            .style(Style::default().fg(Color::Rgb(135, 145, 165))),
        cols[2],
    );
    draw_aux_controls(frame, app, cols[3], &icons);
}
