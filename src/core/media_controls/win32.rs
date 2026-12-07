mod smtc;
mod tray;

use super::hotkey::{Hotkey, HotkeyAction, Key};
use super::{Command, Events, Shared, WindowAction};
use crate::config::AppConfig;
use crossbeam_channel::{Receiver, Sender, bounded};
use std::ffi::c_void;
use std::io;
use std::ptr::null;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use windows::core::w;
use windows_sys::Win32::Foundation::{
    ERROR_HOTKEY_ALREADY_REGISTERED, HWND, LPARAM, LRESULT, WAIT_FAILED, WPARAM,
};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
    VK_DOWN, VK_F1, VK_LEFT, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK,
    VK_RIGHT, VK_SPACE, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const TRAY_CALLBACK: u32 = WM_APP + 1;
const TRAY_EVENT: u32 = WM_APP + 2;
const TASKBAR_RESTART: u32 = WM_APP + 3;
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static CTRL_WINDOW: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static CTRL_QUIT: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Preferences {
    hotkeys_enabled: bool,
    bindings: [String; 3],
    tray_enabled: bool,
}

pub(super) struct Handle {
    preferences: Arc<Mutex<Preferences>>,
    window_commands: Sender<WindowAction>,
}

impl Handle {
    pub fn configure(&mut self, config: &AppConfig) {
        let mut prefs = self.preferences.lock().unwrap();
        prefs.hotkeys_enabled = config.global_hotkeys_enabled;
        prefs.tray_enabled = config.tray_enabled;
        for (binding, action) in prefs.bindings.iter_mut().zip(HotkeyAction::ALL) {
            if binding != action.field(config) {
                binding.clone_from(action.field(config));
            }
        }
    }

    pub fn window(&self, action: WindowAction) {
        let _ = self.window_commands.try_send(action);
    }

    pub fn close_menu(&self) {
        close_menu();
    }
}

pub(super) fn start(shared: Arc<Shared>, events: Events) -> io::Result<(JoinHandle<()>, Handle)> {
    let preferences = Arc::new(Mutex::new(Preferences::default()));
    let (window_commands, requests) = bounded(8);
    let handle = Handle {
        preferences: Arc::clone(&preferences),
        window_commands,
    };
    let worker = thread::Builder::new()
        .name("music-win32-media".into())
        .spawn(move || {
            if let Err(error) = run(&shared, &events, &preferences, requests) {
                events.diagnostic(format!("Windows background controls: {error}"));
            }
        })?;
    Ok((worker, handle))
}

fn run(
    shared: &Shared,
    events: &Events,
    preferences: &Mutex<Preferences>,
    requests: Receiver<WindowAction>,
) -> io::Result<()> {
    let window = Window::create()?;
    let _console_handler = ConsoleHandler::install()
        .map_err(|error| {
            events.diagnostic(format!("Ctrl+C handler: {error}"));
        })
        .ok();
    let apartment = smtc::Apartment::initialize();
    let mut smtc = match apartment
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|_| smtc::Smtc::new(window.0, events))
    {
        Ok(smtc) => Some(smtc),
        Err(error) => {
            events.diagnostic(format!("SMTC unavailable: {error}"));
            None
        }
    };
    let mut hotkeys = Hotkeys::default();
    let mut tray = tray::Tray::new(window.0);
    let mut previous = Preferences::default();
    let mut message = MSG::default();
    while !shared.stopping() {
        if CTRL_QUIT.load(Ordering::Acquire) && events.send(Command::Quit) {
            CTRL_QUIT.store(false, Ordering::Release);
        }
        let current = preferences.lock().unwrap().clone();
        if current.hotkeys_enabled != previous.hotkeys_enabled
            || current.bindings != previous.bindings
        {
            hotkeys.configure(&current, events);
        }
        if current.tray_enabled != previous.tray_enabled {
            tray.configure(current.tray_enabled, events);
        }
        previous = current;
        let state = shared.snapshot();
        if let Some(session) = &mut smtc
            && let Err(error) = session.sync(state.clone())
        {
            events.diagnostic(format!("SMTC disabled after update error: {error}"));
            smtc = None;
        }
        for action in requests.try_iter().take(8) {
            tray.window(action, events);
        }
        tray.refresh_focus();
        // All HWND and shell calls stay on this thread. App state never waits for the pump.
        if unsafe { MsgWaitForMultipleObjectsEx(0, null(), 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE) }
            == WAIT_FAILED
        {
            return Err(io::Error::last_os_error());
        }
        for _ in 0..64 {
            if shared.stopping()
                || unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } == 0
            {
                break;
            }
            match message.message {
                WM_QUIT => return Ok(()),
                WM_HOTKEY => hotkeys.dispatch(&message, events),
                TRAY_EVENT => tray.event(message.lParam as u32, &state, shared, events),
                TASKBAR_RESTART => tray.restart(previous.tray_enabled, events),
                _ => unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                },
            }
        }
    }
    Ok(())
}

struct Window(HWND);

impl Window {
    fn create() -> io::Result<Self> {
        let class = w!("music-cli.background");
        unsafe {
            let instance = GetModuleHandleW(null());
            if instance.is_null() {
                return Err(io::Error::last_os_error());
            }
            let descriptor = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..Default::default()
            };
            if RegisterClassW(&descriptor) == 0 {
                return Err(io::Error::last_os_error());
            }
            TASKBAR_CREATED.store(
                RegisterWindowMessageW(w!("TaskbarCreated").as_ptr()),
                Ordering::Relaxed,
            );
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.as_ptr(),
                w!("music-cli").as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                let error = io::Error::last_os_error();
                UnregisterClassW(class.as_ptr(), instance);
                return Err(error);
            }
            CTRL_WINDOW.store(hwnd, Ordering::Release);
            Ok(Self(hwnd))
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        CTRL_WINDOW.store(std::ptr::null_mut(), Ordering::Release);
        unsafe {
            DestroyWindow(self.0);
            UnregisterClassW(
                w!("music-cli.background").as_ptr(),
                GetModuleHandleW(null()),
            );
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Keep callbacks reentrant. Dispatch tray work in the outer pump, not inside Win32.
    unsafe {
        if message == TRAY_CALLBACK {
            PostThreadMessageW(GetCurrentThreadId(), TRAY_EVENT, 0, lparam);
            0
        } else if message == WM_CANCELMODE {
            EndMenu();
            DefWindowProcW(hwnd, message, wparam, lparam)
        } else if message != 0 && message == TASKBAR_CREATED.load(Ordering::Relaxed) {
            PostThreadMessageW(GetCurrentThreadId(), TASKBAR_RESTART, 0, 0);
            0
        } else {
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
    }
}

struct ConsoleHandler;

impl ConsoleHandler {
    fn install() -> io::Result<Self> {
        CTRL_QUIT.store(false, Ordering::Release);
        if unsafe { SetConsoleCtrlHandler(Some(console_ctrl), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self)
    }
}

impl Drop for ConsoleHandler {
    fn drop(&mut self) {
        let _ = unsafe { SetConsoleCtrlHandler(Some(console_ctrl), 0) };
    }
}

unsafe extern "system" fn console_ctrl(event: u32) -> i32 {
    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        CTRL_QUIT.store(true, Ordering::Release);
        close_menu();
        1
    } else {
        0
    }
}

fn close_menu() {
    let window = CTRL_WINDOW.load(Ordering::Acquire);
    if !window.is_null() {
        unsafe { PostMessageW(window, WM_CANCELMODE, 0, 0) };
    }
}

#[derive(Default)]
struct Hotkeys {
    registered: [Option<Hotkey>; 3],
}

impl Hotkeys {
    fn configure(&mut self, prefs: &Preferences, events: &Events) {
        self.unregister();
        if !prefs.hotkeys_enabled {
            return;
        }
        let mut configured = Vec::new();
        for (index, action) in HotkeyAction::ALL.into_iter().enumerate() {
            let input = &prefs.bindings[index];
            let hotkey = match input.parse::<Hotkey>() {
                Ok(hotkey) => hotkey,
                Err(error) => {
                    events.diagnostic(format!("Hotkey '{}': {error}", action.label()));
                    continue;
                }
            };
            if configured.contains(&hotkey) {
                events.diagnostic(format!("Hotkey {hotkey} is assigned more than once"));
                continue;
            }
            configured.push(hotkey);
            let (mods, key) = native_binding(hotkey);
            if unsafe {
                RegisterHotKey(
                    std::ptr::null_mut(),
                    index as i32 + 1,
                    mods | MOD_NOREPEAT,
                    key,
                )
            } == 0
            {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(ERROR_HOTKEY_ALREADY_REGISTERED as i32) {
                    events.diagnostic(format!(
                        "Hotkey {hotkey} is already used by another program"
                    ));
                } else {
                    events.diagnostic(format!("Hotkey {hotkey} unavailable: {error}"));
                }
                continue;
            }
            self.registered[index] = Some(hotkey);
        }
    }

    fn unregister(&mut self) {
        for (index, binding) in self.registered.iter_mut().enumerate() {
            if binding.take().is_some() {
                unsafe { UnregisterHotKey(std::ptr::null_mut(), index as i32 + 1) };
            }
        }
    }

    fn dispatch(&self, message: &MSG, events: &Events) {
        let index = message.wParam.wrapping_sub(1);
        let Some(Some(hotkey)) = self.registered.get(index) else {
            return;
        };
        let (mods, key) = native_binding(*hotkey);
        let packed = message.lParam as u32;
        // Ignore queued notifications from a just-replaced binding.
        if packed >> 16 == key && (packed & 0x000f) == mods {
            let command = match HotkeyAction::ALL[index] {
                HotkeyAction::PlayPause => Command::TogglePlayPause,
                HotkeyAction::Next => Command::Next,
                HotkeyAction::Previous => Command::Previous,
            };
            events.send(command);
        }
    }
}

impl Drop for Hotkeys {
    fn drop(&mut self) {
        self.unregister();
    }
}

fn native_binding(hotkey: Hotkey) -> (u32, u32) {
    let mut mods = 0;
    for (flag, native) in [
        (Hotkey::CTRL, MOD_CONTROL),
        (Hotkey::ALT, MOD_ALT),
        (Hotkey::SHIFT, MOD_SHIFT),
        (Hotkey::SUPER, MOD_WIN),
    ] {
        if hotkey.modifiers & flag != 0 {
            mods |= native;
        }
    }
    let key = match hotkey.key {
        Key::Space => VK_SPACE,
        Key::Left => VK_LEFT,
        Key::Right => VK_RIGHT,
        Key::Up => VK_UP,
        Key::Down => VK_DOWN,
        Key::Alphanumeric(ch) => u16::from(ch),
        Key::Function(n) => VK_F1 + u16::from(n) - 1,
        Key::MediaPlayPause => VK_MEDIA_PLAY_PAUSE,
        Key::MediaNext => VK_MEDIA_NEXT_TRACK,
        Key::MediaPrev => VK_MEDIA_PREV_TRACK,
    };
    (mods, u32::from(key))
}
