use crate::app::App;
use crate::config::expand_user_path;
use crate::core::lyrics::{AttachmentInput, SavedAttachment, attach_lyrics};
use crate::core::types::TrackId;
use crate::ui::keymap::command_key;
use crate::ui::text_input::TextField;
use crossbeam_channel::{Receiver, TryRecvError, bounded};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::{Block, Clear, Paragraph};
use std::io;
use std::path::PathBuf;

pub(crate) struct Dialog {
    track: TrackId,
    audio_path: PathBuf,
    title: String,
    path: TextField,
    text: TextField,
    text_mode: bool,
    error: Option<String>,
    saving: Option<Receiver<io::Result<SavedAttachment>>>,
}

impl Dialog {
    pub(crate) fn new(track: TrackId, audio_path: PathBuf, title: String) -> Self {
        Self {
            track,
            audio_path,
            title,
            path: TextField::default(),
            text: TextField::multiline(),
            text_mode: false,
            error: None,
            saving: None,
        }
    }

    fn field_mut(&mut self) -> &mut TextField {
        if self.text_mode {
            &mut self.text
        } else {
            &mut self.path
        }
    }

    pub(crate) fn paste(&mut self, text: &str) {
        if self.saving.is_none() {
            self.field_mut().insert(text);
            self.error = None;
        }
    }

    fn submit(&mut self) {
        let input = if self.text_mode {
            AttachmentInput::Text(self.text.as_str().to_owned())
        } else {
            AttachmentInput::File(expand_user_path(self.path.path_on_submit()))
        };
        let (send, receive) = bounded(1);
        let (path, track) = (self.audio_path.clone(), self.track);
        match std::thread::Builder::new()
            .name("lyrics-attachment".into())
            .spawn(move || {
                let _ = send.send(attach_lyrics(&path, track, input));
            }) {
            Ok(_) => {
                self.error = None;
                self.saving = Some(receive);
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }
}

pub(super) fn handle_key(app: &mut App, key: KeyEvent) {
    let Some(dialog) = &mut app.lyrics_attachment else {
        return;
    };
    if dialog.saving.is_some() {
        return;
    }
    match command_key(key) {
        Some(KeyCode::Esc) => app.lyrics_attachment = None,
        Some(KeyCode::Tab | KeyCode::BackTab) => {
            dialog.text_mode = !dialog.text_mode;
            dialog.error = None;
        }
        Some(KeyCode::F(2)) => dialog.submit(),
        Some(KeyCode::Enter) if !dialog.text_mode => dialog.submit(),
        _ => {
            if dialog.field_mut().handle_key(key) {
                dialog.error = None;
            }
        }
    }
    app.hitboxes.invalidate();
}

pub(crate) fn poll(app: &mut App) {
    let Some(dialog) = &mut app.lyrics_attachment else {
        return;
    };
    let Some(saving) = &dialog.saving else { return };
    let result = match saving.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => Err(io::Error::other("Save interrupted")),
    };
    match result {
        Ok(saved) => {
            let track = dialog.track;
            app.lyrics_attachment = None;
            app.apply_attached_lyrics(track, saved.state);
            app.set_status(format!("Lyrics saved · {}", saved.path.display()));
        }
        Err(error) => {
            dialog.saving = None;
            dialog.error = Some(format!("Could not save · {error}"));
        }
    }
    app.hitboxes.invalidate();
}

pub(super) fn draw(frame: &mut Frame, dialog: &Dialog, area: Rect) {
    let width = area.width.saturating_sub(2).min(76);
    let height = area.height.saturating_sub(2).min(15);
    if width < 10 || height < 5 {
        return;
    }
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let block = Block::bordered()
        .title(" Add lyrics ")
        .title_bottom(if dialog.text_mode {
            " Tab mode · F2 save · Esc back "
        } else {
            " Tab mode · Enter save · Esc back "
        });
    let inner = block.inner(popup);
    let mut lines = vec![
        dialog.title.chars().filter(|ch| !ch.is_control()).collect(),
        if dialog.text_mode {
            "Paste or type lyrics · Enter new line".into()
        } else {
            "Paste the path to an .lrc or .txt file".into()
        },
    ];
    let message = if dialog.saving.is_some() {
        Some("Saving…")
    } else {
        dialog.error.as_deref()
    };
    if let Some(message) = message {
        lines.push(message.to_owned());
    }
    let field = if dialog.text_mode {
        &dialog.text
    } else {
        &dialog.path
    };
    lines.extend(field.visible_lines(
        inner.width,
        usize::from(inner.height).saturating_sub(lines.len()),
    ));
    frame.render_widget(Clear, popup);
    frame.render_widget(block, popup);
    frame.render_widget(Paragraph::new(lines.join("\n")), inner);
}
