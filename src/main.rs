mod app;
mod cache;
mod config;
mod core;
#[cfg(target_os = "linux")]
mod hot;
mod ui;
mod update;

use app::App;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    disable_raw_mode, enable_raw_mode,
};
use crossterm::{cursor::Show, execute};
use ratatui::Terminal;
use ratatui::widgets::Paragraph;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use ui::terminal_graphics::{GraphicsProtocol, TerminalCaps, probe};

#[derive(Default)]
struct TerminalSession {
    protocol: GraphicsProtocol,
    enhanced_input: bool,
    enhanced_keyboard: bool,
    keypad: bool,
    /// Another program takes over the screen as it is.
    handed_over: bool,
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        if std::thread::panicking() {
            let _ = ui::terminal_graphics::erase_all(self.protocol, &mut stdout);
        }
        if self.enhanced_input {
            let _ = execute!(stdout, DisableBracketedPaste, DisableMouseCapture);
        }
        if self.enhanced_keyboard {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        }
        if self.keypad {
            let _ = io::Write::write_all(&mut stdout, b"\x1b>");
        }
        if !self.handed_over {
            let _ = execute!(stdout, LeaveAlternateScreen, Show);
        }
        let _ = disable_raw_mode();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Play {
        paths: Vec<PathBuf>,
        compatibility: bool,
    },
    Help,
    Version,
    CacheInfo,
    ClearCache,
    Update,
    #[cfg(target_os = "linux")]
    Renew,
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> Action {
    let args: Vec<_> = args.into_iter().collect();
    if let [argument] = args.as_slice() {
        match argument.to_str() {
            Some("--version") => return Action::Version,
            Some("--help") => return Action::Help,
            Some("--cache-info") => return Action::CacheInfo,
            Some("--clear-cache") => return Action::ClearCache,
            Some("--update") => return Action::Update,
            #[cfg(target_os = "linux")]
            Some("--renew") => return Action::Renew,
            _ => {}
        }
    }
    let mut paths = Vec::new();
    let mut compatibility = false;
    let mut positional = false;
    for arg in args {
        if !positional {
            match arg.to_str() {
                Some("--") => {
                    positional = true;
                    continue;
                }
                Some("--ascii" | "--compatibility") => {
                    compatibility = true;
                    continue;
                }
                _ => {}
            }
        }
        paths.push(PathBuf::from(arg));
    }
    Action::Play {
        paths,
        compatibility,
    }
}

/// glibc gives every thread that allocates its own malloc arena; with a dozen
/// mostly idle worker threads that is ~2-3 MB of RSS for nothing.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn limit_malloc_arenas() {
    const M_ARENA_MAX: i32 = -8;
    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
    }
    // SAFETY: mallopt only adjusts allocator tuning; called before any thread starts.
    unsafe {
        mallopt(M_ARENA_MAX, 2);
    }
}

/// Gives freed memory back to the system: reading the library and each track
/// leaves glibc's heap several times the size of what is in use (33 of 42 MB
/// after twenty minutes). Takes a fraction of a millisecond.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_memory() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    // SAFETY: malloc_trim only returns free heap pages to the kernel.
    unsafe {
        malloc_trim(0);
    }
}
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_memory() {}

/// A release archive carries ffmpeg in `music-tools` beside the program: put
/// that folder first on PATH, so it is the one used whatever the system has
/// or lacks. The program's own path is the real file's, so a link to `music`
/// elsewhere works.
fn use_bundled_tools() {
    let Some(tools) = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("music-tools"))) else { return };
    if !tools.is_dir() {
        return;
    }
    let mut paths = vec![tools];
    if std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).next() == paths.first().cloned()) {
        return;
    }
    paths.extend(std::env::var_os("PATH").iter().flat_map(std::env::split_paths));
    if let Ok(joined) = std::env::join_paths(paths) {
        // SAFETY: the first thing main does; no other thread exists yet.
        unsafe { std::env::set_var("PATH", joined) };
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "linux")]
    let before = hot::handed();
    #[cfg(not(target_os = "linux"))]
    let before = None;
    use_bundled_tools();
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    limit_malloc_arenas();
    std::panic::set_hook(Box::new(|info| {
        if core::diagnostics::panics_are_quiet() {
            return;
        }
        eprintln!("{}", core::diagnostics::redact(&info.to_string()));
        let backtrace = std::backtrace::Backtrace::capture();
        if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
            eprintln!("{}", core::diagnostics::redact(&backtrace.to_string()));
        }
    }));
    match parse_args(std::env::args_os().skip(1)) {
        Action::Version => println!("music-cli {}", env!("CARGO_PKG_VERSION")),
        Action::Help => println!(
            "music [--ascii] [--] [PATH ...]\n  --ascii        Compatibility mode for this run\n  --cache-info   Show data and cache paths and sizes\n  --clear-cache  Remove library and lyrics caches\n  --update       Install the newest release in place of this one; open players go on as it\n  --renew        Open players go on as this version, with their song\n  --version      Print the version"
        ),
        Action::CacheInfo => cache::print_info()?,
        Action::ClearCache => cache::clear()?,
        Action::Update => update::run()?,
        #[cfg(target_os = "linux")]
        Action::Renew => hot::renew()?,
        Action::Play {
            paths,
            compatibility,
        } => run(paths, compatibility, before)?,
    }
    Ok(())
}

fn run(
    paths: Vec<PathBuf>,
    compatibility: bool,
    before: Option<serde_json::Value>,
) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    let hot = hot::Hot::listen()?;
    #[cfg(target_os = "linux")]
    let mut next: Option<serde_json::Value> = None;
    let compatibility = compatibility || ui::appearance::auto_compatibility();
    enable_raw_mode()?;
    let mut session = TerminalSession::default();
    let mut stdout = io::stdout();
    if before.is_none() {
        execute!(stdout, EnterAlternateScreen)?;
    }
    // Stdout is line-buffered; a frame would otherwise flush on every newline.
    let backend = ui::lean_backend::LeanBackend::new(io::BufWriter::with_capacity(1 << 16, stdout));
    let mut terminal = Terminal::new(backend)?;
    if before.is_none() {
        terminal.clear()?;
        terminal.draw(|frame| {
            frame.render_widget(Paragraph::new("music-cli - Loading..."), frame.area());
        })?;
    }

    let mut app = App::new(paths, compatibility, before.as_ref())
        .map_err(|error| io::Error::other(core::diagnostics::redact(&error)))?;
    // Display the interface immediately, before the capability probe waits for replies.
    #[cfg(target_os = "linux")]
    let known = before.as_ref().and_then(|before| {
        let caps = TerminalCaps::from_before(&before["terminal"])?;
        Some((caps, before["keyboard"].as_bool()?))
    });
    #[cfg(not(target_os = "linux"))]
    let known: Option<(TerminalCaps, bool)> = None;
    if let Some((caps, _)) = known {
        app.graphics.set_caps(caps);
    }
    if before.is_some() {
        // over the picture of the version before, in one go
        execute!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
        terminal.clear()?;
    }
    terminal.draw(|frame| ui::draw(frame, &mut app))?;
    if before.is_some() {
        execute!(terminal.backend_mut(), EndSynchronizedUpdate)?;
    }
    drop(before);
    let replay = if app.compatibility_mode() {
        Vec::new()
    } else {
        session.enhanced_input = true;
        execute!(
            terminal.backend_mut(),
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        let (caps, replay, keyboard_enhancements) = match known {
            Some((caps, keyboard)) => (caps, Vec::new(), keyboard),
            None => probe(terminal.backend_mut()),
        };
        if keyboard_enhancements {
            let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES;
            match execute!(terminal.backend_mut(), PushKeyboardEnhancementFlags(flags)) {
                Ok(()) => session.enhanced_keyboard = true,
                Err(error) => {
                    app.set_status(format!("Enhanced terminal input unavailable: {error}"))
                }
            }
        }
        // Without that protocol st sends Delete as F1 and Ctrl+Delete as the
        // start of a mouse report, unless the keypad is in application mode.
        if !session.enhanced_keyboard {
            io::Write::write_all(terminal.backend_mut(), b"\x1b=")?;
            session.keypad = true;
        }
        session.protocol = caps.protocol();
        app.graphics.set_caps(caps);
        replay
    };

    let mut replay = replay.into_iter();
    let background = core::media_controls::Background::start();

    let mut last_tick = Instant::now();
    let mut last_trim = Instant::now();

    let res = (|| -> io::Result<()> {
        while !app.should_quit {
            let now = Instant::now();
            let dt = now.duration_since(last_tick).as_secs_f32().min(0.1);
            last_tick = now;
            if now.duration_since(last_trim) >= Duration::from_secs(20) {
                last_trim = now;
                trim_memory();
            }

            app.tick(dt);
            for message in background.diagnostics.try_iter() {
                app.record_background_diagnostic(&message);
            }
            // Bound the work on each frame even if another process floods the session bus.
            for command in background.commands.try_iter().take(64) {
                app.media_command(command);
                if app.should_quit {
                    return Ok(());
                }
            }
            #[cfg(target_os = "linux")]
            if hot.asked() {
                if let Some(when) = app.busy_with() {
                    app.set_status(format!("The new version takes over {when}"));
                } else {
                    hot.done();
                    match hot.check() {
                        Ok(()) => {
                            next = Some(app.state_for_next());
                            return Ok(());
                        }
                        Err(message) => app.set_status(message),
                    }
                }
            }
            background.publish(app.media_snapshot());
            terminal.draw(|f| ui::draw(f, &mut app))?;
            if app.graphics.prepare_output(terminal.backend_mut())? {
                terminal.clear()?;
                terminal.draw(|f| ui::draw(f, &mut app))?;
            }
            app.graphics.present(terminal.backend_mut())?;
            io::Write::flush(terminal.backend_mut())?;
            for event in replay.by_ref() {
                if matches!(event, event::Event::Resize(..)) {
                    terminal.backend_mut().forget_size();
                }
                ui::input::handle_event(&mut app, event);
                if app.should_quit {
                    return Ok(());
                }
            }

            let elapsed = now.elapsed();
            let timeout = app.frame_interval().saturating_sub(elapsed);
            if event::poll(timeout)? {
                let evt = event::read()?;
                if matches!(evt, event::Event::Resize(..)) {
                    terminal.backend_mut().forget_size();
                }
                ui::input::handle_event(&mut app, evt);
                // Drain any queued input events in the same frame
                while event::poll(Duration::ZERO)? {
                    let next = event::read()?;
                    if matches!(next, event::Event::Resize(..)) {
                        terminal.backend_mut().forget_size();
                    }
                    ui::input::handle_event(&mut app, next);
                    if app.should_quit {
                        break;
                    }
                }
            }
        }
        Ok(())
    })();

    drop(background);
    let cleanup = app.graphics.cleanup(terminal.backend_mut());
    if res.is_err() || cleanup.is_err() {
        let _ = ui::terminal_graphics::erase_all(session.protocol, terminal.backend_mut());
    }
    let _ = io::Write::flush(terminal.backend_mut());
    #[cfg(target_os = "linux")]
    if let Some(state) = &mut next {
        session.handed_over = true;
        state["terminal"] = serde_json::json!(app.graphics.caps().for_next());
        state["keyboard"] = session.enhanced_keyboard.into();
        state["song"] = app.song_for_next();
    }
    drop(session);
    let config_error = app.shutdown();
    #[cfg(target_os = "linux")]
    if let Some(state) = next {
        // Whatever it lent the terminal or other programs is given back: the
        // new program does not know of it.
        drop(app);
        let error = hot.go(state.to_string().as_bytes());
        let _ = execute!(io::stdout(), LeaveAlternateScreen, Show);
        return Err(io::Error::other(format!("The new version did not start ({error})")));
    }
    if let Some(error) = config_error {
        eprintln!("{}", core::diagnostics::redact(error));
    }
    res?;
    cleanup?;
    Ok(())
}
