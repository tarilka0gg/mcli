use crate::app::App;
use crate::app::playlists::Screen;
use crate::core::diagnostics::redact;
use crate::core::library::imported::{Counts, ImportedEntry, Resolution};
use crate::ui::hitboxes::{HitAction, HitLayer, HitboxRegistry};
use crate::ui::keymap::command_key;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Toggle,
    Import,
    Submit,
    Back,
    Playlist(usize),
    Entry(usize),
    PlayAll,
}

pub fn activate(app: &mut App, action: Action) {
    match action {
        Action::Toggle => app.toggle_playlists(),
        Action::Import => app.begin_playlist_import(),
        Action::Submit => app.submit_playlist_import(),
        Action::Back => app.cancel_or_back_playlists(),
        Action::Playlist(index) => {
            app.playlists.selection = index;
            app.open_selected_playlist();
        }
        Action::Entry(index) => app.playlists.entry = index,
        Action::PlayAll => {
            if let Some(Screen::Details(index)) = app.playlists.screen {
                app.play_imported_playlist(index, None);
            }
        }
    }
    app.hitboxes.invalidate();
}

pub fn handle_key(app: &mut App, key: KeyEvent) {
    let code = command_key(key);
    match (app.playlists.screen, code) {
        (_, Some(KeyCode::F(7))) => activate(app, Action::Toggle),
        (_, Some(KeyCode::Esc)) => activate(app, Action::Back),
        (Some(Screen::Input), Some(KeyCode::Enter)) => activate(app, Action::Submit),
        (Some(Screen::Input), _) => {
            if app.playlists.input.handle_key(key) {
                app.playlists.message = None;
            }
        }
        (Some(Screen::Browse), Some(KeyCode::Char('i' | 'I'))) => activate(app, Action::Import),
        (Some(Screen::Browse), Some(KeyCode::Enter)) => app.open_selected_playlist(),
        (Some(Screen::Details(index)), Some(KeyCode::Enter)) => {
            app.play_imported_playlist(index, Some(app.playlists.entry));
        }
        (Some(Screen::Details(_)), Some(KeyCode::F(5))) => activate(app, Action::PlayAll),
        (Some(Screen::Details(_)), Some(KeyCode::Char('a' | 'A'))) => app.play_imported_next(),
        (_, Some(KeyCode::Up | KeyCode::Char('k' | 'K'))) => app.playlists.move_selection(-1),
        (_, Some(KeyCode::Down | KeyCode::Char('j' | 'J'))) => app.playlists.move_selection(1),
        (_, Some(KeyCode::PageUp)) => app.playlists.move_selection(-10),
        (_, Some(KeyCode::PageDown)) => app.playlists.move_selection(10),
        (_, Some(KeyCode::Home)) => app.playlists.move_selection(isize::MIN),
        (_, Some(KeyCode::End)) => app.playlists.move_selection(isize::MAX),
        _ => {}
    }
    app.hitboxes.invalidate();
}

fn summary(total: usize, counts: Counts) -> String {
    format!(
        "Total {total}  ·  Local {}  ·  Skipped {}",
        counts.local, counts.missed
    )
}

fn original_label(entry: &ImportedEntry) -> String {
    let title = if entry.original.title.is_empty() {
        "Untitled"
    } else {
        &entry.original.title
    };
    let label = if entry.original.artist.is_empty() {
        title.into()
    } else {
        format!("{} · {title}", entry.original.artist)
    };
    redact(&label)
}

fn resolution(entry: &ImportedEntry) -> (&str, Color, String) {
    match &entry.resolution {
        Resolution::Local(path) => (
            "Local",
            Color::Green,
            redact(&crate::core::library::index::path_label(path)),
        ),
        Resolution::YouTube(_) => ("Skipped", Color::Yellow, "YouTube Music".into()),
        Resolution::Missed(reason) => ("Skipped", Color::Yellow, redact(reason)),
    }
}

pub(super) fn message(frame: &mut Frame, area: Rect, text: &str, color: Color) {
    frame.render_widget(
        Paragraph::new(text)
            .style(Style::new().fg(color))
            .wrap(Wrap { trim: true }),
        area,
    );
}

pub(super) fn rows(selected: usize, len: usize, viewport: Rect) -> impl Iterator<Item = (usize, Rect, Style)> {
    let capacity = usize::from(viewport.height);
    let offset = selected
        .saturating_sub(capacity / 2)
        .min(len.saturating_sub(capacity));
    (offset..len)
        .take(capacity)
        .enumerate()
        .map(move |(row, index)| {
            let area = Rect::new(viewport.x, viewport.y + row as u16, viewport.width, 1);
            let style = if index == selected {
                Style::new()
                    .bg(Color::Rgb(28, 38, 53))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            (index, area, style)
        })
}

pub(super) fn add_button(
    frame: &mut Frame,
    hitboxes: &mut HitboxRegistry,
    area: Rect,
    offset: &mut u16,
    label: &str,
    action: impl Into<HitAction>,
) {
    let position = Rect::new(
        area.x.saturating_add(*offset),
        area.y,
        super::icons::cells(label),
        1,
    )
    .intersection(area);
    frame.render_widget(
        Paragraph::new(label).style(Style::new().fg(Color::Cyan)),
        position,
    );
    hitboxes.register(
        position,
        area,
        action.into(),
        HitLayer::Modal,
    );
    *offset = offset.saturating_add(super::icons::cells(label) + 2);
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let state = &app.playlists;
    let Some(screen) = state.screen else { return };
    let popup = match screen {
        Screen::Input | Screen::Progress => super::centered_rect(86, 54, area),
        _ => super::centered_rect(90, 84, area),
    };
    frame.render_widget(Clear, popup);
    let title = match screen {
        Screen::Browse => " Playlists ",
        Screen::Input => " Import playlist ",
        Screen::Progress => " Import playlist ",
        Screen::Details(_) => " Import results ",
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .border_style(Style::new().fg(Color::Rgb(83, 106, 127)));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let [body, footer] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
    let dim = Color::Rgb(159, 173, 194);
    let hitboxes = &mut app.hitboxes;
    let mut button = 0;
    match screen {
        Screen::Browse => {
            let playlists = &state.store.playlists;
            if playlists.is_empty() {
                message(
                    frame,
                    body,
                    state.message.as_deref().unwrap_or(
                        "Imported playlists will appear here. Press I to import your first one.",
                    ),
                    dim,
                );
            }
            for (index, area, style) in rows(state.selection, playlists.len(), body) {
                let item = &playlists[index];
                let text = format!("{}  ·  {} tracks", redact(&item.name), item.entries.len());
                frame.render_widget(Paragraph::new(text).style(style), area);
                hitboxes.register(
                    area,
                    body,
                    HitAction::Playlists(Action::Playlist(index)),
                    HitLayer::Modal,
                );
            }
            add_button(
                frame,
                hitboxes,
                footer,
                &mut button,
                "I Import",
                Action::Import,
            );
            add_button(
                frame,
                hitboxes,
                footer,
                &mut button,
                "Esc Close",
                Action::Back,
            );
        }
        Screen::Input => {
            let [hint, input, status] = Layout::vertical([
                Constraint::Length(2),
                Constraint::Length(2),
                Constraint::Min(0),
            ])
            .areas(body);
            message(
                frame,
                hint,
                "Paste a Spotify link or a path to M3U, M3U8, CSV, TXT or JSON.",
                dim,
            );
            let (before, after) = state.input.visible_parts(input.width.saturating_sub(2));
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::raw("> "),
                    Span::raw(before),
                    Span::styled("▌", Style::new().fg(Color::Cyan)),
                    Span::raw(after),
                ])),
                input,
            );
            if let Some(text) = &state.message {
                message(frame, status, text, Color::Yellow);
            }
            add_button(
                frame,
                hitboxes,
                footer,
                &mut button,
                "Enter Import",
                Action::Submit,
            );
            add_button(
                frame,
                hitboxes,
                footer,
                &mut button,
                "Esc Back",
                Action::Back,
            );
        }
        Screen::Progress => {
            let [name, status] =
                Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(body);
            if let Some(job) = &state.job {
                let progress = job.progress.lock().unwrap().clone();
                let text = if state.cancelling {
                    "Cancelling import…".into()
                } else if progress.total == 0 {
                    "Reading track list…".into()
                } else {
                    format!(
                        "{}  ·  {}/{}",
                        redact(&progress.name),
                        progress.counts.total(),
                        progress.total
                    )
                };
                message(frame, name, &text, Color::White);
                if progress.total > 0 {
                    message(
                        frame,
                        status,
                        &summary(progress.total, progress.counts),
                        dim,
                    );
                }
            }
            add_button(
                frame,
                hitboxes,
                footer,
                &mut button,
                "Esc Cancel",
                Action::Back,
            );
            add_button(
                frame,
                hitboxes,
                footer,
                &mut button,
                "F7 Minimize",
                Action::Toggle,
            );
        }
        Screen::Details(index) => {
            let playlist = &state.store.playlists[index];
            let [name, counts, note, list, selected] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(2),
                Constraint::Length(if playlist.note.is_some() { 3 } else { 0 }),
                Constraint::Min(1),
                Constraint::Length(3),
            ])
            .areas(body);
            frame.render_widget(
                Paragraph::new(redact(&playlist.name))
                    .style(Style::new().add_modifier(Modifier::BOLD)),
                name,
            );
            message(
                frame,
                counts,
                &summary(playlist.entries.len(), playlist.counts()),
                dim,
            );
            if let Some(text) = &playlist.note {
                message(frame, note, text, Color::Yellow);
            }
            for (index, area, style) in rows(state.entry, playlist.entries.len(), list) {
                let entry = &playlist.entries[index];
                let (label, color, _) = resolution(entry);
                let line = Line::from(vec![
                    Span::styled(format!("{label:<8} "), Style::new().fg(color)),
                    Span::raw(original_label(entry)),
                ]);
                frame.render_widget(Paragraph::new(line).style(style), area);
                hitboxes.register(
                    area,
                    list,
                    HitAction::Playlists(Action::Entry(index)),
                    HitLayer::Modal,
                );
            }
            if let Some(entry) = playlist.entries.get(state.entry) {
                let (label, color, detail) = resolution(entry);
                let album = if entry.original.album.is_empty() {
                    String::new()
                } else {
                    format!("  ·  Album {}", redact(&entry.original.album))
                };
                let text = format!(
                    "{}/{}  ·  {label} · {detail}{album}",
                    state.entry + 1,
                    playlist.entries.len()
                );
                message(
                    frame,
                    selected,
                    state.message.as_deref().unwrap_or(&text),
                    color,
                );
            }
            add_button(
                frame,
                hitboxes,
                footer,
                &mut button,
                "F5 Play all",
                Action::PlayAll,
            );
            add_button(
                frame,
                hitboxes,
                footer,
                &mut button,
                "Esc Back",
                Action::Back,
            );
            message(
                frame,
                Rect::new(
                    footer.x.saturating_add(button),
                    footer.y,
                    footer.width.saturating_sub(button),
                    1,
                ),
                "Enter play from selected · A play next",
                dim,
            );
        }
    }
}
