use crate::app::App;
use crate::app::local::LocalView;
use crate::core::media_controls::Command;
use crate::core::types::{PlayerView, SourceTab};
use crate::ui::hitboxes::HitAction;
use crate::ui::keymap::{command_key, is_quit_shortcut};
use crate::ui::settings::{self, SettingsAction};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MediaKeyCode, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::layout::Position;

pub fn handle_event(app: &mut App, evt: Event) {
    match evt {
        Event::Key(KeyEvent {
            code: KeyCode::Media(code),
            kind: KeyEventKind::Press,
            ..
        }) => {
            let command = match code {
                MediaKeyCode::PlayPause => Some(Command::TogglePlayPause),
                MediaKeyCode::Play => Some(Command::Play),
                MediaKeyCode::Pause => Some(Command::Pause),
                MediaKeyCode::TrackNext => Some(Command::Next),
                MediaKeyCode::TrackPrevious => Some(Command::Previous),
                MediaKeyCode::Stop => Some(Command::Stop),
                MediaKeyCode::FastForward => Some(Command::SeekRelative(10_000)),
                MediaKeyCode::Rewind => Some(Command::SeekRelative(-10_000)),
                _ => None,
            };
            if let Some(command) = command {
                app.media_command(command);
            }
        }
        Event::Key(KeyEvent {
            code: KeyCode::Media(_),
            ..
        }) => {}
        Event::Key(key) if key.kind != KeyEventKind::Release => handle_key(app, key),
        Event::Resize(..) => {
            app.hitboxes.invalidate();
            app.graphics.resize();
        }
        Event::Mouse(mouse) => handle_mouse(app, mouse),
        Event::Paste(text) => {
            if let Some(dialog) = &mut app.lyrics_attachment {
                dialog.paste(&text);
            } else if let Some(crate::app::sc::ScAuthDialog::TokenInput { input, .. }) =
                &mut app.sc.auth_dialog
            {
                input.insert(&text);
            } else if let Some(input) = spotify_input(app) {
                input.insert(text.trim());
            } else if let Some(input) = subsonic_input(app) {
                input.insert(text.trim());
            } else if let Some(input) = youtube_input(app) {
                input.insert(text.trim());
            } else if let Some(edit) = app.settings.edit.as_mut() {
                edit.input.insert(&text);
            } else if app.show_folder_picker {
                app.folder_input.insert(&text);
            } else if app.playlists.screen == Some(crate::app::playlists::Screen::Input) {
                app.playlists.input.insert(&text);
                app.playlists.message = None;
            } else if app.search_focused && !app.has_modal() {
                app.search_field_mut().insert(&text);
                refresh_local_search(app);
            }
        }
        _ => {}
    }
}

fn refresh_local_search(app: &mut App) {
    if app.active_tab == SourceTab::Local {
        app.rebuild_library_view();
    }
}

fn handle_key(app: &mut App, key: KeyEvent) {
    if app.show_folder_picker {
        app.folder_input.handle_key(key);
    }

    if is_quit_shortcut(key) {
        app.media_command(Command::Quit);
        return;
    }

    if app.lyrics_attachment.is_some() {
        super::lyrics_attachment::handle_key(app, key);
        return;
    }

    if app.settings.edit.is_some() {
        settings::handle_edit(app, key);
        return;
    }

    if app.show_folder_picker {
        match command_key(key) {
            Some(KeyCode::Esc) => {
                app.close_folder_picker();
            }
            Some(KeyCode::Up) => {
                app.folder_preset_idx = app.folder_preset_idx.saturating_sub(1);
                if let Some((_, p)) = app.folder_presets.get(app.folder_preset_idx) {
                    app.folder_input.set(&p.to_string_lossy());
                }
            }
            Some(KeyCode::Down) => {
                if !app.folder_presets.is_empty() {
                    app.folder_preset_idx =
                        (app.folder_preset_idx + 1).min(app.folder_presets.len() - 1);
                    if let Some((_, p)) = app.folder_presets.get(app.folder_preset_idx) {
                        app.folder_input.set(&p.to_string_lossy());
                    }
                }
            }
            Some(KeyCode::Enter) => {
                let raw = app.folder_input.path_on_submit();
                let target = if !raw.is_empty() {
                    crate::config::expand_user_path(raw)
                } else if let Some((_, p)) = app.folder_presets.get(app.folder_preset_idx) {
                    p.clone()
                } else {
                    return;
                };
                app.set_library_folder(target);
            }
            _ => {}
        }
        return;
    }

    if app.sc.auth_dialog.is_some() {
        handle_sc_auth_key(app, key);
        app.hitboxes.invalidate();
        return;
    }

    if app.spotify.dialog.is_some() {
        handle_spotify_key(app, key);
        app.hitboxes.invalidate();
        return;
    }

    if app.yt.dialog.is_some() {
        handle_youtube_key(app, key);
        app.hitboxes.invalidate();
        return;
    }

    if app.sub.dialog.is_some() {
        handle_subsonic_key(app, key);
        app.hitboxes.invalidate();
        return;
    }

    if app.show_settings {
        if let Some(code) = command_key(key) {
            let action = match code {
                KeyCode::Esc | KeyCode::Char('o' | 'O' | 'q' | 'Q') => Some(SettingsAction::Close),
                KeyCode::Char('c' | 'C') => Some(SettingsAction::LibraryFolder),
                KeyCode::Char('a' | 'A') => Some(SettingsAction::Icons),
                KeyCode::Enter => Some(settings::focused(app)),
                _ => None,
            };
            if let Some(action) = action {
                settings::activate(app, action);
            } else {
                match code {
                    KeyCode::BackTab => settings::move_focus(app, -1, true),
                    KeyCode::Tab => settings::move_focus(
                        app,
                        if key.modifiers.contains(KeyModifiers::SHIFT) {
                            -1
                        } else {
                            1
                        },
                        true,
                    ),
                    KeyCode::Down | KeyCode::Char('j' | 'J') => settings::move_focus(app, 1, false),
                    KeyCode::Up | KeyCode::Char('k' | 'K') => settings::move_focus(app, -1, false),
                    KeyCode::Left => settings::adjust_eq(app, -1),
                    KeyCode::Right => settings::adjust_eq(app, 1),
                    _ => {}
                }
            }
        }
        return;
    }

    if app.playlists.screen.is_some() {
        super::playlists::handle_key(app, key);
        return;
    }

    if app.up_next.open && super::up_next::handle_key(app, key) {
        return;
    }

    let code = command_key(key);
    if app.search_focused {
        if app.search_field_mut().handle_key(key) {
            refresh_local_search(app);
        }
        match code {
            Some(KeyCode::Esc) => app.search_focused = false,
            Some(KeyCode::Enter) => app.submit_search(),
            _ => {}
        }
        return;
    }

    if key.code == KeyCode::Delete
        && key.kind == KeyEventKind::Press
        && key.modifiers == KeyModifiers::CONTROL
        && !app.show_help
    {
        app.delete_song(true);
        return;
    }
    let Some(code) = code else {
        return;
    };
    if app.show_help {
        if matches!(code, KeyCode::Esc | KeyCode::Char('?' | ',' | 'q' | 'Q')) {
            app.show_help = false;
            app.hitboxes.invalidate();
        }
        return;
    }

    if code == KeyCode::F(7) {
        app.toggle_playlists();
        return;
    }

    if app.active_tab == SourceTab::Local && app.view_mode == PlayerView::Split {
        match code {
            KeyCode::F(n @ 1..=4) => {
                app.switch_local_view(LocalView::ALL[usize::from(n - 1)]);
                return;
            }
            KeyCode::F(5) => {
                app.play_local_folder();
                return;
            }
            _ => {}
        }
    }

    if app.active_tab == SourceTab::SoundCloud && app.view_mode == PlayerView::Split {
        match code {
            KeyCode::F(n @ 1..=3) => {
                app.set_sc_section(crate::core::sc::model::ScSection::ALL[usize::from(n - 1)]);
                return;
            }
            KeyCode::F(5) => {
                app.sc_refresh();
                return;
            }
            _ => {}
        }
    }

    if app.active_tab == SourceTab::Spotify && app.view_mode == PlayerView::Split {
        match code {
            KeyCode::F(n @ 1..=3) => {
                app.set_spotify_section(crate::core::sc::model::ScSection::ALL[usize::from(n - 1)]);
                return;
            }
            KeyCode::F(5) => {
                app.spotify_refresh();
                return;
            }
            _ => {}
        }
    }

    if app.active_tab == SourceTab::YouTube && app.view_mode == PlayerView::Split {
        match code {
            KeyCode::F(n @ 1..=3) => {
                app.set_youtube_section(crate::core::sc::model::ScSection::ALL[usize::from(n - 1)]);
                return;
            }
            KeyCode::F(5) => {
                app.youtube_refresh();
                return;
            }
            _ => {}
        }
    }

    if app.active_tab == SourceTab::Subsonic
        && app.view_mode == PlayerView::Split
        && let KeyCode::F(number) = code
    {
        use crate::app::subsonic::Section;
        if number == 5 {
            app.subsonic_refresh();
            return;
        }
        if let Some(section) = Section::ALL.into_iter().find(|section| section.key() == number) {
            app.set_subsonic_section(section);
            return;
        }
    }

    match code {
        KeyCode::Char('q') | KeyCode::Char('Q') => app.should_quit = true,
        KeyCode::Char('?' | ',') => {
            app.show_help = true;
            app.hitboxes.invalidate();
        }
        KeyCode::Char('o') | KeyCode::Char('O') => app.open_settings(),
        KeyCode::Char('t' | 'T') => app.open_lyrics_attachment(),
        KeyCode::Char('/' | '.') => {
            app.show_split();
            app.search_focused = true;
        }
        KeyCode::Esc => {
            if app.view_mode != PlayerView::Split {
                app.show_split();
            } else if app.active_tab == SourceTab::SoundCloud
                && app.sc.section == crate::core::sc::model::ScSection::Playlists
                && app.sc.open_playlist.is_some()
            {
                app.sc_back();
            } else if app.active_tab == SourceTab::Spotify
                && app.spotify.section == crate::core::sc::model::ScSection::Playlists
                && app.spotify.open.is_some()
            {
                app.spotify_back();
            } else if app.active_tab == SourceTab::YouTube
                && app.yt.section == crate::core::sc::model::ScSection::Playlists
                && app.yt.open.is_some()
            {
                app.youtube_back();
            } else if app.active_tab == SourceTab::Subsonic && app.subsonic_back() {
            } else if !app.search_field().as_str().is_empty() {
                app.search_field_mut().clear();
                refresh_local_search(app);
            }
        }
        KeyCode::Tab | KeyCode::Char('f') | KeyCode::Char('F') => app.cycle_player_view(),
        KeyCode::Char(' ') => app.toggle_pause(),
        KeyCode::Enter => {
            if app.view_mode == PlayerView::Split {
                app.play_current_tab_selection();
            }
        }
        KeyCode::Backspace => {
            if app.view_mode == PlayerView::Split {
                match app.active_tab {
                    SourceTab::Local => app.go_up_local(),
                    SourceTab::SoundCloud => app.sc_back(),
                    SourceTab::Spotify => app.spotify_back(),
                    SourceTab::YouTube => app.youtube_back(),
                    SourceTab::Subsonic => {
                        app.subsonic_back();
                    }
                }
            }
        }
        KeyCode::Down | KeyCode::Char('j' | 'J') => {
            if app.view_mode != PlayerView::Split {
                app.scroll_lyrics(1);
            } else {
                app.move_active_list(1);
            }
        }
        KeyCode::Up | KeyCode::Char('k' | 'K') => {
            if app.view_mode != PlayerView::Split {
                app.scroll_lyrics(-1);
            } else {
                app.move_active_list(-1);
            }
        }
        KeyCode::PageDown => app.move_active_list(15),
        KeyCode::PageUp => app.move_active_list(-15),
        KeyCode::Home => {
            app.hitboxes.invalidate();
            match app.active_tab {
                SourceTab::Local => app.selected_idx = 0,
                SourceTab::SoundCloud => app.sc.selected = 0,
                SourceTab::Spotify => app.spotify.selected = 0,
                SourceTab::YouTube => app.yt.selected = 0,
                SourceTab::Subsonic => app.sub.shown_mut().selected = 0,
            }
        }
        KeyCode::End => {
            app.hitboxes.invalidate();
            match app.active_tab {
                SourceTab::Local if !app.local_rows.is_empty() => {
                    app.selected_idx = app.local_rows.len() - 1;
                }
                SourceTab::SoundCloud if app.sc.visible_len() > 0 => {
                    app.sc.selected = app.sc.visible_len() - 1;
                }
                SourceTab::Spotify => app.move_spotify_selection(isize::MAX),
                SourceTab::YouTube => app.move_youtube_selection(isize::MAX),
                SourceTab::Subsonic => app.move_subsonic_selection(isize::MAX),
                _ => {}
            }
        }
        KeyCode::Right => {
            if key.modifiers.contains(KeyModifiers::SHIFT) {
                app.next_track();
            } else {
                app.seek_relative_ms(10_000);
            }
        }
        KeyCode::Left => {
            if key.modifiers.contains(KeyModifiers::SHIFT) {
                app.prev_track();
            } else {
                app.seek_relative_ms(-10_000);
            }
        }
        KeyCode::Char('n') | KeyCode::Char('N') => app.next_track(),
        KeyCode::Char('c' | 'C') => app.go_to_playing(),
        KeyCode::Char('w' | 'W') => app.toggle_up_next(),
        KeyCode::Char('a' | 'A') => app.play_selected_next(),
        KeyCode::Char('p') | KeyCode::Char('P') => app.prev_track(),
        KeyCode::Char('+' | '=' | ']' | '}') => app.adjust_volume(0.05),
        KeyCode::Char('-' | '[' | '{') => app.adjust_volume(-0.05),
        KeyCode::Char('z') | KeyCode::Char('Z') => app.cycle_art_scale(),
        KeyCode::Char('x') | KeyCode::Char('X') => app.toggle_shuffle(),
        KeyCode::Char('l') => app.toggle_loop(),
        KeyCode::Char('r') | KeyCode::Char('R') => app.cycle_repeat(),
        KeyCode::Char('v') | KeyCode::Char('V') => app.cycle_cover_mode(),
        KeyCode::Char('g') | KeyCode::Char('G') => app.cycle_glyph_palette(),
        KeyCode::Char('h' | 'H') => app.toggle_zen_hands(),
        KeyCode::Char('e') | KeyCode::Char('E') => app.cycle_visualizer_mode(),
        KeyCode::Char('d') | KeyCode::Char('D') if app.active_tab == SourceTab::SoundCloud => {
            app.sync_soundcloud()
        }
        KeyCode::Char('L') if app.active_tab == SourceTab::SoundCloud => {
            app.open_sc_auth_dialog();
        }
        KeyCode::Char('L') if app.active_tab == SourceTab::Spotify => app.open_spotify_dialog(),
        KeyCode::Char('L') if app.active_tab == SourceTab::YouTube => app.open_youtube_dialog(),
        KeyCode::Char('L') if app.active_tab == SourceTab::Subsonic => app.open_subsonic_dialog(),
        KeyCode::Char('y' | 'Y') => app.another_version(),
        KeyCode::Delete if key.modifiers.is_empty() => app.delete_song(false),
        KeyCode::Char('u') => app.song_to_top(),
        KeyCode::Char('s') => app.cycle_sort(false),
        KeyCode::Char('S') => app.cycle_sort(true),
        KeyCode::Char(number @ '1'..='5') => {
            app.switch_to_tab_number(usize::from(number as u8 - b'1'));
        }
        _ => {}
    }
}

fn handle_sc_auth_key(app: &mut App, key: KeyEvent) {
    if let Some(crate::app::sc::ScAuthDialog::TokenInput { input, .. }) = &mut app.sc.auth_dialog {
        input.handle_key(key);
    }
    let account_menu = matches!(
        app.sc.auth_dialog,
        Some(crate::app::sc::ScAuthDialog::AccountMenu)
    );
    match command_key(key) {
        Some(KeyCode::Esc) => app.close_sc_auth_dialog(),
        // Enter in the account box only closes it; signing out needs its own key
        // so a stray L + Enter can't delete the saved token.
        Some(KeyCode::Enter) if account_menu => app.close_sc_auth_dialog(),
        Some(KeyCode::Char('X')) if account_menu => app.submit_sc_auth_dialog(),
        Some(KeyCode::Enter) => app.submit_sc_auth_dialog(),
        _ => {}
    }
}

fn spotify_input(app: &mut App) -> Option<&mut super::text_input::TextField> {
    use crate::app::spotify::SpotifyDialog;
    match app.spotify.dialog.as_mut()? {
        SpotifyDialog::ClientId { input, .. } | SpotifyDialog::SoloistKey { input, .. } => {
            Some(input)
        }
        SpotifyDialog::Waiting { .. } | SpotifyDialog::Account => None,
    }
}

fn handle_spotify_key(app: &mut App, key: KeyEvent) {
    let typing = spotify_input(app).map(|input| input.handle_key(key)).is_some();
    match command_key(key) {
        Some(KeyCode::Esc) => app.close_spotify_dialog(),
        Some(KeyCode::Enter) => app.submit_spotify_dialog(),
        // its own key, as with SoundCloud: a stray Enter must not sign out
        Some(KeyCode::Char('X'))
            if !typing
                && matches!(
                    app.spotify.dialog,
                    Some(crate::app::spotify::SpotifyDialog::Account)
                ) =>
        {
            app.sign_out_of_spotify();
        }
        _ => {}
    }
}

fn subsonic_input(app: &mut App) -> Option<&mut super::text_input::TextField> {
    use crate::app::subsonic::SubDialog;
    match app.sub.dialog.as_mut()? {
        SubDialog::SignIn { fields, focus, busy: false, .. } => Some(&mut fields[*focus]),
        _ => None,
    }
}

fn handle_subsonic_key(app: &mut App, key: KeyEvent) {
    use crate::app::subsonic::{FIELDS, SubDialog};
    if let Some(input) = subsonic_input(app) {
        input.handle_key(key);
    }
    let code = command_key(key);
    let step = match code {
        Some(KeyCode::Down | KeyCode::Tab) if !key.modifiers.contains(KeyModifiers::SHIFT) => 1,
        Some(KeyCode::Up | KeyCode::BackTab | KeyCode::Tab) => FIELDS - 1,
        _ => 0,
    };
    if let Some(SubDialog::SignIn { focus, busy: false, .. }) = &mut app.sub.dialog {
        *focus = (*focus + step) % FIELDS;
    }
    let account = matches!(app.sub.dialog, Some(SubDialog::Account));
    match code {
        Some(KeyCode::Esc) => app.close_subsonic_dialog(),
        Some(KeyCode::Enter) => app.submit_subsonic_dialog(),
        Some(KeyCode::Char('X')) if account => app.sign_out_of_subsonic(),
        _ => {}
    }
}

fn youtube_input(app: &mut App) -> Option<&mut super::text_input::TextField> {
    use crate::app::youtube::YtDialog;
    match app.yt.dialog.as_mut()? {
        YtDialog::Source { found, selected, input, busy: false, .. } if *selected == found.len() => {
            Some(input)
        }
        _ => None,
    }
}

fn handle_youtube_key(app: &mut App, key: KeyEvent) {
    use crate::app::youtube::YtDialog;
    if let Some(input) = youtube_input(app) {
        input.handle_key(key);
    }
    let account = matches!(app.yt.dialog, Some(YtDialog::Account));
    match command_key(key) {
        Some(KeyCode::Esc) => app.close_youtube_dialog(),
        Some(KeyCode::Enter) => app.submit_youtube_dialog(),
        Some(KeyCode::Up) => app.move_youtube_dialog(-1),
        Some(KeyCode::Down) => app.move_youtube_dialog(1),
        Some(KeyCode::Char('X')) if account => app.sign_out_of_youtube(),
        _ => {}
    }
}

fn handle_mouse(app: &mut App, mouse: MouseEvent) {
    if app.settings.edit.is_some() || app.lyrics_attachment.is_some() {
        return;
    }
    let point = Position::new(mouse.column, mouse.row);
    let modal = app.has_modal();
    app.hitboxes.point_at(point);
    if !app.hitboxes.is_current(point, modal) {
        return;
    }

    let scroll = match mouse.kind {
        MouseEventKind::ScrollUp => -1,
        MouseEventKind::ScrollDown => 1,
        _ => 0,
    };
    let target = app.hitboxes.hit(point, modal).cloned();
    if modal && scroll != 0 {
        if app.playlists.screen.is_some() && !app.show_folder_picker {
            app.playlists.move_selection(scroll * 3);
            app.hitboxes.invalidate();
            return;
        }
        if app.up_next.open {
            app.move_up_next(scroll * 3);
            return;
        }
        if let Some(target) = target
            && matches!(
                target.action,
                HitAction::SettingsViewport | HitAction::Settings(_)
            )
            && target.action != HitAction::Settings(SettingsAction::Close)
        {
            settings::scroll(app, scroll * 3);
        } else {
            app.hitboxes.invalidate();
        }
        return;
    }

    if !modal && mouse.kind == MouseEventKind::Down(MouseButton::Left) {
        app.search_focused = false;
    }
    let Some(target) = target else { return };
    if scroll != 0 {
        match target.action {
            HitAction::Volume => app.adjust_volume(-0.05 * scroll as f32),
            HitAction::TrackList => app.move_active_list(scroll * 3),
            _ => {}
        }
        app.hitboxes.invalidate();
    } else if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
        match target.action {
            HitAction::Settings(action) => settings::activate(app, action),
            HitAction::Back10 => app.seek_relative_ms(-10_000),
            HitAction::Previous => app.prev_track(),
            HitAction::PlayPause => app.toggle_pause(),
            HitAction::Next => app.next_track(),
            HitAction::Forward10 => app.seek_relative_ms(10_000),
            HitAction::Shuffle => app.toggle_shuffle(),
            HitAction::Repeat => app.cycle_repeat(),
            HitAction::CoverMode => app.cycle_cover_mode(),
            HitAction::GlyphMode => app.cycle_glyph_palette(),
            HitAction::ToggleZenHands => app.toggle_zen_hands(),
            HitAction::Visualizer => app.cycle_visualizer_mode(),
            HitAction::PlayerView => app.cycle_player_view(),
            HitAction::Progress => {
                if let Some(duration) = app.snapshot.duration_ms {
                    let relative =
                        f64::from(point.x - target.rect.x) / f64::from(target.rect.width);
                    app.seek_to_ms((duration as f64 * relative) as u64);
                }
            }
            HitAction::Tab(tab) => app.switch_tab(tab),
            HitAction::ListSection(section) if app.active_tab == SourceTab::Spotify => {
                app.set_spotify_section(section)
            }
            HitAction::ListSection(section) if app.active_tab == SourceTab::YouTube => {
                app.set_youtube_section(section)
            }
            HitAction::ListSection(section) => app.set_sc_section(section),
            HitAction::ServerSection(section) => app.set_subsonic_section(section),
            HitAction::LocalTab(view) => app.switch_local_view(view),
            HitAction::LocalBreadcrumb(depth) => app.go_to_local_depth(depth),
            HitAction::PlayFolder => app.play_local_folder(),
            HitAction::Playlists(action) => super::playlists::activate(app, action),
            HitAction::UpNext(action) => super::up_next::activate(app, action),
            HitAction::Search => app.search_focused = true,
            HitAction::Sort => app.cycle_sort(false),
            HitAction::TrackList => app.click_active_list_row(usize::from(point.y - target.rect.y)),
            HitAction::Volume | HitAction::SettingsViewport => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::types::VisualizerMode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn press(app: &mut App, code: KeyCode) {
        handle_event(app, Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    #[test]
    fn media_keys_use_transport_even_with_a_focused_form() {
        use crate::core::queue::QueueSource;
        use crate::core::types::{AudioCommand, TransportState};
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        app.show_folder_picker = true;
        app.snapshot.state = TransportState::Playing;
        press(&mut app, KeyCode::Media(MediaKeyCode::Play));
        let toggle = KeyCode::Media(MediaKeyCode::PlayPause);
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            handle_event(
                &mut app,
                Event::Key(KeyEvent::new_with_kind(toggle, KeyModifiers::NONE, kind)),
            );
        }
        assert!(audio.try_recv().is_err());
        press(&mut app, toggle);
        assert!(matches!(
            audio.try_recv().unwrap(),
            AudioCommand::SetPaused(true)
        ));
        app.snapshot.state = TransportState::Paused;
        press(&mut app, KeyCode::Media(MediaKeyCode::Pause));
        assert!(audio.try_recv().is_err());
        press(&mut app, KeyCode::Media(MediaKeyCode::Play));
        assert!(matches!(
            audio.try_recv().unwrap(),
            AudioCommand::SetPaused(false)
        ));
        app.queue.replace(
            vec![(1, QueueSource::Local), (2, QueueSource::Local)],
            0,
        );
        press(&mut app, KeyCode::Media(MediaKeyCode::TrackNext));
        assert_eq!(app.queue.position(), Some(1));
        press(&mut app, KeyCode::Media(MediaKeyCode::TrackPrevious));
        assert_eq!(app.queue.position(), Some(0));
        assert!(app.show_folder_picker);
    }

    fn click(app: &mut App, action: HitAction) {
        let rect = app.hitboxes.target(&action).unwrap().rect;
        handle_event(
            app,
            Event::Mouse(MouseEvent {
                column: rect.x,
                row: rect.y,
                kind: MouseEventKind::Down(MouseButton::Left),
                modifiers: KeyModifiers::NONE,
            }),
        );
    }

    #[test]
    fn repeated_source_keys_keep_the_current_list_search_and_layout() {
        let (mut app, _, _) = App::for_test(AppConfig::default());
        for (key, tab) in [
            ('1', SourceTab::Local),
            ('2', SourceTab::SoundCloud),
        ] {
            press(&mut app, KeyCode::Char(key));
            press(&mut app, KeyCode::Tab);
            app.search_field_mut().set("fixture search");
            app.selected_idx = 7;
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                handle_event(
                    &mut app,
                    Event::Key(KeyEvent::new_with_kind(
                        KeyCode::Char(key),
                        KeyModifiers::NONE,
                        kind,
                    )),
                );
            }
            assert_eq!(app.active_tab, tab);
            assert_eq!(app.view_mode, PlayerView::CoverLyrics);
            assert_eq!(app.search_field().as_str(), "fixture search");
            assert_eq!(app.selected_idx, 7);
            app.search_focused = true;
            app.switch_tab(tab);
            assert!(app.search_focused);
            app.search_focused = false;
        }
    }

    #[test]
    fn tab_f_russian_f_and_click_follow_the_same_view_cycle() {
        let (mut app, _commands, _events) = App::for_test(AppConfig::default());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let moves = [
            (KeyCode::Tab, PlayerView::CoverLyrics),
            (KeyCode::Char('f'), PlayerView::SideLyrics),
            (KeyCode::Char('А'), PlayerView::CoverOnly),
            (KeyCode::Char('F'), PlayerView::Split),
        ];
        for (code, expected) in moves {
            press(&mut app, code);
            assert_eq!(app.view_mode, expected);
        }
        for (_, expected) in moves {
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            click(&mut app, HitAction::PlayerView);
            assert_eq!(app.view_mode, expected);
        }
    }

    #[test]
    fn e_and_button_share_visualizer_cycle_and_shift_l_has_no_action() {
        let mut config = AppConfig::default();
        config.visualizer_mode = VisualizerMode::Off;
        let (mut app, _commands, _events) = App::for_test(config);
        press(&mut app, KeyCode::Char('E'));
        assert_eq!(app.config.visualizer_mode, VisualizerMode::Bars);
        press(&mut app, KeyCode::Char('У'));
        assert_eq!(app.config.visualizer_mode, VisualizerMode::Perimeter);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        click(&mut app, HitAction::Visualizer);
        assert_eq!(app.config.visualizer_mode, VisualizerMode::Off);

        for view in [
            PlayerView::Split,
            PlayerView::CoverLyrics,
            PlayerView::SideLyrics,
            PlayerView::CoverOnly,
        ] {
            app.view_mode = view;
            let config = app.config.clone();
            // shift+l is the SoundCloud login: nothing on the local tab
            for unused in ['L', 'Д'] {
                press(&mut app, KeyCode::Char(unused));
                assert_eq!(app.view_mode, view);
                assert_eq!(app.config, config);
                assert!(!app.show_help && !app.show_settings && !app.search_focused);
            }
        }
    }

    #[test]
    fn l_loops_the_track_and_gives_back_the_old_repeat_mode() {
        use crate::core::types::RepeatMode;
        let mut config = AppConfig::default();
        config.repeat = RepeatMode::All;
        let (mut app, _commands, _events) = App::for_test(config);
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.config.repeat, RepeatMode::One);
        press(&mut app, KeyCode::Char('д'));
        assert_eq!(app.config.repeat, RepeatMode::All);
        let shuffle = app.config.shuffle;
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.config.shuffle, !shuffle);
    }

    #[test]
    fn z_steps_the_ascii_size_and_wraps() {
        let (mut app, _commands, _events) = App::for_test(AppConfig::default());
        let mut seen = vec![app.config.art_scale];
        for _ in 0..5 {
            press(&mut app, KeyCode::Char('z'));
            seen.push(app.config.art_scale);
        }
        assert_eq!(seen, [1.0, 2.0, 3.0, 4.0, 5.0, 1.0]);
    }

    #[test]
    fn escape_closes_the_top_layer_and_returns_each_zen_view_directly_to_split() {
        let (mut app, _commands, _events) = App::for_test(AppConfig::default());
        for view in [
            PlayerView::CoverLyrics,
            PlayerView::SideLyrics,
            PlayerView::CoverOnly,
        ] {
            app.view_mode = view;
            app.show_settings = true;
            app.show_folder_picker = true;
            press(&mut app, KeyCode::Esc);
            assert!(!app.show_folder_picker && app.show_settings);
            assert_eq!(app.view_mode, view);
            press(&mut app, KeyCode::Esc);
            assert!(!app.show_settings);
            assert_eq!(app.view_mode, view);
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.view_mode, PlayerView::Split);
        }
        app.search_focused = true;
        press(&mut app, KeyCode::Esc);
        assert!(!app.search_focused);
    }
}

#[cfg(test)]
mod local_tests {
    use super::*;
    use crate::app::local::{EntryStatus, LocalLocation};
    use crate::config::AppConfig;
    use crate::core::library::{
        LibraryEvent, ScanBatch, ScanUpdate, stable_track_id, tests::TestLibrary,
    };
    use crate::core::types::{AudioCommand, AudioEvent, SortDir, SortField, TrackSource};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::fs;

    fn press(app: &mut App, key: KeyCode) {
        handle_event(app, Event::Key(KeyEvent::new(key, KeyModifiers::NONE)));
    }

    fn click(app: &mut App, action: HitAction, offset: usize) {
        let rect = app.hitboxes.target(&action).unwrap().rect;
        assert!(offset < rect.height as usize);
        handle_event(
            app,
            Event::Mouse(MouseEvent {
                column: rect.right() - 1,
                row: rect.y + offset as u16,
                kind: MouseEventKind::Down(MouseButton::Left),
                modifiers: KeyModifiers::NONE,
            }),
        );
    }

    fn batch(app: &mut App, batch: ScanBatch) {
        let (tx, rx) = crossbeam_channel::bounded(1);
        tx.send(LibraryEvent {
            generation: 0,
            update: ScanUpdate::Batch(batch),
        })
        .unwrap();
        app.library_rx = rx;
        app.tick(0.0);
    }

    #[test]
    fn folders_support_six_levels_parent_actions_breadcrumbs_and_recursive_play() {
        let fixture = TestLibrary::new();
        let music = fixture.0.join("Музыка");
        let deep = "Музыка/01 длинное имя/02 очень длинное имя/03 уровень/04 уровень/05 уровень/06 уровень";
        let last = fixture.track(&format!("{deep}/last.mp3"));
        let top = fixture.track("Музыка/z.mp3");
        let pending = fixture.track("Музыка/00 появляется перед выбранной папкой/other.mp3");
        let mut config = AppConfig::default();
        config.shuffle = true;
        config.sort_field = SortField::Title;
        config.sort_dir = SortDir::Desc;
        let (mut app, audio, _) = App::for_test(config);
        app.roots = vec![music.clone()];
        batch(
            &mut app,
            ScanBatch {
                tracks: vec![top.clone(), last.clone()],
                ..ScanBatch::default()
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        for view in LocalView::ALL {
            assert!(app.hitboxes.target(&HitAction::LocalTab(view)).is_some());
        }
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("F1 All tracks"));
        assert!(screen.contains("F4 Playlists"));
        click(&mut app, HitAction::LocalTab(LocalView::Folders), 0);
        assert_eq!(app.visible_ids, [top.id]);
        let first = app.local_rows[app.selected_idx].key.clone();
        let old_index = app.selected_idx;
        batch(
            &mut app,
            ScanBatch {
                tracks: vec![pending.clone()],
                ..ScanBatch::default()
            },
        );
        assert!(app.selected_idx > old_index);
        assert_eq!(app.local_rows[app.selected_idx].key, first);

        let mut current = music.clone();
        for name in deep.split('/').skip(1) {
            press(&mut app, KeyCode::Enter);
            current.push(name);
            assert_eq!(
                app.local.location(),
                Some(&LocalLocation::Folder(current.clone()))
            );
        }
        assert_eq!(app.local.depth(), 6);
        assert_eq!(app.visible_ids, [last.id]);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        click(&mut app, HitAction::TrackList, 1);
        let AudioCommand::Open { playable, .. } = audio.try_recv().unwrap() else {
            panic!("track not opened")
        };
        assert_eq!(playable.track_id, last.id);

        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Enter); // ..
        assert_eq!(app.local.depth(), 5);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.local.depth(), 4);
        // Jump from the fourth subfolder to the first folder playlist.
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        click(&mut app, HitAction::LocalBreadcrumb(1), 0);
        assert_eq!(app.local.depth(), 1);
        assert_eq!(
            app.local.location(),
            Some(&LocalLocation::Folder(
                music.join(deep.split('/').nth(1).unwrap())
            ))
        );
        assert!(app.visible_ids.is_empty());
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        click(&mut app, HitAction::PlayFolder, 0);
        assert_eq!(app.queue.track_ids(), [last.id]);
        assert_eq!(app.queue.position(), Some(0));
        let AudioCommand::Open { playable, .. } = audio.try_recv().unwrap() else {
            panic!("folder not opened")
        };
        assert_eq!(playable.track_id, last.id);
        press(&mut app, KeyCode::F(5));
        assert_eq!(app.queue.track_ids(), [last.id]);
    }

    #[test]
    fn local_search_is_per_view_and_cyrillic_commands_preserve_raw_input() {
        let fixture = TestLibrary::new();
        let mut track = fixture.track("Артист - Весна.mp3");
        track.album = "Сборник".into();
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.clone()];
        batch(
            &mut app,
            ScanBatch {
                tracks: vec![track.clone()],
                ..ScanBatch::default()
            },
        );
        press(&mut app, KeyCode::Char('ю'));
        handle_event(&mut app, Event::Paste("Весна".into()));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.visible_ids, [track.id]);
        assert_eq!(app.search_field().as_str(), "Весна");

        press(&mut app, KeyCode::F(2));
        press(&mut app, KeyCode::Char('.'));
        handle_event(&mut app, Event::Paste("Сборник".into()));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            app.local.location(),
            Some(LocalLocation::Album(_))
        ));
        assert_eq!(app.visible_ids, [track.id]);
        assert!(app.search_field().as_str().is_empty());
        press(&mut app, KeyCode::F(1));
        assert_eq!(app.search_field().as_str(), "Весна");
        press(&mut app, KeyCode::F(2));
        assert_eq!(app.search_field().as_str(), "Сборник");
    }

    #[test]
    fn artist_view_opens_only_matching_album_tracks_and_keeps_loose_tracks() {
        let fixture = TestLibrary::new();
        let mut a = fixture.track("album/a.mp3");
        a.album = "Сборник".into();
        a.artist = "Анна".into();
        a.album_artist = Some("Разные артисты".into());
        let mut b = fixture.track("album/b.mp3");
        b.album.clone_from(&a.album);
        b.artist = "Борис".into();
        b.album_artist.clone_from(&a.album_artist);
        let mut loose = fixture.track("solo.mp3");
        loose.artist.clone_from(&a.artist);
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.clone()];
        batch(
            &mut app,
            ScanBatch {
                tracks: vec![a.clone(), b.clone(), loose.clone()],
                ..ScanBatch::default()
            },
        );
        press(&mut app, KeyCode::F(3));
        assert!(app.visible_ids.is_empty());
        assert_eq!(app.local_rows[app.selected_idx].label, a.artist);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.visible_ids, [loose.id]);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.visible_ids, [a.id]);

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        click(&mut app, HitAction::LocalBreadcrumb(0), 0);
        press(&mut app, KeyCode::End);
        assert_eq!(app.local_rows[app.selected_idx].label, "Разные артисты");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.visible_ids, [a.id, b.id]);
    }

    #[test]
    fn imported_playlist_is_read_only_and_editing_hotkeys_have_no_effect() {
        let fixture = TestLibrary::new();
        let one = fixture.file("music/один.mp3", b"");
        let two = fixture.file("music/два.mp3", b"");
        let imported = fixture.file("music/list.m3u8",
            "\u{feff}#EXTM3U\r\n#EXTINF:-1,Один\r\nодин.mp3\r\nнет.mp3\r\nhttps://host.invalid/song.mp3\r\nвложенный.m3u\r\n#EXTINF:-1,Повтор\r\nодин.mp3\r\nдва.mp3\r\n".as_bytes());
        let original = fs::read(&imported).unwrap();
        let json = fixture.0.join("playlists.json");
        let (mut app, audio, events) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.join("music")];
        batch(
            &mut app,
            ScanBatch {
                playlists: vec![imported.clone()],
                ..ScanBatch::default()
            },
        );
        press(&mut app, KeyCode::F(4));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            app.local.location(),
            Some(LocalLocation::Imported(_))
        ));
        assert_eq!(app.local_rows[1].label, "Один");
        assert_eq!(app.local_rows[2].status, Some(EntryStatus::Missing));
        assert_eq!(app.local_rows[3].status, Some(EntryStatus::Unsupported));
        assert_eq!(app.local_rows[4].status, Some(EntryStatus::Unsupported));
        let (one_id, two_id) = (stable_track_id(&one), stable_track_id(&two));
        assert_eq!(app.visible_ids, [one_id, one_id, two_id]);
        app.selected_idx = 2;
        press(&mut app, KeyCode::Enter);
        assert!(audio.try_recv().is_err());

        let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let screen = buffer
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(screen.contains("Missing file"));
        assert!(screen.contains("Unsupported"));
        click(&mut app, HitAction::TrackList, 1);
        assert_eq!(app.queue.position(), Some(0));
        let AudioCommand::Open {
            playable,
            request_id,
            ..
        } = audio.try_recv().unwrap()
        else {
            panic!("no command")
        };
        assert_eq!(playable.source, TrackSource::Local(one.clone()));
        events
            .send(AudioEvent::Opened { request_id })
            .unwrap();
        app.tick(0.0);
        let AudioCommand::PrimeNext {
            transition: Some(transition),
            ..
        } = audio.try_recv().unwrap()
        else {
            panic!("duplicate occurrence was not primed");
        };
        events
            .send(AudioEvent::TrackChanged {
                transition,
                track_id: one_id,
            })
            .unwrap();
        app.tick(0.0);
        assert_eq!(app.queue.position(), Some(1));
        assert_eq!(app.selected_idx, 5);
        assert!(
            matches!(audio.try_recv().unwrap(), AudioCommand::PrimeNext { playable: Some(next), .. } if next.track_id == two_id)
        );

        let selection = app.selected_idx;
        for key in [6, 8, 9] {
            press(&mut app, KeyCode::F(key));
            assert_eq!(app.selected_idx, selection);
            assert_eq!(app.visible_ids, [one_id, one_id, two_id]);
            assert_eq!(
                app.local.location(),
                Some(&LocalLocation::Imported(imported.clone()))
            );
            assert!(!app.search_focused && !app.has_modal());
            assert!(audio.try_recv().is_err());
        }
        assert_eq!(fs::read(imported).unwrap(), original);
        assert!(!json.exists());
    }
}
