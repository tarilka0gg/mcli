use super::sc_view::draw_sections;
use super::spotify_view::{Row, draw_box, draw_rows, take_line};
use crate::app::App;
use crate::app::youtube::{YtDialog, YtShown};
use crate::core::sc::model::ScSection;
use crate::core::types::format_time_ms;
use crate::core::yt::login::Source;
use crate::ui::hitboxes::HitAction;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

const RED: Color = Color::Rgb(255, 78, 69);
const DIM: Color = Color::Rgb(120, 130, 148);

pub fn draw_list(frame: &mut Frame, app: &mut App, mut area: Rect) {
    if area.is_empty() {
        return;
    }
    let line = take_line(&mut area);
    draw_sections(frame, app, line, app.yt.section, RED);

    let dim = Style::new().fg(DIM);
    let info = match (&app.yt.open, app.yt.section) {
        (Some((list, _)), ScSection::Playlists) => Line::from(vec![
            Span::styled("← Esc ", Style::new().fg(Color::Cyan)),
            Span::styled(
                list.title.clone(),
                Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {}", list.info), dim),
        ]),
        _ => Line::from(vec![
            Span::styled("YouTube Music: ", dim),
            Span::styled(app.yt.account.clone().unwrap_or_default(), Style::new().fg(RED)),
            Span::styled("  · L: account · F5: refresh", dim),
        ]),
    };
    let line = take_line(&mut area);
    frame.render_widget(Paragraph::new(info), line);
    if area.is_empty() {
        return;
    }

    if app.yt.visible_len() == 0 {
        let (message, color) = if app.yt.is_busy() {
            ("Loading from YouTube Music…", Color::Rgb(150, 161, 181))
        } else if let Some(error) = &app.yt.error {
            (error.as_str(), Color::LightRed)
        } else if app.yt.section == ScSection::Search {
            ("Type a query or a YouTube link after / and press Enter.", DIM)
        } else {
            ("The list is empty. Press F5 to refresh.", DIM)
        };
        frame.render_widget(
            Paragraph::new(message)
                .style(Style::new().fg(color))
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    app.hitboxes.add(area, HitAction::TrackList);
    let playing = app.queue.current().map(|entry| entry.track_id);
    let mut scroll = app.yt.scroll;
    let selected = app.yt.selected;
    match app.yt.shown() {
        YtShown::Songs(list) => {
            draw_rows(frame, area, RED, &list.items, selected, &mut scroll, |song| Row {
                playing: playing == Some(song.track_id()),
                title: &song.title,
                artist: &song.artist,
                end: song.duration_ms.map_or("--:--".into(), format_time_ms),
            });
        }
        YtShown::Playlists(list) => {
            draw_rows(frame, area, RED, &list.items, selected, &mut scroll, |list| Row {
                playing: false,
                title: &list.title,
                artist: "",
                end: format!(" {}", list.info),
            });
        }
    }
    app.yt.scroll = scroll;
}

/// So many browsers fit a small window; the rest come up on the way down.
const CHOICES: usize = 6;

fn choices<'a>(names: impl Iterator<Item = &'a str>, selected: usize) -> Vec<Line<'static>> {
    names
        .enumerate()
        .skip((selected + 1).saturating_sub(CHOICES))
        .take(CHOICES)
        .map(|(index, name)| {
            let (marker, style) = if index == selected {
                ("▸ ", Style::new().fg(RED).add_modifier(Modifier::BOLD))
            } else {
                ("  ", Style::new().fg(Color::White))
            };
            Line::from(Span::styled(format!("{marker}{name}"), style))
        })
        .collect()
}

pub fn draw_dialog(frame: &mut Frame, app: &App, area: Rect) {
    let Some(dialog) = &app.yt.dialog else {
        return;
    };
    let text = Style::new().fg(Color::Rgb(190, 198, 212));
    let dim = Style::new().fg(Color::Rgb(130, 142, 162));
    let line = |words: &str| Line::from(Span::styled(words.to_owned(), text));
    let (mut lines, keys) = match dialog {
        YtDialog::Source {
            found,
            selected,
            input,
            busy,
            error,
        } => {
            let mut lines = vec![
                line("mcli uses the login your browser has at YouTube. Which one?"),
                Line::default(),
            ];
            let names = found.iter().map(|source| match source {
                Source::Browser { name, .. } => name.as_str(),
                Source::File(_) | Source::Pasted(_) => "",
            });
            lines.extend(choices(names.chain(["Chrome or another: paste its cookies"]), *selected));
            if *selected == found.len() {
                lines.extend([
                    Line::default(),
                    line("Give the path of an exported cookies.txt. Or open music.youtube.com"),
                    line("there, press F12, Network, click a request named \"browse\", copy"),
                    line("the value of its Cookie header and paste it here (hidden):"),
                    Line::from(vec![
                        Span::styled("> ", Style::new().fg(RED)),
                        Span::styled(typed(input.as_str()), Style::new().fg(Color::White)),
                        Span::styled("▌", Style::new().fg(Color::Cyan)),
                    ]),
                ]);
            }
            lines.push(Line::default());
            if *busy {
                lines.push(line("Asking YouTube…"));
            } else if let Some(error) = error {
                let red = Style::new().fg(Color::LightRed);
                lines.push(Line::from(Span::styled(error.clone(), red)));
            } else {
                lines.push(Line::from(Span::styled(
                    "The login gives access to the whole Google account. It goes only to YouTube.",
                    dim,
                )));
            }
            (lines, "↑/↓: choose · Enter: sign in · Esc: cancel")
        }
        YtDialog::Which {
            accounts, selected, ..
        } => {
            let mut lines = vec![line("Several accounts are signed in there. Which one?")];
            lines.push(Line::default());
            let names = accounts.iter().map(|account| account.name.as_str());
            lines.extend(choices(names, *selected));
            (lines, "↑/↓: choose · Enter: sign in · Esc: cancel")
        }
        YtDialog::Account => (
            vec![
                Line::from(vec![
                    Span::styled("Signed in as ", text),
                    Span::styled(
                        app.yt.account.clone().unwrap_or_default(),
                        Style::new().fg(RED).add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::default(),
                line("Shift+X signs out here. Your browser stays signed in."),
            ],
            "Shift+X: sign out · Enter/Esc: close",
        ),
    };
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(keys, dim)));
    draw_box(frame, area, " YouTube Music ", RED, lines);
}

/// A path is shown, cookies are not.
fn typed(input: &str) -> String {
    if input.contains('=') {
        "*".repeat(input.chars().count().min(40))
    } else {
        input.to_owned()
    }
}
