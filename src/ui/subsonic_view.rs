use super::spotify_view::{Row, draw_box, draw_rows, take_line};
use crate::app::App;
use crate::app::subsonic::{Section, SubDialog, kind_label};
use crate::core::subsonic::api::Place;
use crate::core::subsonic::model::SubRow;
use crate::core::types::format_time_ms;
use crate::ui::hitboxes::HitAction;
use crate::ui::icons::cells;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

const BLUE: Color = Color::Rgb(96, 165, 250);
const DIM: Color = Color::Rgb(120, 130, 148);

pub fn draw_list(frame: &mut Frame, app: &mut App, mut area: Rect) {
    if area.is_empty() {
        return;
    }
    let line = take_line(&mut area);
    draw_sections(frame, app, line);

    let dim = Style::new().fg(DIM);
    let info = match app.sub.open() {
        Some(list) => {
            let about = [&*list.artist, &*list.info].into_iter().filter(|text| !text.is_empty());
            Line::from(vec![
                Span::styled("← Esc ", Style::new().fg(Color::Cyan)),
                Span::styled(
                    list.title.clone(),
                    Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("  {}", about.collect::<Vec<_>>().join(" · ")), dim),
            ])
        }
        None => Line::from(vec![
            Span::styled(
                app.sub.login.as_ref().map(|login| login.name()).unwrap_or_default(),
                Style::new().fg(BLUE),
            ),
            Span::styled("  · L: account · F5: refresh", dim),
        ]),
    };
    let line = take_line(&mut area);
    frame.render_widget(Paragraph::new(info), line);
    if area.is_empty() {
        return;
    }

    let shown = app.sub.shown();
    if shown.rows.items.is_empty() {
        let nothing_asked = matches!(&shown.place, Place::Search(query) if query.is_empty());
        let (message, color) = if app.sub.is_busy() {
            ("Loading from your server…", Color::Rgb(150, 161, 181))
        } else if let Some(error) = &app.sub.error {
            (error.as_str(), Color::LightRed)
        } else if nothing_asked {
            ("Type a song, album or artist after / and press Enter.", DIM)
        } else if matches!(shown.place, Place::Search(_)) {
            ("Nothing found.", DIM)
        } else {
            ("The list is empty. Press F5 to refresh.", DIM)
        };
        let message = Paragraph::new(message).style(Style::new().fg(color)).wrap(Wrap { trim: true });
        frame.render_widget(message, area);
        return;
    }

    app.hitboxes.add(area, HitAction::TrackList);
    let playing = app.queue.current().map(|entry| entry.track_id);
    let shown = app.sub.shown();
    let (mut scroll, selected) = (shown.scroll, shown.selected);
    let mixed = matches!(shown.place, Place::Search(_) | Place::Starred);
    draw_rows(frame, area, BLUE, &shown.rows.items, selected, &mut scroll, |row| match row {
        SubRow::Song(song) => Row {
            playing: playing == Some(song.track_id()),
            title: &song.title,
            artist: &song.artist,
            end: song.duration_ms.map_or("--:--".into(), format_time_ms),
        },
        SubRow::List(list) => {
            let kind = if mixed { kind_label(list.kind) } else { "" };
            let about = [kind, &*list.info].into_iter().filter(|text| !text.is_empty());
            Row {
                playing: false,
                title: &list.title,
                artist: &list.artist,
                end: format!(" {}", about.collect::<Vec<_>>().join(" · ")),
            }
        }
    });
    app.sub.shown_mut().scroll = scroll;
}

fn draw_sections(frame: &mut Frame, app: &mut App, area: Rect) {
    let mut x = area.x;
    for section in Section::ALL {
        let label = format!("F{} {}", section.key(), section.label());
        let width = cells(&label);
        if x.saturating_add(width) > area.right() {
            break;
        }
        let rect = Rect::new(x, area.y, width, 1);
        let style = if app.sub.section == section {
            Style::new().fg(BLUE).add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::new().fg(Color::Rgb(150, 161, 181))
        };
        frame.render_widget(Paragraph::new(label).style(style), rect);
        app.hitboxes.add(rect, HitAction::ServerSection(section));
        x = x.saturating_add(width).saturating_add(2);
    }
}

pub fn draw_dialog(frame: &mut Frame, app: &App, area: Rect) {
    let Some(dialog) = &app.sub.dialog else {
        return;
    };
    let text = Style::new().fg(Color::Rgb(190, 198, 212));
    let dim = Style::new().fg(Color::Rgb(130, 142, 162));
    let line = |words: &str| Line::from(Span::styled(words.to_owned(), text));
    let (mut lines, keys) = match dialog {
        SubDialog::SignIn { fields, focus, busy, error } => {
            let mut lines = vec![
                line("Your own server: Navidrome, gonic, Airsonic, or another that"),
                line("speaks the Subsonic API."),
                Line::default(),
            ];
            let width = area.width.saturating_sub(20).min(58);
            for (index, name) in ["Server", "User", "Password"].into_iter().enumerate() {
                let here = index == *focus;
                let hidden = index == 2;
                let (before, after) = fields[index].visible_parts(width);
                let shown = |part: &str| {
                    if hidden { "*".repeat(part.chars().count()) } else { part.to_owned() }
                };
                let marker = if here { "▸ " } else { "  " };
                let color = if here { BLUE } else { Color::Rgb(150, 161, 181) };
                let white = Style::new().fg(Color::White);
                let mut spans = vec![
                    Span::styled(format!("{marker}{name:<10}"), Style::new().fg(color)),
                    Span::styled(shown(before), white),
                ];
                if here {
                    spans.push(Span::styled("▌", Style::new().fg(Color::Cyan)));
                }
                spans.push(Span::styled(shown(after), white));
                lines.push(Line::from(spans));
            }
            lines.push(Line::default());
            if *busy {
                lines.push(line("Asking the server…"));
            } else if let Some(error) = error {
                lines.push(Line::from(Span::styled(error.clone(), Style::new().fg(Color::LightRed))));
            } else {
                let hint = match focus {
                    0 => "Like music.example.com or 192.168.1.5:4533",
                    1 => "Leave it empty to sign in with an API key",
                    _ if fields[1].as_str().trim().is_empty() => "The API key from your server's settings",
                    _ => "It goes only to your server",
                };
                lines.push(Line::from(Span::styled(hint, dim)));
            }
            (lines, "↑/↓: field · Enter: next, sign in · Esc: cancel")
        }
        SubDialog::Account => (
            vec![Line::from(vec![
                Span::styled("Signed in as ", text),
                Span::styled(
                    app.sub.login.as_ref().map(|login| login.name()).unwrap_or_default(),
                    Style::new().fg(BLUE).add_modifier(Modifier::BOLD),
                ),
            ])],
            "Shift+X: sign out · Enter/Esc: close",
        ),
    };
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(keys, dim)));
    draw_box(frame, area, " Music server ", BLUE, lines);
}
