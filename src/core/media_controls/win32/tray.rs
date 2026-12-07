use super::super::{Command, Events, PlaybackStatus, Shared, Snapshot, WindowAction};
use super::TRAY_CALLBACK;
use std::io;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows::core::w;
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::System::Console::GetConsoleWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub(super) struct Tray {
    window: HWND,
    console: Option<HWND>,
    icon_added: bool,
    hidden: bool,
    last_click: Option<Instant>,
    focus_until: Option<Instant>,
}

impl Tray {
    pub fn new(window: HWND) -> Self {
        Self {
            window,
            console: visible_console(),
            icon_added: false,
            hidden: false,
            last_click: None,
            focus_until: None,
        }
    }

    pub fn configure(&mut self, enabled: bool, events: &Events) {
        if enabled {
            self.add_icon(events);
        } else {
            self.show(false);
            self.remove_icon();
        }
    }

    pub fn restart(&mut self, enabled: bool, events: &Events) {
        self.icon_added = false;
        if enabled {
            self.add_icon(events);
        }
        if !self.icon_added {
            self.show(false);
        }
    }

    pub fn window(&mut self, action: WindowAction, events: &Events) {
        let Some(console) = self.valid_console() else {
            events.diagnostic("Tray: hiding the window only works in the classic Windows console");
            return;
        };
        if action == WindowAction::Show || self.hidden || unsafe { IsIconic(console) } != 0 {
            self.show(true);
        } else if self.icon_added {
            self.hidden = unsafe { ShowWindowAsync(console, SW_HIDE) } != 0;
            self.focus_until = None;
            if !self.hidden {
                events.diagnostic("Tray: could not hide the console window");
            }
        } else {
            events.diagnostic("Tray: enable the icon in settings to hide the window");
        }
    }

    fn valid_console(&self) -> Option<HWND> {
        self.console
            .filter(|&hwnd| unsafe { GetConsoleWindow() == hwnd && IsWindow(hwnd) != 0 })
    }

    fn show(&mut self, foreground: bool) {
        if let Some(console) = self.valid_console()
            && (self.hidden || foreground)
        {
            unsafe {
                ShowWindowAsync(
                    console,
                    if IsIconic(console) != 0 {
                        SW_RESTORE
                    } else {
                        SW_SHOW
                    },
                );
            }
            if foreground {
                self.focus_until = Some(Instant::now() + Duration::from_secs(1));
                self.refresh_focus();
            }
        }
        self.hidden = false;
    }

    pub fn refresh_focus(&mut self) {
        let Some(until) = self.focus_until else {
            return;
        };
        if Instant::now() >= until {
            self.focus_until = None;
        } else if let Some(console) = self.valid_console()
            && unsafe { IsWindowVisible(console) != 0 && IsIconic(console) == 0 }
        {
            unsafe { SetForegroundWindow(console) };
            self.focus_until = None;
        }
    }

    fn icon_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: 1,
            ..Default::default()
        }
    }

    fn add_icon(&mut self, events: &Events) {
        let mut data = self.icon_data();
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.uCallbackMessage = TRAY_CALLBACK;
        data.hIcon = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
        // NOTIFYICONDATAW is packed on x86. Fill an aligned array before assigning it.
        let mut tooltip = [0; 128];
        for (dest, ch) in tooltip.iter_mut().zip("music-cli".encode_utf16()) {
            *dest = ch;
        }
        data.szTip = tooltip;
        self.icon_added =
            !data.hIcon.is_null() && unsafe { Shell_NotifyIconW(NIM_ADD, &data) != 0 };
        if !self.icon_added {
            events.diagnostic("Tray: system icon unavailable");
        }
    }

    fn remove_icon(&mut self) {
        if self.icon_added {
            unsafe { Shell_NotifyIconW(NIM_DELETE, &self.icon_data()) };
            self.icon_added = false;
        }
    }

    pub fn event(&mut self, message: u32, state: &Snapshot, shared: &Shared, events: &Events) {
        if !self.icon_added {
            return;
        }
        match message {
            WM_LBUTTONUP => {
                let double_click =
                    Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }));
                if self
                    .last_click
                    .is_none_or(|last| last.elapsed() > double_click)
                {
                    self.last_click = Some(Instant::now());
                    events.send(Command::ToggleWindowVisibility);
                }
            }
            WM_RBUTTONUP => match self.menu(state, shared) {
                Ok(Some(command)) => {
                    events.send(command);
                }
                Ok(None) => {}
                Err(error) => events.diagnostic(format!("Tray menu: {error}")),
            },
            _ => {}
        }
    }

    fn menu(&self, state: &Snapshot, shared: &Shared) -> io::Result<Option<Command>> {
        let menu = Menu::new()?;
        let restore = self.hidden
            || self
                .valid_console()
                .is_some_and(|hwnd| unsafe { IsIconic(hwnd) } != 0);
        let visibility = if restore {
            w!("Show window")
        } else {
            w!("Hide window")
        };
        let play_pause = if state.status == PlaybackStatus::Playing {
            w!("Pause")
        } else {
            w!("Play")
        };
        menu.add(1, visibility.as_ptr(), self.valid_console().is_some())?;
        menu.add(2, play_pause.as_ptr(), state.can_pause || state.can_play)?;
        menu.add(3, w!("Next track").as_ptr(), state.can_next)?;
        menu.add(4, w!("Previous track").as_ptr(), state.can_previous)?;
        menu.add(5, w!("Quit").as_ptr(), true)?;
        let mut cursor = POINT::default();
        unsafe {
            if GetCursorPos(&mut cursor) == 0 {
                return Err(io::Error::last_os_error());
            }
            SetForegroundWindow(self.window);
            if shared.stopping() {
                return Ok(None);
            }
            let selected = TrackPopupMenu(
                menu.0,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                cursor.x,
                cursor.y,
                0,
                self.window,
                null(),
            );
            // Required by the shell for subsequent tray menus to dismiss correctly.
            PostMessageW(self.window, WM_NULL, 0, 0);
            Ok(match selected {
                1 if restore => Some(Command::ShowWindow),
                1 => Some(Command::ToggleWindowVisibility),
                2 => Some(Command::TogglePlayPause),
                3 => Some(Command::Next),
                4 => Some(Command::Previous),
                5 => Some(Command::Quit),
                _ => None,
            })
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.show(false);
        self.remove_icon();
    }
}

fn visible_console() -> Option<HWND> {
    // ConPTY can return a bookkeeping HWND. Never infer the enclosing terminal
    // from a foreground window, which could contain other people's tabs or panes.
    let hwnd = unsafe { GetConsoleWindow() };
    if std::env::var_os("WT_SESSION").is_none()
        && !hwnd.is_null()
        && unsafe { IsWindowVisible(hwnd) } != 0
    {
        Some(hwnd)
    } else {
        None
    }
}

struct Menu(HMENU);

impl Menu {
    fn new() -> io::Result<Self> {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(menu))
        }
    }

    fn add(&self, id: usize, label: *const u16, enabled: bool) -> io::Result<()> {
        let flags = MF_STRING | if enabled { MF_ENABLED } else { MF_GRAYED };
        if unsafe { AppendMenuW(self.0, flags, id, label) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        unsafe { DestroyMenu(self.0) };
    }
}
