use super::{GraphicsProtocol, TerminalCaps};
use crossterm::event::Event;
use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

const QUERY: &[u8] =
    b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[16t\x1b[14t\x1b[c\x1b]11;?\x1b\\";
const OSC_BACKGROUND: &[u8] = b"\x1b]11;";
const KEYBOARD_QUERY: &[u8] = b"\x1b[?u";
/// Image id of the shared memory probe.
const SHARED_ID: &str = "i=33";
const DEADLINE: Duration = Duration::from_millis(180);
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Default)]
pub(super) struct Geometry {
    grid: Option<(u16, u16)>,
    pub(super) fallback: Option<(u16, u16)>,
}

#[derive(Default)]
struct Replies {
    kitty: bool,
    /// The terminal read the probe image from shared memory.
    kitty_shared: bool,
    keyboard_enhancements: bool,
    sixel: bool,
    cell: Option<(u16, u16)>,
    window: Option<(u16, u16)>,
    background: Option<[u8; 3]>,
}

impl Replies {
    fn consume(&mut self, tail: &[u8]) -> Option<usize> {
        if tail.starts_with(OSC_BACKGROUND) {
            let (background, length) = parse_background(tail)?;
            self.background = Some(background);
            return Some(length);
        }
        if let Some(params) = tail.strip_prefix(b"\x1b_G") {
            let end = search(params, b"\x1b\\")?;
            let reply = std::str::from_utf8(&params[..end]).ok()?;
            let (params, message) = reply.split_once(';')?;
            if params.split(',').any(|parameter| parameter == "i=31") {
                self.kitty |= message == "OK";
            } else if params.split(',').any(|parameter| parameter == SHARED_ID) {
                self.kitty_shared |= message == "OK";
            } else {
                return None;
            }
            return Some(3 + end + 2);
        }
        let params = tail.strip_prefix(b"\x1b[")?;
        let end = params
            .iter()
            .position(|byte| (0x40..=0x7e).contains(byte))?;
        let values = std::str::from_utf8(&params[..end]).ok()?;
        match params[end] {
            b'u' => {
                values.strip_prefix('?')?.parse::<u16>().ok()?;
                self.keyboard_enhancements = true;
            }
            b'c' => {
                let attributes = numbers(values.strip_prefix('?')?)?;
                // The first value is the terminal class, not an option.
                self.sixel |= attributes.get(1..)?.contains(&4);
            }
            b't' => {
                let values = numbers(values)?;
                match values.as_slice() {
                    [6, h, w] => self.cell = valid_cell(*w, *h),
                    [4, h, w] => self.window = Some((*w, *h)),
                    _ => return None,
                }
            }
            _ => return None,
        }
        Some(2 + end + 1)
    }

    fn caps(
        &self,
        tty: bool,
        iterm: bool,
        windows_terminal: bool,
        geometry: Geometry,
    ) -> TerminalCaps {
        let fallback = if windows_terminal { [12; 3] } else { [0; 3] };
        let background = self.background.unwrap_or(fallback);
        let unavailable = |reason| TerminalCaps::unavailable(reason, background);
        if !tty {
            return unavailable("input or output is not a TTY");
        }
        let protocol = if self.kitty {
            GraphicsProtocol::Kitty
        } else if iterm {
            GraphicsProtocol::ITerm2
        } else if self.sixel {
            GraphicsProtocol::Sixel
        } else {
            return unavailable("terminal did not confirm Kitty, Sixel or iTerm2");
        };
        let cell = self
            .cell
            .or_else(|| {
                let (width, height) = self.window?;
                let (cols, rows) = geometry.grid?;
                valid_cell(width.checked_div(cols)?, height.checked_div(rows)?)
            })
            .or(geometry.fallback);
        if cell.is_none() {
            return unavailable("cell size unknown");
        }
        TerminalCaps {
            protocol,
            cell,
            background,
            reason: "",
            shared_memory: false,
        }
        .with_shared_memory(self.kitty_shared)
    }
}

fn parse_background(reply: &[u8]) -> Option<([u8; 3], usize)> {
    let payload = reply.strip_prefix(OSC_BACKGROUND)?;
    let end = payload
        .iter()
        .position(|&byte| matches!(byte, b'\x1b' | b'\x07'))?;
    let terminator = match &payload[end..] {
        [b'\x07', ..] => 1,
        [b'\x1b', b'\\', ..] => 2,
        _ => return None,
    };
    let color = std::str::from_utf8(&payload[..end]).ok()?;
    let background = if let Some(hex) = color.strip_prefix('#') {
        if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        [
            hex_channel(&hex[..2])?,
            hex_channel(&hex[2..4])?,
            hex_channel(&hex[4..])?,
        ]
    } else {
        let mut channels = color.strip_prefix("rgb:")?.split('/');
        let background = [
            hex_channel(channels.next()?)?,
            hex_channel(channels.next()?)?,
            hex_channel(channels.next()?)?,
        ];
        if channels.next().is_some() {
            return None;
        }
        background
    };
    Some((background, OSC_BACKGROUND.len() + end + terminator))
}

fn hex_channel(value: &str) -> Option<u8> {
    if !matches!(value.len(), 2 | 4) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u8::from_str_radix(&value[..2], 16).ok()
}

fn numbers(value: &str) -> Option<Vec<u16>> {
    value.split(';').map(|value| value.parse().ok()).collect()
}

fn valid_cell(width: u16, height: u16) -> Option<(u16, u16)> {
    ((1..=512).contains(&width) && (1..=512).contains(&height)).then_some((width, height))
}

fn search(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn split_replies(bytes: &[u8]) -> (Replies, Vec<bool>) {
    let mut replies = Replies::default();
    let mut consumed = vec![false; bytes.len()];
    let mut offset = 0;
    while offset < bytes.len() {
        let tail = &bytes[offset..];
        if let Some(paste) = tail.strip_prefix(PASTE_START) {
            let Some(end) = search(paste, PASTE_END) else {
                break;
            };
            offset += PASTE_START.len() + end + PASTE_END.len();
        } else if let Some(length) = replies.consume(tail) {
            consumed[offset..offset + length].fill(true);
            offset += length;
        } else {
            offset += 1;
        }
    }
    (replies, consumed)
}

fn known_iterm(program: Option<&str>, terminal: Option<&str>, wezterm: Option<&str>) -> bool {
    [program, terminal].into_iter().flatten().any(|name| {
        ["iTerm.app", "iTerm2", "WezTerm"]
            .iter()
            .any(|known| name.eq_ignore_ascii_case(known))
    }) || wezterm.is_some_and(|path| !path.is_empty())
}

pub fn probe(writer: &mut impl Write) -> (TerminalCaps, Vec<Event>, bool) {
    let tty = io::stdin().is_terminal() && io::stdout().is_terminal();
    let windows_terminal = std::env::var_os("WT_SESSION").is_some();
    if !tty {
        return (
            Replies::default().caps(false, false, windows_terminal, Geometry::default()),
            vec![],
            false,
        );
    }
    let iterm = known_iterm(
        std::env::var("TERM_PROGRAM").ok().as_deref(),
        std::env::var("LC_TERMINAL").ok().as_deref(),
        std::env::var("WEZTERM_EXECUTABLE").ok().as_deref(),
    );
    let (replies, input) = platform_probe(writer).unwrap_or_default();
    (
        replies.caps(true, iterm, windows_terminal, platform_geometry()),
        input,
        replies.keyboard_enhancements,
    )
}

fn start(writer: &mut impl Write, shared: Option<&str>) -> io::Result<Instant> {
    let deadline = Instant::now() + DEADLINE;
    if cfg!(unix) {
        writer.write_all(KEYBOARD_QUERY)?;
    }
    if let Some(name) = shared {
        use base64::Engine as _;
        // One RGB pixel the terminal must read from shared memory: only a terminal
        // on this machine can, so ssh sessions keep the inline transfer.
        write!(
            writer,
            "\x1b_G{SHARED_ID},s=1,v=1,a=q,t=s,f=24;{}\x1b\\",
            base64::engine::general_purpose::STANDARD.encode(name)
        )?;
    }
    writer.write_all(QUERY)?;
    writer.flush()?;
    Ok(deadline)
}

#[cfg(unix)]
pub(super) fn platform_geometry() -> Geometry {
    let Ok(size) = rustix::termios::tcgetwinsize(io::stdout()) else {
        return Geometry::default();
    };
    let grid = (size.ws_col, size.ws_row);
    let fallback = size
        .ws_xpixel
        .checked_div(grid.0)
        .zip(size.ws_ypixel.checked_div(grid.1))
        .and_then(|(w, h)| valid_cell(w, h));
    Geometry {
        grid: Some(grid),
        fallback,
    }
}

#[cfg(unix)]
fn platform_probe(writer: &mut impl Write) -> io::Result<(Replies, Vec<Event>)> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let stdin = io::stdin();
    let shared = crate::ui::shm_image::name();
    let shared = crate::ui::shm_image::write(&shared, &[0, 0, 0])
        .is_ok()
        .then_some(shared);
    let deadline = match start(writer, shared.as_deref()) {
        Ok(deadline) => deadline,
        Err(error) => {
            if let Some(name) = &shared {
                crate::ui::shm_image::unlink(name);
            }
            return Err(error);
        }
    };
    let mut bytes = Vec::new();
    let mut buffer = [0; 1024];
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: left.subsec_nanos().into(),
        };
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => break,
            Ok(_) if fds[0].revents().contains(PollFlags::IN) => {}
            Err(rustix::io::Errno::INTR) => continue,
            _ => break,
        }
        match rustix::io::read(&stdin, &mut buffer) {
            Ok(0) => break,
            Ok(count) => bytes.extend_from_slice(&buffer[..count]),
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => break,
        }
    }
    if let Some(name) = &shared {
        crate::ui::shm_image::unlink(name);
    }
    let (replies, consumed) = split_replies(&bytes);
    let ordinary: Vec<_> = bytes
        .into_iter()
        .zip(consumed)
        .filter_map(|(byte, consumed)| (!consumed).then_some(byte))
        .collect();
    Ok((replies, replay(&ordinary)))
}

#[cfg(windows)]
pub(super) fn platform_geometry() -> Geometry {
    use windows_sys::Win32::System::Console::*;
    // These APIs write to caller-owned structures and do not close the standard handle.
    unsafe {
        let output = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        let grid = (GetConsoleScreenBufferInfo(output, &mut info) != 0).then(|| {
            let window = info.srWindow;
            (
                (window.Right - window.Left + 1) as u16,
                (window.Bottom - window.Top + 1) as u16,
            )
        });
        let mut font = CONSOLE_FONT_INFO::default();
        let fallback = if GetCurrentConsoleFont(output, 0, &mut font) != 0 {
            valid_cell(font.dwFontSize.X as u16, font.dwFontSize.Y as u16)
        } else {
            None
        };
        Geometry { grid, fallback }
    }
}

#[cfg(windows)]
fn platform_probe(writer: &mut impl Write) -> io::Result<(Replies, Vec<Event>)> {
    use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::{Console::*, Threading::WaitForSingleObject};
    struct RestoreMode(HANDLE, u32);
    impl Drop for RestoreMode {
        fn drop(&mut self) {
            // The input handle is borrowed from the process.
            unsafe { SetConsoleMode(self.0, self.1) };
        }
    }
    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        let output = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        let mut output_mode = 0;
        if GetConsoleMode(handle, &mut mode) == 0
            || GetConsoleMode(output, &mut output_mode) == 0
            || output_mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING == 0
        {
            return Ok(Default::default());
        }
        // A Windows Terminal host can deliver DA through ConPTY. The environment
        // variable selects VT input for the probe, never the graphics protocol.
        let _restore = if std::env::var_os("WT_SESSION").is_some()
            && mode & ENABLE_VIRTUAL_TERMINAL_INPUT == 0
        {
            (SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_INPUT) != 0)
                .then_some(RestoreMode(handle, mode))
        } else {
            None
        };
        let deadline = start(writer, None)?;
        let mut captured = Vec::new();
        let mut records = [INPUT_RECORD::default(); 128];
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            if WaitForSingleObject(handle, (left.as_millis() as u32).max(1)) != WAIT_OBJECT_0 {
                break;
            }
            let mut count = 0;
            if ReadConsoleInputW(
                handle,
                records.as_mut_ptr(),
                records.len() as u32,
                &mut count,
            ) == 0
            {
                break;
            }
            captured.extend_from_slice(&records[..count as usize]);
        }

        // ConPTY replies can be carried as virtual-key-zero Unicode input records.
        // Leave physical keys, mouse, focus and window records intact for Crossterm.
        let mut stream = Vec::new();
        let mut positions = Vec::new();
        for (index, record) in captured.iter().enumerate() {
            let byte = if u32::from(record.EventType) == KEY_EVENT {
                let key = record.Event.KeyEvent;
                if key.bKeyDown == 0 && key.wVirtualKeyCode == 0 {
                    continue;
                }
                (key.bKeyDown != 0 && key.wVirtualKeyCode == 0)
                    .then(|| u8::try_from(key.uChar.UnicodeChar).ok())
                    .flatten()
            } else {
                None
            };
            stream.push(byte.unwrap_or(0xff));
            positions.push(index);
        }
        let (replies, consumed) = split_replies(&stream);
        let mut discard = vec![false; captured.len()];
        for (stream_index, removed) in consumed.into_iter().enumerate() {
            if removed {
                let index = positions[stream_index];
                discard[index] = true;
                if let Some(next) = captured.get(index + 1)
                    && u32::from(next.EventType) == KEY_EVENT
                    && next.Event.KeyEvent.bKeyDown == 0
                    && next.Event.KeyEvent.wVirtualKeyCode == 0
                    && next.Event.KeyEvent.uChar.UnicodeChar
                        == captured[index].Event.KeyEvent.uChar.UnicodeChar
                {
                    discard[index + 1] = true;
                }
            }
        }
        let ordinary: Vec<_> = captured
            .into_iter()
            .zip(discard)
            .filter_map(|(record, removed)| (!removed).then_some(record))
            .collect();
        let mut offset = 0;
        while offset < ordinary.len() {
            let mut count = 0;
            if WriteConsoleInputW(
                handle,
                ordinary[offset..].as_ptr(),
                (ordinary.len() - offset) as u32,
                &mut count,
            ) == 0
                || count == 0
            {
                return Err(io::Error::last_os_error());
            }
            offset += count as usize;
        }
        Ok((replies, vec![]))
    }
}

#[cfg(any(unix, test))]
fn replay(bytes: &[u8]) -> Vec<Event> {
    use crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
    let mut result = Vec::new();
    let mut remaining = bytes;
    while let Some(&first) = remaining.first() {
        if let Some(tail) = remaining.strip_prefix(PASTE_START)
            && let Some(end) = search(tail, PASTE_END)
        {
            result.push(Event::Paste(
                String::from_utf8_lossy(&tail[..end]).replace("\r\n", "\n"),
            ));
            remaining = &tail[end + PASTE_END.len()..];
            continue;
        }
        if let Some((length, event)) = escape_event(remaining) {
            result.push(event);
            remaining = &remaining[length..];
            continue;
        }
        let (input, modifiers) = if first == 27 && remaining.len() > 1 {
            (&remaining[1..], M::ALT)
        } else {
            (remaining, M::NONE)
        };
        let (code, mods, size) = match input[0] {
            0 => (K::Char(' '), M::CONTROL, 1),
            8 | 127 => (K::Backspace, M::NONE, 1),
            b'\t' => (K::Tab, M::NONE, 1),
            b'\r' => (K::Enter, M::NONE, 1),
            27 => (K::Esc, M::NONE, 1),
            control @ 1..=26 => (K::Char((b'a' + control - 1).into()), M::CONTROL, 1),
            control @ 28..=31 => (K::Char((b'\\' + control - 28).into()), M::CONTROL, 1),
            byte => {
                let size = match byte {
                    0..=127 => 1,
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf4 => 4,
                    _ => 1,
                };
                match input
                    .get(..size)
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .and_then(|text| text.chars().next())
                {
                    Some(ch) => (
                        K::Char(ch),
                        if ch.is_uppercase() { M::SHIFT } else { M::NONE },
                        size,
                    ),
                    None => (K::Char(char::REPLACEMENT_CHARACTER), M::NONE, 1),
                }
            }
        };
        result.push(Event::Key(KeyEvent::new(code, modifiers | mods)));
        remaining = &input[size..];
    }
    result
}

#[cfg(any(unix, test))]
fn escape_event(bytes: &[u8]) -> Option<(usize, Event)> {
    use crossterm::event::{
        KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers as M, MediaKeyCode, MouseButton as B,
        MouseEvent, MouseEventKind as E,
    };
    let ss3 = bytes.starts_with(b"\x1bO");
    let tail = bytes.strip_prefix(if ss3 { b"\x1bO" } else { b"\x1b[" })?;
    let end = tail.iter().position(|byte| (0x40..=0x7e).contains(byte))?;
    let final_byte = tail[end];
    let params = std::str::from_utf8(&tail[..end]).ok()?;
    let len = end + 3;
    if params.is_empty() {
        match final_byte {
            b'I' => return Some((len, Event::FocusGained)),
            b'O' => return Some((len, Event::FocusLost)),
            _ => {}
        }
    }
    if let Some(mouse) = params.strip_prefix('<') {
        let vals = numbers(mouse)?;
        let &[flags, x, y] = vals.as_slice() else {
            return None;
        };
        let button = [B::Left, B::Middle, B::Right]
            .get(usize::from(flags & 3))
            .copied();
        let kind = if flags & 64 != 0 {
            [E::ScrollUp, E::ScrollDown, E::ScrollLeft, E::ScrollRight][usize::from(flags & 3)]
        } else if flags & 32 != 0 {
            button.map_or(E::Moved, E::Drag)
        } else if final_byte == b'm' {
            E::Up(button?)
        } else if final_byte == b'M' {
            E::Down(button?)
        } else {
            return None;
        };
        let mut modifiers = M::NONE;
        modifiers.set(M::SHIFT, flags & 4 != 0);
        modifiers.set(M::ALT, flags & 8 != 0);
        modifiers.set(M::CONTROL, flags & 16 != 0);
        return Some((
            len,
            Event::Mouse(MouseEvent {
                kind,
                column: x.checked_sub(1)?,
                row: y.checked_sub(1)?,
                modifiers,
            }),
        ));
    }
    let mut args = params.split(';');
    let number = args
        .next()
        .and_then(|arg| arg.split(':').next()?.parse::<u32>().ok());
    let mut event = args.next().unwrap_or("1").split(':');
    let modifier = event
        .next()
        .and_then(|arg| arg.parse::<u8>().ok())
        .unwrap_or(1)
        .saturating_sub(1);
    let kind = match event.next() {
        Some("2") => KeyEventKind::Repeat,
        Some("3") => KeyEventKind::Release,
        _ => KeyEventKind::Press,
    };
    let mut mods = M::NONE;
    for (flag, bit) in [
        (M::SHIFT, 1),
        (M::ALT, 2),
        (M::CONTROL, 4),
        (M::SUPER, 8),
        (M::HYPER, 16),
        (M::META, 32),
    ] {
        mods.set(flag, modifier & bit != 0);
    }
    let key = match final_byte {
        b'A' => K::Up,
        b'B' => K::Down,
        b'C' => K::Right,
        b'D' => K::Left,
        b'H' => K::Home,
        b'F' => K::End,
        b'P'..=b'S' => K::F(final_byte - b'P' + 1),
        b'Z' => {
            mods.insert(M::SHIFT);
            K::BackTab
        }
        b'~' => match number? {
            1 | 7 => K::Home,
            2 => K::Insert,
            3 => K::Delete,
            4 | 8 => K::End,
            5 => K::PageUp,
            6 => K::PageDown,
            value => K::F(
                [11, 12, 13, 14, 15, 17, 18, 19, 20, 21, 23, 24]
                    .iter()
                    .position(|number| *number == value)? as u8
                    + 1,
            ),
        },
        b'u' => match number? {
            9 => K::Tab,
            13 => K::Enter,
            27 => K::Esc,
            127 => K::Backspace,
            57428 => K::Media(MediaKeyCode::Play),
            57429 => K::Media(MediaKeyCode::Pause),
            57430 => K::Media(MediaKeyCode::PlayPause),
            57435 => K::Media(MediaKeyCode::TrackNext),
            57436 => K::Media(MediaKeyCode::TrackPrevious),
            value => K::Char(char::from_u32(value)?),
        },
        _ => return None,
    };
    Some((len, Event::Key(KeyEvent::new_with_kind(key, mods, kind))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEventKind};

    #[test]
    fn osc_11_accepts_both_terminators_and_color_formats() {
        for (response, expected) in [
            (b"\x1b]11;rgb:0c0c/0c0c/0c0c\x1b\\".as_slice(), [12; 3]),
            (b"\x1b]11;rgb:1e1e/1e1e/2e2e\x07".as_slice(), [30, 30, 46]),
            (b"\x1b]11;rgb:0c/0c/0c\x07".as_slice(), [12; 3]),
            (b"\x1b]11;#0C1e2E\x1b\\".as_slice(), [12, 30, 46]),
            (b"\x1b]11;rgb:00ff/8000/ffff\x07".as_slice(), [0, 128, 255]),
        ] {
            assert_eq!(parse_background(response), Some((expected, response.len())));
        }
        for invalid in [
            b"\x1b]11;rgb:0c/0c/0c".as_slice(),
            b"\x1b]11;rgb:0c/0c/0x\x07".as_slice(),
            b"\x1b]11;#0C1e2E\x1b[A".as_slice(),
        ] {
            assert_eq!(parse_background(invalid), None);
        }
    }

    #[test]
    fn osc_11_overrides_the_host_background_fallback() {
        let caps = |replies: &Replies, windows_terminal| {
            replies.caps(true, true, windows_terminal, Geometry::default())
        };
        let replies = Replies::default();
        assert_eq!(caps(&replies, true).background(), [12; 3]);
        assert_eq!(caps(&replies, false).background(), [0; 3]);
        let (replies, _) = split_replies(b"\x1b]11;#223344\x07");
        assert_eq!(caps(&replies, true).background(), [0x22, 0x33, 0x44]);
    }

    #[test]
    fn kitty_requires_the_requested_id_and_exact_ok() {
        for (response, expected) in [
            (b"\x1b_Gi=31;OK\x1b\\".as_slice(), true),
            (b"\x1b_Gi=31;ENOENT: failed\x1b\\".as_slice(), false),
            (b"\x1b_Gi=32;OK\x1b\\".as_slice(), false),
            (b"\x1b_Gi=31;OK".as_slice(), false),
            (b"\x1b_Gi=31;OKAY\x1b\\".as_slice(), false),
        ] {
            assert_eq!(split_replies(response).0.kitty, expected);
        }
    }

    #[test]
    fn da1_requires_option_four_and_geometry_prefers_cell_report() {
        let (replies, _) = split_replies(b"\x1b[?64;14;4;24c\x1b[6;19;9t\x1b[4;720;960t");
        let geometry = || Geometry {
            grid: Some((120, 40)),
            fallback: Some((6, 12)),
        };
        let caps = replies.caps(true, false, false, geometry());
        assert_eq!(caps.protocol(), GraphicsProtocol::Sixel);
        assert_eq!(caps.cell, Some((9, 19)));
        let (replies, _) = split_replies(b"\x1b[?64;4c\x1b[4;720;960t");
        assert_eq!(
            replies.caps(true, false, false, geometry()).cell,
            Some((8, 18))
        );
        let (replies, _) = split_replies(b"\x1b[?4;44;14c");
        assert_eq!(
            replies.caps(true, false, false, geometry()).protocol(),
            GraphicsProtocol::None
        );
    }

    #[test]
    fn host_recognition_still_requires_tty_and_cell_geometry() {
        assert!(known_iterm(Some("iTerm.app"), None, None));
        assert!(known_iterm(None, Some("iTerm2"), None));
        assert!(known_iterm(Some("WezTerm"), None, None));
        assert!(known_iterm(None, None, Some("wezterm")));
        assert!(!known_iterm(Some("other"), None, Some("")));
        let replies = Replies::default();
        let geometry = || Geometry {
            grid: None,
            fallback: Some((8, 16)),
        };
        assert_eq!(
            replies.caps(true, true, false, geometry()).protocol(),
            GraphicsProtocol::ITerm2
        );
        assert_eq!(
            replies.caps(false, true, false, geometry()).protocol(),
            GraphicsProtocol::None
        );
        assert_eq!(
            replies.caps(true, false, false, geometry()).protocol(),
            GraphicsProtocol::None
        );
        assert_eq!(
            replies
                .caps(true, true, false, Geometry::default())
                .protocol(),
            GraphicsProtocol::None
        );
    }

    #[test]
    fn input_interleaved_with_probe_keeps_keys_mouse_and_paste() {
        let bytes = concat!(
            "G\x1b_Gi=31;OK\x1b\\\x1b[A\x1b]11;rgb:0c/0c/0c\x07\x1b[6;16;8t\x1b[<64;5;3M",
            "\x1b[200~Песня \x1b[?64;4c\x1b]11;#ffffff\x07\x1b[201~"
        );
        let (replies, consumed) = split_replies(bytes.as_bytes());
        assert!(replies.kitty);
        assert!(!replies.sixel);
        assert_eq!(replies.background, Some([12; 3]));
        let ordinary: Vec<_> = bytes
            .bytes()
            .zip(consumed)
            .filter_map(|(byte, consumed)| (!consumed).then_some(byte))
            .collect();
        let events = replay(&ordinary);
        assert_eq!(events.len(), 4);
        assert_eq!(
            events[0],
            Event::Key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT))
        );
        assert_eq!(
            events[1],
            Event::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))
        );
        assert!(
            matches!(events[2], Event::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollUp && mouse.column == 4 && mouse.row == 2)
        );
        assert_eq!(
            events[3],
            Event::Paste("Песня \x1b[?64;4c\x1b]11;#ffffff\x07".into())
        );
    }

    #[test]
    fn keyboard_probe_keeps_media_presses_and_releases() {
        use crossterm::event::{KeyEventKind, MediaKeyCode};

        let bytes = b"\x1b[?0u\x1b[57430u\x1b[57430;1:3u";
        let (replies, consumed) = split_replies(bytes);
        assert!(replies.keyboard_enhancements);
        let input: Vec<_> = bytes
            .iter()
            .copied()
            .zip(consumed)
            .filter_map(|(byte, consumed)| (!consumed).then_some(byte))
            .collect();
        let key = KeyCode::Media(MediaKeyCode::PlayPause);
        assert_eq!(
            replay(&input),
            [
                Event::Key(KeyEvent::new(key, KeyModifiers::NONE)),
                Event::Key(KeyEvent::new_with_kind(
                    key,
                    KeyModifiers::NONE,
                    KeyEventKind::Release
                )),
            ]
        );
    }
}
