use crate::app::App;
use crate::app::spotify::{Shown, SpotifyDialog};
use crate::core::sc::model::ScSection;
use crate::core::spotify::login::REDIRECT;
use crate::core::spotify::soloist::{DEVICE_NAME, KEY_PAGE};
use crate::core::types::format_time_ms;
use crate::ui::hitboxes::HitAction;
use crate::ui::icons::cells;
use crate::ui::sc_view::draw_sections;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};

const GREEN: Color = Color::Rgb(30, 215, 96);
const DIM: Color = Color::Rgb(120, 130, 148);

pub(super) fn take_line(area: &mut Rect) -> Rect {
    let line = Rect {
        height: area.height.min(1),
        ..*area
    };
    area.y += line.height;
    area.height -= line.height;
    line
}

pub fn draw_list(frame: &mut Frame, app: &mut App, mut area: Rect) {
    if area.is_empty() {
        return;
    }
    let line = take_line(&mut area);
    draw_sections(frame, app, line, app.spotify.section, GREEN);

    let dim = Style::new().fg(DIM);
    let info = match (&app.spotify.open, app.spotify.section) {
        (Some((list, _)), ScSection::Playlists) => Line::from(vec![
            Span::styled("← Esc ", Style::new().fg(Color::Cyan)),
            Span::styled(
                list.title.clone(),
                Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {}", list.author), dim),
        ]),
        _ => Line::from(vec![
            Span::styled("Spotify: ", dim),
            Span::styled(
                app.spotify.account.clone().unwrap_or_default(),
                Style::new().fg(GREEN),
            ),
            Span::styled("  · L: account · F5: refresh · experimental", dim),
        ]),
    };
    let line = take_line(&mut area);
    frame.render_widget(Paragraph::new(info), line);

    if app.spotify.soloist_unpaired() && area.height > 3 {
        let hint = Rect { height: 2, ..area };
        area.y += 2;
        area.height -= 2;
        frame.render_widget(
            Paragraph::new(format!(
                "Once only: open Spotify on a phone or computer in this network, tap the devices icon and pick \"{DEVICE_NAME}\"."
            ))
            .style(Style::new().fg(Color::Yellow))
            .wrap(Wrap { trim: true }),
            hint,
        );
    }
    if area.is_empty() {
        return;
    }

    if app.spotify.visible_len() == 0 {
        let (message, color) = if app.spotify.is_busy() {
            ("Loading from Spotify…", Color::Rgb(150, 161, 181))
        } else if let Some(error) = &app.spotify.error {
            (error.as_str(), Color::LightRed)
        } else if app.spotify.section == ScSection::Search {
            (
                "Type a query or an open.spotify.com link after / and press Enter.",
                DIM,
            )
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
    let mut scroll = app.spotify.scroll;
    let selected = app.spotify.selected;
    match app.spotify.shown() {
        Shown::Songs(list) => {
            draw_rows(frame, area, GREEN, &list.items, selected, &mut scroll, |song| Row {
                playing: playing == Some(song.track_id()),
                title: &song.title,
                artist: &song.artist,
                end: song.duration_ms.map_or("--:--".into(), format_time_ms),
            });
        }
        Shown::Playlists(list) => {
            draw_rows(frame, area, GREEN, &list.items, selected, &mut scroll, |list| Row {
                playing: false,
                title: &list.title,
                artist: "",
                end: format!(" {} · {} tracks", list.author, list.track_count),
            });
        }
    }
    app.spotify.scroll = scroll;
}

/// A song or a list of an online tab.
pub(super) struct Row<'a> {
    pub playing: bool,
    pub title: &'a str,
    pub artist: &'a str,
    /// The length, or whose list it is.
    pub end: String,
}

pub(super) fn draw_rows<'a, T>(
    frame: &mut Frame,
    area: Rect,
    accent: Color,
    items: &'a [T],
    selected: usize,
    scroll: &mut usize,
    row: impl Fn(&'a T) -> Row<'a>,
) {
    let height = usize::from(area.height);
    *scroll = (*scroll)
        .min(selected)
        .max((selected + 1).saturating_sub(height))
        .min(items.len().saturating_sub(height));
    let lines: Vec<Line> = items
        .iter()
        .enumerate()
        .skip(*scroll)
        .take(height)
        .map(|(index, item)| {
            let row = row(item);
            let (marker, color) = match (row.playing, index == selected) {
                (true, _) => ("▶ ", Color::Cyan),
                (_, true) => ("▸ ", accent),
                _ => ("  ", Color::White),
            };
            let mut style = Style::new().fg(color);
            if color != Color::White {
                style = style.add_modifier(Modifier::BOLD);
            }
            let width = area.width.saturating_sub(cells(&row.end) + 4).max(8);
            let (title, artist) =
                super::list_pane::title_and_artist(row.title, row.artist, width.into());
            Line::from(vec![
                Span::styled(marker, style),
                Span::styled(title, style),
                Span::styled(artist, Style::new().fg(Color::Rgb(125, 133, 150))),
                Span::styled(format!(" {}", row.end), Style::new().fg(DIM)),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

pub fn draw_dialog(frame: &mut Frame, app: &App, area: Rect) {
    let Some(dialog) = &app.spotify.dialog else {
        return;
    };
    let text = Style::new().fg(Color::Rgb(190, 198, 212));
    let dim = Style::new().fg(Color::Rgb(130, 142, 162));
    let white = Style::new().fg(Color::White);
    let line = |words: String| Line::from(Span::styled(words, text));
    let typed = |shown: String| {
        Line::from(vec![
            Span::styled("> ", Style::new().fg(GREEN)),
            Span::styled(shown, white),
            Span::styled("▌", Style::new().fg(Color::Cyan)),
        ])
    };
    let (mut lines, keys) = match dialog {
        SpotifyDialog::ClientId { input, .. } => (
            vec![
                line("Playing needs Spotify Premium and an app of your own at Spotify:".into()),
                line("free, made once, in a minute.".into()),
                Line::default(),
                line("1. Open developer.spotify.com/dashboard and choose Create app".into()),
                line("2. Any name; tick Web API; as Redirect URI add exactly".into()),
                Line::from(Span::styled(
                    format!("   {REDIRECT}"),
                    Style::new().fg(GREEN),
                )),
                line("3. Save, copy the Client ID, paste it here:".into()),
                Line::default(),
                typed(input.as_str().to_owned()),
            ],
            "Enter: sign in with the browser · Esc: cancel",
        ),
        SpotifyDialog::Waiting { url, .. } => (
            vec![
                line("Allow mcli in the browser page that has opened.".into()),
                Line::default(),
                line("No page? Open this address on this computer:".into()),
                Line::from(Span::styled(url.clone().unwrap_or_else(|| "…".into()), dim)),
            ],
            "Enter: open the page again · Esc: cancel",
        ),
        SpotifyDialog::Account => (
            vec![
                Line::from(vec![
                    Span::styled("Signed in as ", text),
                    Span::styled(
                        app.spotify.account.clone().unwrap_or_default(),
                        Style::new().fg(GREEN).add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::default(),
                line("Shift+X signs out and deletes the login, Soloist and its key".into()),
                line("from this computer.".into()),
            ],
            "Shift+X: sign out · Enter/Esc: close",
        ),
        SpotifyDialog::SoloistKey { input, busy, .. } => (
            vec![
                line(
                    "Soloist is Spotify's own player without a window. It plays by itself;".into(),
                ),
                line("the equalizer and visualizer of mcli do not reach its sound.".into()),
                Line::default(),
                line("1. Get a free key at".into()),
                Line::from(Span::styled(
                    format!("   {KEY_PAGE}"),
                    Style::new().fg(GREEN),
                )),
                line("2. Paste it here (hidden):".into()),
                Line::default(),
                if *busy {
                    line("Getting Soloist from Spotify…".into())
                } else {
                    typed("*".repeat(input.as_str().chars().count().min(40)))
                },
                Line::default(),
                line("Enter downloads Soloist from Spotify and means that you accept".into()),
                line("Spotify's Developer Terms and its terms for Soloist.".into()),
            ],
            "Enter: accept and install · Esc: cancel",
        ),
    };
    if let SpotifyDialog::ClientId {
        error: Some(error), ..
    }
    | SpotifyDialog::SoloistKey {
        error: Some(error), ..
    } = dialog
    {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            error.clone(),
            Style::new().fg(Color::LightRed),
        )));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(keys, dim)));
    draw_box(frame, area, " Spotify · experimental ", GREEN, lines);
}

/// A box in the middle, as high as its lines need.
pub(super) fn draw_box(frame: &mut Frame, area: Rect, title: &str, accent: Color, lines: Vec<Line>) {
    let width = area.width.saturating_sub(4).min(78);
    let inner = usize::from(width.saturating_sub(4)).max(1);
    let rows: usize = lines
        .iter()
        .map(|line| line.width().div_ceil(inner).max(1))
        .sum();
    let height = u16::try_from(rows + 2).unwrap_or(u16::MAX).min(area.height);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let block = Block::bordered()
        .title(title)
        .border_style(Style::new().fg(accent))
        .padding(ratatui::widgets::Padding::horizontal(1));
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        popup,
    );
}
