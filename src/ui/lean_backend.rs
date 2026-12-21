//! A ratatui backend that writes fewer bytes per frame than the stock
//! crossterm one, which matters because the spinning cover changes hundreds of
//! cells per frame and the terminal has to parse every byte.
//!
//! Differences from `CrosstermBackend::draw`:
//! - foreground and background are sent separately and only when that one
//!   changed (the stock backend resends both, e.g. `38;2;r;g;b;49m`);
//! - a gap on the same row is skipped with a short "cursor forward" instead of
//!   an absolute move;
//! - the terminal size is cached until a resize event, instead of being
//!   queried (open /dev/tty + ioctl + close) on every frame;
//! - a frame where nothing changed writes nothing (the stock one sends the
//!   colour resets and "hide cursor" every frame: 30 writes a second that
//!   wake the terminal for nothing while a still cover plays).

use ratatui::backend::{Backend, ClearType, CrosstermBackend, IntoCrossterm, WindowSize};
use ratatui::buffer::Cell;
use ratatui::crossterm::cursor::{MoveRight, MoveTo};
use ratatui::crossterm::queue;
use ratatui::crossterm::style::{
    Attribute, Color as CtColor, Print, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use ratatui::layout::{Position, Size};
use ratatui::style::{Color, Modifier};
use std::cell::Cell as StdCell;
use std::io::{self, Write};

pub struct LeanBackend<W: Write> {
    inner: CrosstermBackend<W>,
    size: StdCell<Option<Size>>,
    /// The cursor is known to be hidden (false: unknown or shown).
    hidden: bool,
}

impl<W: Write> LeanBackend<W> {
    pub fn new(writer: W) -> Self {
        Self {
            inner: CrosstermBackend::new(writer),
            size: StdCell::new(None),
            hidden: false,
        }
    }

    /// Call on a resize event so the next frame reads the new size.
    pub fn forget_size(&mut self) {
        self.size.set(None);
        self.hidden = false;
    }
}

impl<W: Write> Write for LeanBackend<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Write::flush(&mut self.inner)
    }
}

const ATTRIBUTES: [(Modifier, Attribute); 9] = [
    (Modifier::BOLD, Attribute::Bold),
    (Modifier::DIM, Attribute::Dim),
    (Modifier::ITALIC, Attribute::Italic),
    (Modifier::UNDERLINED, Attribute::Underlined),
    (Modifier::SLOW_BLINK, Attribute::SlowBlink),
    (Modifier::RAPID_BLINK, Attribute::RapidBlink),
    (Modifier::REVERSED, Attribute::Reverse),
    (Modifier::HIDDEN, Attribute::Hidden),
    (Modifier::CROSSED_OUT, Attribute::CrossedOut),
];

impl<W: Write> Backend for LeanBackend<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut content = content.peekable();
        if content.peek().is_none() {
            return Ok(());
        }
        let w = &mut self.inner;
        // None = unknown terminal state, forces the next value to be written.
        let mut fg: Option<Color> = None;
        let mut bg: Option<Color> = None;
        let mut modifier = Modifier::empty();
        let mut next: Option<Position> = None;
        // Start from a known attribute state.
        queue!(w, SetAttribute(Attribute::Reset))?;
        for (x, y, cell) in content {
            match next {
                Some(p) if p.y == y && p.x == x => {}
                Some(p) if p.y == y && x > p.x => queue!(w, MoveRight(x - p.x))?,
                _ => queue!(w, MoveTo(x, y))?,
            }
            if cell.modifier != modifier {
                // Resetting also resets colours, so they are resent below.
                queue!(w, SetAttribute(Attribute::Reset))?;
                for (flag, attribute) in ATTRIBUTES {
                    if cell.modifier.contains(flag) {
                        queue!(w, SetAttribute(attribute))?;
                    }
                }
                modifier = cell.modifier;
                fg = None;
                bg = None;
            }
            if fg != Some(cell.fg) {
                let color: CtColor = cell.fg.into_crossterm();
                queue!(w, SetForegroundColor(color))?;
                fg = Some(cell.fg);
            }
            if bg != Some(cell.bg) {
                let color: CtColor = cell.bg.into_crossterm();
                queue!(w, SetBackgroundColor(color))?;
                bg = Some(cell.bg);
            }
            let symbol = cell.symbol();
            queue!(w, Print(symbol))?;
            let width = unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
            next = Some(Position {
                x: x.saturating_add(width),
                y,
            });
        }
        queue!(
            w,
            SetForegroundColor(CtColor::Reset),
            SetBackgroundColor(CtColor::Reset),
            SetAttribute(Attribute::Reset),
        )
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        if self.hidden {
            return Ok(());
        }
        self.inner.hide_cursor()?;
        self.hidden = true;
        Ok(())
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.hidden = false;
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.inner.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.hidden = false;
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.inner.append_lines(n)
    }

    fn size(&self) -> io::Result<Size> {
        if let Some(size) = self.size.get() {
            return Ok(size);
        }
        let size = self.inner.size()?;
        self.size.set(Some(size));
        Ok(size)
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    #[derive(Clone, Default)]
    struct Shared(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn draw(cells: &[(u16, u16, Cell)]) -> String {
        let out = Shared::default();
        let mut backend = LeanBackend::new(out.clone());
        backend
            .draw(cells.iter().map(|(x, y, cell)| (*x, *y, cell)))
            .unwrap();
        String::from_utf8(out.0.borrow().clone()).unwrap()
    }

    fn cell(ch: &'static str, fg: Color) -> Cell {
        let mut cell = Cell::new(ch);
        cell.set_fg(fg);
        cell
    }

    #[test]
    fn colours_are_sent_only_when_they_change_and_gaps_use_short_moves() {
        let red = Color::Rgb(200, 10, 10);
        let out = draw(&[
            (2, 1, cell("a", red)),
            (3, 1, cell("b", red)),
            (6, 1, cell("c", red)),
            (0, 3, cell("d", Color::Rgb(1, 2, 3))),
        ]);
        assert_eq!(out.matches("38;2;200;10;10").count(), 1, "{out:?}");
        assert!(out.contains("\u{1b}[2C"), "{out:?}");
        assert!(out.contains("\u{1b}[4;1H"), "{out:?}");
        assert!(!out.contains(";49m"), "{out:?}");
    }

    #[test]
    fn output_reproduces_the_buffer_in_a_terminal_parser() {
        // Draw two different frames through the backend and check the
        // visible text of the final screen against the second buffer.
        let area = Rect::new(0, 0, 12, 3);
        let mut first = Buffer::empty(area);
        first.set_string(0, 0, "hello world", Style::default().fg(Color::Red));
        first.set_string(1, 2, "x y z", Style::default().fg(Color::Blue));
        let mut second = first.clone();
        second.set_string(6, 0, "there", Style::default().fg(Color::Green));
        second.set_string(3, 2, "Q", Style::default());
        let diff = Buffer::empty(area).diff(&first);
        let out_first = draw(
            &diff
                .iter()
                .map(|(x, y, c)| (*x, *y, (*c).clone()))
                .collect::<Vec<_>>(),
        );
        let diff = first.diff(&second);
        let out_second = draw(
            &diff
                .iter()
                .map(|(x, y, c)| (*x, *y, (*c).clone()))
                .collect::<Vec<_>>(),
        );
        let mut screen = vec![vec![' '; 12]; 3];
        for out in [out_first, out_second] {
            replay(&out, &mut screen);
        }
        let text: Vec<String> = screen.iter().map(|row| row.iter().collect()).collect();
        assert_eq!(text, ["hello there ", "            ", " x Q z      "]);
    }

    /// Minimal cursor-movement interpreter: CUP, CUF and printable text.
    fn replay(out: &str, screen: &mut [Vec<char>]) {
        let (mut row, mut col) = (0usize, 0usize);
        let mut chars = out.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\u{1b}' {
                assert_eq!(chars.next(), Some('['));
                let mut params = String::new();
                let end = loop {
                    let c = chars.next().unwrap();
                    if c.is_ascii_alphabetic() {
                        break c;
                    }
                    params.push(c);
                };
                match end {
                    'H' => {
                        let (r, c) = params.split_once(';').unwrap();
                        row = r.parse::<usize>().unwrap() - 1;
                        col = c.parse::<usize>().unwrap() - 1;
                    }
                    'C' => col += params.parse::<usize>().unwrap_or(1),
                    _ => {}
                }
            } else {
                screen[row][col] = ch;
                col += 1;
            }
        }
    }
}
