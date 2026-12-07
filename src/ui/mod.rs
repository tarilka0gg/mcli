pub mod appearance;
pub mod art_widget;
mod compact_player;
pub mod cover_pane;
pub mod hitboxes;
pub mod icons;
pub mod input;
pub mod keymap;
pub mod list_pane;
pub(crate) mod lyrics_attachment;
pub mod player_pane;
mod playlists;
mod sc_view;
pub mod settings;
pub mod terminal_graphics;
pub mod text_input;
mod ytm_account;
mod ytm_view;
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
        ytm: app.showing_ytm(),
        palette: app.requested_palette(),
    };
    let modal = app.has_modal();
    app.graphics.begin_frame(context, modal);
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    if app.view_mode == PlayerView::Split || app.showing_ytm() {
        draw_source_header(frame, app, header);
    }
    if app.view_mode != PlayerView::Split || app.active_tab != SourceTab::YouTube {
        app.ytm.thumbnails.visible(&[], &[], false);
    }
    if app.showing_ytm() {
        let [content, player] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(body);
        ytm_view::draw(frame, app, content);
        compact_player::draw(frame, app, player);
    } else {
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

    if app.ytm.account.dialog.is_some() {
        ytm_account::draw(frame, app, area);
    } else if app.sc.auth_dialog.is_some() {
        sc_view::draw_sc_auth_dialog(frame, app, area);
    } else if app.show_folder_picker {
        draw_folder_picker(frame, app, area);
    } else if let Some(dialog) = &app.lyrics_attachment {
        lyrics_attachment::draw(frame, dialog, area);
    } else if app.show_settings {
        settings::draw_settings_overlay(frame, app, area);
    } else if app.show_help {
        draw_help_overlay(frame, area, app.active_tab);
    } else if app.playlists.screen.is_some() {
        playlists::draw(frame, app, area);
    }
    if app.compatibility_mode() {
        appearance::apply_compatibility(frame.buffer_mut());
    }
}

fn draw_source_header(frame: &mut Frame, app: &mut App, area: Rect) {
    let dim = Style::new().fg(Color::Rgb(150, 161, 181));
    let tabs = [
        (SourceTab::Local, "1 локальные", 0),
        (SourceTab::YouTube, "2 youtube", 14),
        (SourceTab::SoundCloud, "3 soundcloud", 26),
    ];
    for (tab, label, offset) in tabs {
        let rect = Rect::new(
            area.x.saturating_add(offset),
            area.y,
            icons::cells(label),
            1,
        )
        .intersection(area);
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
        SourceTab::Local if app.scanning => format!("Скан: {}…", app.scanned_count),
        SourceTab::Local => app.visible_ids.len().to_string(),
        SourceTab::YouTube
            if app.ytm.current.status == crate::core::ytm::model::YtmShelfStatus::Loading =>
        {
            "Загрузка…".into()
        }
        SourceTab::YouTube => app.ytm.current.grid_len().to_string(),
        SourceTab::SoundCloud if app.sc.is_busy() => "Загрузка…".into(),
        SourceTab::SoundCloud => app.sc.visible_len().to_string(),
    };
    let width = icons::cells(&count);
    if area.width >= 40_u16.saturating_add(width) {
        let rect = Rect::new(area.right() - width, area.y, width, area.height);
        frame.render_widget(Paragraph::new(count).style(dim), rect);
    }
    let label = if app.playlists.job.is_some() {
        "F7 импорт…"
    } else {
        "F7 плейлисты"
    };
    let label_width = icons::cells(label);
    if area.width >= 42 + label_width + width {
        let rect = Rect::new(area.x + 40, area.y, label_width, 1);
        frame.render_widget(Paragraph::new(label).style(dim), rect);
        app.hitboxes
            .add(rect, HitAction::Playlists(playlists::Action::Toggle));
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
                match std::env::consts::OS {
                    "windows" => "WASAPI",
                    "linux" => "ALSA",
                    "macos" => "CoreAudio",
                    _ => "CPAL",
                }
                .to_string()
            });
        let key = Style::default().fg(Color::Rgb(190, 198, 212));
        let dim = Style::default().fg(Color::Rgb(100, 108, 122));
        Line::from(vec![
            Span::styled("  space", key),
            Span::styled(" пауза  ", dim),
            Span::styled("←/→", key),
            Span::styled(" ±10с  ", dim),
            Span::styled("n/p", key),
            Span::styled(" трек  ", dim),
            Span::styled("tab", key),
            Span::styled(" вид  ", dim),
            Span::styled("v/g/e", key),
            Span::styled(" арт  ", dim),
            Span::styled("/ .", key),
            Span::styled(" поиск  ", dim),
            Span::styled("o", key),
            Span::styled(" цап/настр  ", dim),
            Span::styled("? ,", key),
            Span::styled(" справка  ", dim),
            Span::styled("q", key),
            Span::styled(" выход   ", dim),
            Span::styled(out_info, dim),
        ])
    };
    frame.render_widget(Paragraph::new(text), area);
}

fn draw_help_overlay(frame: &mut Frame, area: Rect, tab: SourceTab) {
    let popup = centered_rect(64, 68, area);
    frame.render_widget(Clear, popup);
    let rule = "─".repeat(popup.width as usize);
    let dim = Style::default().fg(Color::Rgb(110, 118, 132));
    let key = Style::default()
        .fg(Color::White)
        .add_modifier(Modifier::BOLD);

    let lines = vec![
        Line::from(Span::styled(&rule, dim)),
        Line::from(Span::styled("  term-player — управление", key)),
        Line::from(Span::styled(&rule, dim)),
        Line::from(""),
        if tab == SourceTab::YouTube {
            Line::from("  F1–F4  Главная / Навигатор / Библиотека / Лайки")
        } else {
            Line::from("  1–3               локальные / YouTube / SoundCloud")
        },
        Line::from("  enter / 2×клик    воспроизвести выбранный трек"),
        Line::from("  space             пауза / продолжить"),
        Line::from("  ← / →             перемотка −10с / +10с (или клик по полосе)"),
        Line::from("  n / p             следующий / предыдущий трек"),
        Line::from("  - / +  ([ / ])    громкость −5% / +5%"),
        Line::from("  ↑ / ↓  (j / k)    навигация по списку (и колесо мыши)"),
        Line::from("  / или .           поиск (esc — выход)"),
        Line::from("  F7                плейлисты и импорт из файла или Spotify"),
        Line::from("  t                 добавить текст к локальному треку"),
        Line::from("  s / shift+s       сменить сортировку / направление"),
        Line::from("  z / r             перемешивание / повтор"),
        Line::from("  tab / f           сменить вид плеера"),
        Line::from("  esc               Split / каталог YouTube Music"),
        Line::from("  клик по «вид»     сменить вид плеера"),
        Line::from("  v / g / e         обложка · ASCII/Pixel/HD · визуализатор"),
        Line::from("  h / р              руки в Zen с обложкой по центру"),
        Line::from("  d / i             скачать с youtube (в soundcloud: лайки и коллекции) / установить yt-dlp"),
        #[cfg(windows)]
        Line::from("  o                 настройки (выбор ЦАП / WASAPI Shared & Exclusive)"),
        #[cfg(target_os = "linux")]
        Line::from("  o                 настройки (выбор ЦАП / ALSA & PipeWire)"),
        #[cfg(target_os = "macos")]
        Line::from("  o                 настройки (выбор ЦАП / CoreAudio)"),
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        Line::from("  o                 настройки (выбор аудиоустройства)"),
        Line::from("  ? / , / esc       закрыть справку"),
        Line::from("  q                 выход"),
        Line::from(""),
        Line::from(Span::styled(&rule, dim)),
    ];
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
        Line::from(Span::styled("  выбор папки с музыкой", key)),
        Line::from(Span::styled(&rule, dim)),
        Line::from(""),
        Line::from(Span::styled(
            "  введи или вставь путь (ctrl+v) и нажми enter — или выбери ниже (↑/↓):",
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
        lines.push(Line::from(Span::styled("  быстрый выбор:", dim)));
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
        "  enter: открыть папку · ↑/↓: выбрать из списка · esc: закрыть (можно слушать youtube/soundcloud)",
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
