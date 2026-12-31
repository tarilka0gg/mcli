//! The window with what plays next (`w`).

use super::playlists::{add_button, message, rows};
use crate::app::App;
use crate::core::queue::QueueEntryId;
use crate::core::types::{RepeatMode, format_time_ms};
use crate::ui::hitboxes::{HitAction, HitLayer};
use crate::ui::icons::cells;
use crate::ui::keymap::command_key;
use crate::ui::list_pane::title_and_artist;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Toggle,
    Song(QueueEntryId),
    Play,
    PlayNext,
    TakeOut,
}

pub fn activate(app: &mut App, action: Action) {
    match action {
        Action::Toggle => app.toggle_up_next(),
        Action::Song(id) => app.jump_to(id),
        Action::Play => app.jump_up_next(),
        Action::PlayNext => app.play_after_this(),
        Action::TakeOut => app.take_out_up_next(),
    }
}

/// `false`: a key for the player, which it has here too.
pub fn handle_key(app: &mut App, key: KeyEvent) -> bool {
    let Some(code) = command_key(key) else {
        return true;
    };
    match code {
        KeyCode::Esc | KeyCode::Char('w' | 'W' | 'q' | 'Q') => activate(app, Action::Toggle),
        KeyCode::Enter => activate(app, Action::Play),
        KeyCode::Delete => activate(app, Action::TakeOut),
        KeyCode::Char('a' | 'A' | 'u' | 'U') => activate(app, Action::PlayNext),
        KeyCode::Up | KeyCode::Char('k' | 'K') => app.move_up_next(-1),
        KeyCode::Down | KeyCode::Char('j' | 'J') => app.move_up_next(1),
        KeyCode::PageUp => app.move_up_next(-10),
        KeyCode::PageDown => app.move_up_next(10),
        KeyCode::Home => app.move_up_next(isize::MIN),
        KeyCode::End => app.move_up_next(isize::MAX),
        KeyCode::Left | KeyCode::Right => return false,
        KeyCode::Char(
            ' ' | 'n' | 'N' | 'p' | 'P' | 'x' | 'X' | 'r' | 'R' | 'l' | '+' | '=' | ']' | '}' | '-'
            | '[' | '{',
        ) => return false,
        _ => {}
    }
    true
}

/// How it goes on, in a few words.
fn state(app: &App) -> String {
    let queue = &app.queue;
    let left = queue.entries().len() - queue.position().map_or(0, |now| now + 1);
    let shuffle = if app.config.shuffle { " · shuffled" } else { "" };
    let then = match app.config.repeat {
        RepeatMode::Off => "",
        RepeatMode::All if app.config.shuffle => " · then all again, in a new order",
        RepeatMode::All => " · then from the top",
        RepeatMode::One => " · this song repeats",
    };
    match left {
        0 => format!(" the last song{shuffle}{then} "),
        1 => format!(" 1 song to come{shuffle}{then} "),
        left => format!(" {left} songs to come{shuffle}{then} "),
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let popup = super::centered_rect(90, 84, area);
    frame.render_widget(Clear, popup);
    let dim = Color::Rgb(159, 173, 194);
    let entries = app.queue.entries();
    let mut block = Block::default()
        .borders(Borders::ALL)
        .title(" Up next ")
        .border_style(Style::new().fg(Color::Rgb(83, 106, 127)));
    if !entries.is_empty() {
        block = block.title(Line::from(state(app)).style(Style::new().fg(dim)).right_aligned());
    }
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let [body, footer] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
    if entries.is_empty() {
        let text = "Nothing is queued. Play a song, and the rest of its list comes after it.";
        message(frame, body, text, dim);
    }

    let now = app.queue.position();
    let number_w = entries.len().to_string().len().max(2);
    let mut songs = Vec::new();
    for (index, row, style) in rows(app.up_next_row(), entries.len(), body) {
        let entry = &entries[index];
        let label = app.queued_label(entry);
        let duration = label.duration_ms.map_or_else(String::new, format_time_ms);
        let (number, color) = match now {
            Some(now) if index == now => ("▶".into(), Color::Cyan),
            Some(now) if index > now => ((index - now).to_string(), Color::Rgb(205, 212, 224)),
            _ => (String::new(), Color::Rgb(100, 108, 122)),
        };
        let used = number_w + 4 + usize::from(cells(&duration)) + 3;
        let width = usize::from(row.width).saturating_sub(used);
        let (title, artist) = title_and_artist(label.title, label.artist, width);
        let artist_color = if color == Color::Cyan || now.is_some_and(|now| index > now) {
            Color::Rgb(140, 149, 167)
        } else {
            color
        };
        let title_style = if Some(index) == now {
            Style::new().fg(color).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(color)
        };
        let line = Line::from(vec![
            Span::styled(format!(" {number:>number_w$}  "), Style::new().fg(artist_color)),
            Span::styled(title, title_style),
            Span::styled(artist, Style::new().fg(artist_color)),
            Span::styled(format!("  {duration}"), Style::new().fg(artist_color)),
        ]);
        frame.render_widget(Paragraph::new(line).style(style), row);
        songs.push((row, entry.id));
    }
    for (row, id) in songs {
        let action = HitAction::UpNext(Action::Song(id));
        app.hitboxes.register(row, body, action, HitLayer::Modal);
    }

    let mut button = 0;
    for (label, action) in [
        ("Enter Play", Action::Play),
        ("A Play next", Action::PlayNext),
        ("Del Take out", Action::TakeOut),
        ("Esc Close", Action::Toggle),
    ] {
        add_button(frame, &mut app.hitboxes, footer, &mut button, label, action);
    }
}
