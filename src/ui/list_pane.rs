use crate::app::App;
use crate::app::local::{EntryStatus, LocalLocation, LocalRowKey, LocalView};
use crate::core::types::{SourceTab, format_time_ms};
use crate::ui::hitboxes::HitAction;
use crate::ui::icons::{cells, fit_cells};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Search + Sort
            Constraint::Length(1), // Thin divider
            Constraint::Min(3),    // Track / SoundCloud list
        ])
        .split(area);

    draw_search_and_sort(frame, app, chunks[0]);

    let divider = "─".repeat(chunks[1].width as usize);
    frame.render_widget(
        Paragraph::new(divider).style(Style::default().fg(Color::Rgb(42, 46, 56))),
        chunks[1],
    );

    match app.active_tab {
        SourceTab::Local => draw_local(frame, app, chunks[2]),
        SourceTab::SoundCloud => super::sc_view::draw_sc_list(frame, app, chunks[2]),
        SourceTab::Spotify => super::spotify_view::draw_list(frame, app, chunks[2]),
        SourceTab::YouTube => super::youtube_view::draw_list(frame, app, chunks[2]),
        SourceTab::Subsonic => super::subsonic_view::draw_list(frame, app, chunks[2]),
    }
}

fn draw_search_and_sort(frame: &mut Frame, app: &mut App, area: Rect) {
    let right_hint = match app.active_tab {
        SourceTab::Local => format!(
            "sort: {} {}",
            app.config.sort_field.label().to_lowercase(),
            app.config.sort_dir.arrow()
        ),
        SourceTab::SoundCloud => "L: log in · F1-F3 · D: download all · enter".to_string(),
        SourceTab::Spotify | SourceTab::YouTube => "F1-F3 · enter".to_string(),
        SourceTab::Subsonic => "F1-F4, F6 · enter".to_string(),
    };
    let right_w = cells(&right_hint).saturating_add(1);

    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(right_w)])
        .split(area);

    app.hitboxes.add(chunks[0], HitAction::Search);
    if app.active_tab == SourceTab::Local {
        app.hitboxes.add(chunks[1], HitAction::Sort);
    }

    let placeholder = match app.active_tab {
        SourceTab::Local => "/ search list...",
        SourceTab::SoundCloud => "/ search SoundCloud or paste link + enter...",
        SourceTab::Spotify => "/ search Spotify or paste link + enter...",
        SourceTab::YouTube => "/ search YouTube Music or paste link + enter...",
        SourceTab::Subsonic => "/ search your server + enter...",
    };

    let field = app.search_field();
    let search_line = if app.search_focused {
        let (before, after) = field.visible_parts(chunks[0].width.saturating_sub(2));
        Line::from(vec![
            Span::styled(
                "/ ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(before, Style::default().fg(Color::White)),
            Span::styled("▌", Style::default().fg(Color::Cyan)),
            Span::styled(after, Style::default().fg(Color::White)),
        ])
    } else if field.as_str().is_empty() {
        Line::from(Span::styled(
            placeholder,
            Style::default().fg(Color::Rgb(85, 92, 108)),
        ))
    } else {
        Line::from(vec![
            Span::styled("/ ", Style::default().fg(Color::Cyan)),
            Span::styled(
                crate::core::diagnostics::redact(field.as_str()),
                Style::default().fg(Color::White),
            ),
        ])
    };

    frame.render_widget(Paragraph::new(search_line), chunks[0]);
    frame.render_widget(
        Paragraph::new(right_hint).style(Style::default().fg(Color::Rgb(130, 142, 162))),
        chunks[1],
    );
}

fn draw_local(frame: &mut Frame, app: &mut App, mut area: Rect) {
    const LOCAL_TAB_GAP: u16 = 3;
    let labels = LocalView::ALL.map(|view| format!("F{} {}", view.index() + 1, view.label()));
    let tabs_width = labels
        .iter()
        .map(|label| usize::from(cells(label)))
        .sum::<usize>()
        + labels.len().saturating_sub(1) * usize::from(LOCAL_TAB_GAP);
    let wrap = usize::from(area.width) < tabs_width && area.height > 2;
    let mut tabs = take_line(&mut area);
    let mut x = tabs.x;
    for (i, (view, label)) in LocalView::ALL.into_iter().zip(&labels).enumerate() {
        if wrap && i == 2 {
            tabs = take_line(&mut area);
            x = tabs.x;
        }
        let style = if view == app.local.view {
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::default().fg(Color::Rgb(130, 142, 162))
        };
        x = draw_local_link(
            frame,
            app,
            tabs,
            x,
            label,
            style,
            Some(HitAction::LocalTab(view)),
        ) + LOCAL_TAB_GAP;
    }

    if app.local.depth() > 0 && area.height > 1 {
        let bar = take_line(&mut area);
        let crumbs = app.local_breadcrumbs();
        let mut x = bar.x;
        let style = Style::default().fg(Color::Cyan);
        for (i, crumb) in crumbs.iter().enumerate() {
            let remaining = crumbs.len() - i;
            let cells = usize::from(bar.right().saturating_sub(x));
            let separators = (remaining - 1).min(cells.saturating_sub(remaining));
            let width = (cells.saturating_sub(separators) / remaining).max(1);
            let clipped = truncate_width(crumb, width);
            let link = (remaining > 1).then_some(HitAction::LocalBreadcrumb(i));
            x = draw_local_link(frame, app, bar, x, &clipped, style, link);
            if separators > 0 {
                x = draw_local_link(
                    frame,
                    app,
                    bar,
                    x,
                    "›",
                    Style::default().fg(Color::DarkGray),
                    None,
                );
            }
        }
    }

    if area.height > 1
        && let Some(label) = app.local_play_all_label()
    {
        let line = take_line(&mut area);
        draw_local_link(
            frame,
            app,
            line,
            line.x,
            label,
            Style::default().fg(Color::Cyan),
            Some(HitAction::PlayFolder),
        );
    }

    draw_local_list(frame, app, area);
}

fn take_line(area: &mut Rect) -> Rect {
    let line = Rect {
        height: area.height.min(1),
        ..*area
    };
    area.y += line.height;
    area.height -= line.height;
    line
}

fn draw_local_link(
    frame: &mut Frame,
    app: &mut App,
    bar: Rect,
    x: u16,
    label: &str,
    style: Style,
    action: Option<HitAction>,
) -> u16 {
    let label = truncate_width(label, usize::from(bar.right().saturating_sub(x)));
    let rect = Rect::new(x, bar.y, cells(&label), bar.height);
    if !rect.is_empty() {
        frame.render_widget(Paragraph::new(label).style(style), rect);
        if let Some(action) = action {
            app.hitboxes.add(rect, action);
        }
    }
    rect.right()
}

fn draw_local_list(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.is_empty() {
        return;
    }
    if app.local_rows.is_empty() {
        let msg = if app.scanning {
            "scanning music folder..."
        } else if !app.search_field().as_str().is_empty() {
            "nothing found"
        } else {
            "no tracks found · press o → c to choose a folder"
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(""),
                Line::from(Span::styled(
                    msg,
                    Style::default().fg(Color::Rgb(100, 108, 122)),
                )),
            ]),
            area,
        );
        return;
    }

    let visible_h = area.height as usize;
    if visible_h > 0 {
        if app.selected_idx < app.list_scroll {
            app.list_scroll = app.selected_idx;
        } else if app.selected_idx >= app.list_scroll + visible_h {
            app.list_scroll = app.selected_idx + 1 - visible_h;
        }
    }

    let playing_id = app.snapshot.track_id;
    let total_w = area.width as usize;

    let items: Vec<ListItem> = app
        .local_rows
        .iter()
        .skip(app.list_scroll)
        .take(visible_h.max(1))
        .enumerate()
        .map(|(offset, row)| {
            let abs_idx = app.list_scroll + offset;
            let is_selected = abs_idx == app.selected_idx;

            if let Some(t) = row.track.and_then(|id| app.local_track(id)) {
                let is_playing = playing_id == Some(t.id);
                let prefix = if is_playing {
                    "▶ "
                } else if is_selected {
                    "> "
                } else {
                    "  "
                };
                let dur = t
                    .duration_ms
                    .map(format_time_ms)
                    .unwrap_or_else(|| "--:--".to_string());
                let badge = t.quality_badge();
                let (name, artist) = if row.label.is_empty() {
                    (&t.title, t.artist.as_str())
                } else {
                    (&row.label, "")
                };
                let (title, artist, right) = track_columns(name, artist, &badge, &dur, total_w);

                let row_style = if is_selected {
                    Style::default()
                        .bg(Color::Rgb(28, 34, 46))
                        .fg(if is_playing {
                            Color::Cyan
                        } else {
                            Color::White
                        })
                        .add_modifier(Modifier::BOLD)
                } else if is_playing {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Rgb(190, 198, 212))
                };

                let artist_style = if is_selected {
                    Style::default()
                        .bg(Color::Rgb(28, 34, 46))
                        .fg(Color::Rgb(150, 160, 180))
                } else {
                    Style::default().fg(Color::Rgb(125, 133, 150))
                };

                let badge_style = if is_selected {
                    Style::default()
                        .bg(Color::Rgb(28, 34, 46))
                        .fg(Color::Rgb(125, 140, 165))
                } else {
                    Style::default().fg(Color::Rgb(90, 98, 114))
                };

                ListItem::new(Line::from(vec![
                    Span::styled(prefix, row_style),
                    Span::styled(title, row_style),
                    Span::styled(artist, artist_style),
                    Span::styled(right, badge_style),
                ]))
            } else {
                let marker = match (&row.key, row.status) {
                    (_, Some(EntryStatus::Missing)) => "Missing file · ",
                    (_, Some(EntryStatus::Unsupported)) => "Unsupported · ",
                    (LocalRowKey::Back, _) => "← ",
                    (LocalRowKey::Open(LocalLocation::Folder(_)), _) => "▸ ",
                    (LocalRowKey::Open(LocalLocation::Imported(_)), _) => "≡ ",
                    _ => "› ",
                };
                let color = if row.status.is_some() {
                    Color::Yellow
                } else {
                    Color::Cyan
                };
                let mut style = Style::default().fg(color);
                if is_selected {
                    style = style
                        .bg(Color::Rgb(28, 34, 46))
                        .add_modifier(Modifier::BOLD);
                }
                let prefix = if is_selected { "> " } else { "  " };
                let label = truncate_width(&format!("{prefix}{marker}{}", row.label), total_w);
                ListItem::new(Line::from(Span::styled(label, style)))
            }
        })
        .collect();

    let hit_area = Rect {
        height: area.height.min(items.len() as u16),
        ..area
    };
    app.hitboxes.add(hit_area, HitAction::TrackList);
    let mut state = ListState::default();
    frame.render_stateful_widget(List::new(items), area, &mut state);
}

/// The columns of a local track. A title that does not fit takes the place of
/// the quality badge: the name matters more than the bitrate.
fn track_columns(
    title: &str,
    artist: &str,
    badge: &str,
    dur: &str,
    total_w: usize,
) -> (String, String, String) {
    const MARKER: usize = 2;
    let width = |text: &str| usize::from(cells(text));
    let short = format!("  {dur}");
    let right = format!("  {badge}{short}");
    let budget = total_w.saturating_sub(width(&right) + MARKER);
    let artist_w = artist_width(artist, budget);
    let title_w = budget - artist_w - if artist_w > 0 { 2 } else { 0 };
    if width(title) <= title_w {
        let (title, artist) = columns(title, artist, budget, artist_w);
        return (title, artist, right);
    }
    let budget = total_w.saturating_sub(width(&short) + MARKER);
    let (title, artist) = columns(title, artist, budget, artist_w);
    (title, artist, short)
}

/// Lays out a track row as a title column followed by an artist column on
/// the right; both are padded so the columns line up. Narrow rows show only
/// the title.
pub(crate) fn title_and_artist(title: &str, artist: &str, width: usize) -> (String, String) {
    columns(title, artist, width, artist_width(artist, width))
}

fn artist_width(artist: &str, width: usize) -> usize {
    if width >= 40 && !artist.trim().is_empty() {
        (width / 3).clamp(10, 28)
    } else {
        0
    }
}

fn columns(title: &str, artist: &str, width: usize, artist_w: usize) -> (String, String) {
    let pad = |text: String, to: usize| {
        let used = usize::from(cells(&text));
        text + &" ".repeat(to.saturating_sub(used))
    };
    let artist = artist.trim();
    if artist_w == 0 {
        return (pad(truncate_width(title, width), width), String::new());
    }
    let title_w = width - artist_w - 2;
    (
        pad(truncate_width(title, title_w), title_w + 2),
        pad(truncate_width(artist, artist_w - 1), artist_w),
    )
}

fn truncate_width(s: &str, max_w: usize) -> String {
    if max_w == 0 {
        return String::new();
    }
    if usize::from(cells(s)) <= max_w {
        return s.to_string();
    }
    let budget = u16::try_from(max_w - 1).unwrap_or(u16::MAX);
    format!("{}…", fit_cells(s, budget))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_title_takes_the_place_of_the_badge() {
        let row = |title: &str, width| track_columns(title, "Artist", "AAC 160k", "3:05", width);
        let long = "a title of exactly forty-six cells in this row";
        for (title, width, badge) in [("short", 80, true), (long, 80, false), (long, 120, true)] {
            let (shown, artist, right) = row(title, width);
            assert_eq!(right.contains("AAC"), badge, "{title} {width}");
            assert!(right.ends_with("3:05"));
            assert_eq!(shown.trim_end(), title, "{width}");
            let used = [&shown, &artist, &right].map(|part| usize::from(cells(part)));
            assert_eq!(used.iter().sum::<usize>() + 2, width, "the row is full");
        }
        assert!(row(&long.repeat(3), 80).0.contains('…'));
        row("tiny", 5);
    }
}
