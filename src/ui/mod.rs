pub mod appearance;
pub mod art_layers;
pub mod art_widget;
pub mod cover_pane;
pub mod hitboxes;
pub mod icons;
pub mod input;
pub mod keymap;
pub mod lean_backend;
pub mod list_pane;
pub(crate) mod lyrics_attachment;
pub mod player_pane;
mod playlists;
mod sc_view;
pub mod settings;
mod shm_image;
mod spotify_view;
mod subsonic_view;
mod youtube_view;
pub mod terminal_graphics;
pub mod text_input;
mod up_next;
pub mod zen_view;

use crate::app::App;
use crate::core::types::{PlayerView, SourceTab};
use hitboxes::HitAction;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    app.hitboxes.begin_frame(area, app.has_modal());
    let context = terminal_graphics::FrameContext {
        area,
        tab: app.active_tab,
        view: app.view_mode,
        palette: app.requested_palette(),
    };
    let modal = app.has_modal();
    app.graphics.begin_frame(context, modal);
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    if app.view_mode == PlayerView::Split {
        draw_source_header(frame, app, header);
    }
    {
        let root_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(10),   // Main content
                Constraint::Length(1), // Thin divider
                Constraint::Length(1), // Status / key hints
            ])
            .split(body);

        let main_area = root_chunks[0];
        let sep_area = root_chunks[1];
        let footer_area = root_chunks[2];

        if app.view_mode != PlayerView::Split {
            zen_view::draw(frame, app, main_area);
        } else {
            // Clean CLI split: left player (~42%), 3-col divider with subtle vertical line, right list (~58%)
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(2),      // Left margin
                    Constraint::Percentage(40), // Player column
                    Constraint::Length(3),      // Subtle vertical separator
                    Constraint::Min(20),        // Library column
                    Constraint::Length(2),      // Right margin
                ])
                .split(main_area);

            player_pane::draw(frame, app, cols[1]);

            let vlines: Vec<Line> = (0..cols[2].height)
                .map(|_| {
                    Line::from(Span::styled(
                        " │ ",
                        Style::default().fg(Color::Rgb(42, 46, 56)),
                    ))
                })
                .collect();
            frame.render_widget(Paragraph::new(vlines), cols[2]);

            list_pane::draw(frame, app, cols[3]);
        }

        // Subtle horizontal separator above footer
        let hline = "─".repeat(sep_area.width as usize);
        frame.render_widget(
            Paragraph::new(hline).style(Style::default().fg(Color::Rgb(42, 46, 56))),
            sep_area,
        );

        draw_footer(frame, app, footer_area);
    }

    if app.sc.auth_dialog.is_some() {
        sc_view::draw_sc_auth_dialog(frame, app, area);
    } else if app.spotify.dialog.is_some() {
        spotify_view::draw_dialog(frame, app, area);
    } else if app.yt.dialog.is_some() {
        youtube_view::draw_dialog(frame, app, area);
    } else if app.sub.dialog.is_some() {
        subsonic_view::draw_dialog(frame, app, area);
    } else if app.show_folder_picker {
        draw_folder_picker(frame, app, area);
    } else if let Some(dialog) = &app.lyrics_attachment {
        lyrics_attachment::draw(frame, dialog, area);
    } else if app.show_settings {
        settings::draw_settings_overlay(frame, app, area);
    } else if app.show_help {
        draw_help_overlay(frame, area, &app.tabs());
    } else if app.playlists.screen.is_some() {
        playlists::draw(frame, app, area);
    } else if app.up_next.open {
        up_next::draw(frame, app, area);
    }
    if app.compatibility_mode() {
        appearance::apply_compatibility(frame.buffer_mut());
    }
}

fn draw_source_header(frame: &mut Frame, app: &mut App, area: Rect) {
    let dim = Style::new().fg(Color::Rgb(150, 161, 181));
    // Where the tabs start, and after them the button for playlists.
    const STARTS: [u16; 6] = [0, 14, 28, 40, 52, 65];
    let tabs = app.tabs();
    let after = STARTS[tabs.len().max(3)];
    for (index, tab) in tabs.into_iter().enumerate() {
        let label = format!("{} {}", index + 1, tab_name(tab).to_lowercase());
        let width = icons::cells(&label);
        let start = area.x.saturating_add(STARTS[index]);
        let rect = Rect::new(start, area.y, width, 1).intersection(area);
        let style = if app.active_tab == tab {
            Style::new()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            dim
        };
        frame.render_widget(Paragraph::new(label).style(style), rect);
        app.hitboxes.add(rect, HitAction::Tab(tab));
    }

    let count = match app.active_tab {
        SourceTab::Local if app.scanning => format!("Scan: {}…", app.scanned_count),
        SourceTab::Local => app.visible_ids.len().to_string(),
        SourceTab::SoundCloud if app.sc.is_busy() => "Loading…".into(),
        SourceTab::SoundCloud => app.sc.visible_len().to_string(),
        SourceTab::Spotify if app.spotify.is_busy() => "Loading…".into(),
        SourceTab::Spotify => app.spotify.visible_len().to_string(),
        SourceTab::YouTube if app.yt.is_busy() => "Loading…".into(),
        SourceTab::YouTube => app.yt.visible_len().to_string(),
        SourceTab::Subsonic if app.sub.is_busy() => "Loading…".into(),
        SourceTab::Subsonic => app.sub.visible_len().to_string(),
    };
    let width = icons::cells(&count);
    if area.width >= after.saturating_add(width) {
        let rect = Rect::new(area.right() - width, area.y, width, area.height);
        frame.render_widget(Paragraph::new(count).style(dim), rect);
    }
    let label = if app.playlists.job.is_some() {
        "F7 import…"
    } else {
        "F7 playlists"
    };
    let label_width = icons::cells(label);
    if area.width >= after + 2 + label_width + width {
        let rect = Rect::new(area.x + after, area.y, label_width, 1);
        frame.render_widget(Paragraph::new(label).style(dim), rect);
        app.hitboxes
            .add(rect, HitAction::Playlists(playlists::Action::Toggle));
        let queue = "W up next";
        let queue_width = icons::cells(queue);
        if rect.right() + 2 + queue_width + 2 + width <= area.right() {
            let rect = Rect::new(rect.right() + 2, area.y, queue_width, 1);
            frame.render_widget(Paragraph::new(queue).style(dim), rect);
            app.hitboxes
                .add(rect, HitAction::UpNext(up_next::Action::Toggle));
        }
    }
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    let status = app
        .audio_output_error
        .as_deref()
        .or(app.config_save_error.as_deref())
        .or_else(|| app.status_msg.as_ref().map(|(message, _)| message.as_str()));
    let fallback = app.hd_fallback();
    let status = status.or(fallback.as_deref());
    let text = if let Some(msg) = status {
        Line::from(vec![
            Span::styled(
                "  ! ",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(msg, Style::default().fg(Color::Yellow)),
        ])
    } else {
        let out_info = app
            .snapshot
            .output_format
            .as_ref()
            .map(|o| {
                format!(
                    "{} · {:.1}kHz",
                    o.device_name,
                    o.sample_rate as f32 / 1000.0
                )
            })
            .unwrap_or_else(|| {
                "ALSA".to_string()
            });
        let key = Style::default().fg(Color::Rgb(190, 198, 212));
        let dim = Style::default().fg(Color::Rgb(100, 108, 122));
        Line::from(vec![
            Span::styled("  space", key),
            Span::styled(" pause  ", dim),
            Span::styled("←/→", key),
            Span::styled(" ±10s  ", dim),
            Span::styled("n/p", key),
            Span::styled(" track  ", dim),
            Span::styled("tab", key),
            Span::styled(" view  ", dim),
            Span::styled("v/g/e", key),
            Span::styled(" art  ", dim),
            Span::styled("/ .", key),
            Span::styled(" search  ", dim),
            Span::styled("o", key),
            Span::styled(" dac/settings  ", dim),
            Span::styled("? ,", key),
            Span::styled(" help  ", dim),
            Span::styled("q", key),
            Span::styled(" quit   ", dim),
            Span::styled(out_info, dim),
        ])
    };
    frame.render_widget(Paragraph::new(text), area);
}

fn tab_name(tab: SourceTab) -> &'static str {
    match tab {
        SourceTab::Local => "Local",
        SourceTab::SoundCloud => "SoundCloud",
        SourceTab::Spotify => "Spotify",
        SourceTab::YouTube => "YouTube",
        SourceTab::Subsonic => "Subsonic",
    }
}

fn draw_help_overlay(frame: &mut Frame, area: Rect, tabs: &[SourceTab]) {
    let names: Vec<_> = tabs.iter().map(|tab| tab_name(*tab)).collect();
    let mut popup = centered_rect(64, 68, area);
    let rule = "─".repeat(popup.width as usize);
    let dim = Style::default().fg(Color::Rgb(110, 118, 132));
    let key = Style::default()
        .fg(Color::White)
        .add_modifier(Modifier::BOLD);

    let lines = vec![
        Line::from(Span::styled(&rule, dim)),
        Line::from(Span::styled("  mcli — controls", key)),
        Line::from(Span::styled(&rule, dim)),
        Line::from(""),
        Line::from(format!("  1–{}               {}", names.len(), names.join(" / "))),
        Line::from("  enter / 2×click   play the selected track"),
        Line::from("  space             pause / resume"),
        Line::from("  ← / →             seek −10s / +10s (or click the bar)"),
        Line::from("  n / p             next / previous track"),
        Line::from("  a                 play the selected song next, from any list"),
        Line::from("  w                 up next: see the queue, jump to a song, change it"),
        Line::from("  c                 jump to the playing track"),
        Line::from("  - / +  ([ / ])    volume −5% / +5%"),
        Line::from("  ↑ / ↓  (j / k)    navigate the list (and mouse wheel)"),
        Line::from("  / or .            search (esc to exit)"),
        Line::from("  F7                playlists and import from file or Spotify"),
        Line::from("  t                 add lyrics to a local track"),
        Line::from("  s / shift+s       change sort / direction"),
        Line::from("  x / r / l         shuffle / repeat / loop this track"),
        Line::from("  z                 ASCII size: 1x 2x 3x 4x 5x finer"),
        Line::from("  tab / f           change player view"),
        Line::from("  esc               back to the list"),
        Line::from("  click 'view'      change player view"),
        Line::from("  v / g / e         cover · ASCII/Pixel/HD · visualizer"),
        Line::from("  h                 hands in Zen, cover centered"),
        Line::from("  u                 move the song to the top, here and on SoundCloud"),
        Line::from("  del / ctrl+del    delete the song here / from SoundCloud too"),
        Line::from("  d                 on SoundCloud: download likes and playlists"),
        Line::from("  y                 another version of a song played from YouTube"),
        Line::from(format!("  shift+l           {} login / account", names[1..].join(" or "))),
        #[cfg(target_os = "linux")]
        Line::from("  o                 settings (DAC select / ALSA & PipeWire)"),
        #[cfg(not(target_os = "linux"))]
        Line::from("  o                 settings (audio device select)"),
        Line::from("  ? / , / esc       close help"),
        Line::from("  q                 quit"),
        Line::from(""),
        Line::from(Span::styled(&rule, dim)),
    ];
    // As high as its lines, if the terminal is.
    popup.height = popup.height.max(lines.len() as u16).min(area.height);
    popup.y = area.y + (area.height - popup.height) / 2;
    frame.render_widget(Clear, popup);
    let p = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(p, popup);
}

fn draw_folder_picker(frame: &mut Frame, app: &App, area: Rect) {
    let popup = centered_rect(72, 62, area);
    frame.render_widget(Clear, popup);
    let rule = "─".repeat(popup.width as usize);
    let dim = Style::default().fg(Color::Rgb(110, 118, 132));
    let key = Style::default()
        .fg(Color::White)
        .add_modifier(Modifier::BOLD);
    let (before, after) = app
        .folder_input
        .visible_parts(popup.width.saturating_sub(4));

    let mut lines = vec![
        Line::from(Span::styled(&rule, dim)),
        Line::from(Span::styled("  choose music folder", key)),
        Line::from(Span::styled(&rule, dim)),
        Line::from(""),
        Line::from(Span::styled(
            "  type or paste a path (ctrl+v) and press enter, or pick below (↑/↓):",
            dim,
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "  > ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(before, Style::default().fg(Color::White)),
            Span::styled("▌", Style::default().fg(Color::Cyan)),
            Span::styled(after, Style::default().fg(Color::White)),
        ]),
        Line::from(""),
    ];

    if !app.folder_presets.is_empty() {
        lines.push(Line::from(Span::styled("  quick pick:", dim)));
        for (i, (label, _)) in app.folder_presets.iter().enumerate() {
            let is_sel = i == app.folder_preset_idx;
            let prefix = if is_sel { "  ▸ " } else { "    " };
            let st = if is_sel {
                Style::default()
                    .bg(Color::Rgb(28, 34, 46))
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Rgb(175, 185, 200))
            };
            lines.push(Line::from(Span::styled(format!("{prefix}{label}"), st)));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  enter: open folder · ↑/↓: pick from list · esc: close (soundcloud still works)",
        dim,
    )));
    lines.push(Line::from(Span::styled(&rule, dim)));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), popup);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}
