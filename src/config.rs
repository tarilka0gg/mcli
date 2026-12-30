use crate::app::local::LocalView;
use crate::core::AtomicU64;
use crate::core::audio::eq::EqSettings;
use crate::core::library::{
    AudioProbe, dir_contains_audio, is_supported_audio, real_directory, regular_file,
};
use crate::core::types::{
    CoverMode, GlyphPalette, IconSet, OutputMode, PlayerView, RepeatMode, SortDir, SortField,
    SourceTab, SpotifyPlayer, VisualizerMode, ZenLayout,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

/// The `z` steps of the cover's mini ASCII: times finer than the terminal grid.
pub const ART_SCALES: [f32; 5] = [1.0, 2.0, 3.0, 4.0, 5.0];

/// The `z` step closest to `scale`.
pub fn nearest_scale(scale: f32) -> f32 {
    ART_SCALES
        .into_iter()
        .min_by(|a, b| (a - scale).abs().total_cmp(&(b - scale).abs()))
        .unwrap_or(1.0)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AppConfig {
    pub version: u32,
    pub library_roots: Vec<PathBuf>,
    pub volume: f32,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub icon_set: IconSet,
    pub compatibility_mode: bool,
    pub sort_field: SortField,
    pub sort_dir: SortDir,
    pub cover_mode: CoverMode,
    pub glyph_palette: GlyphPalette,
    pub visualizer_mode: VisualizerMode,
    pub zen_layout: ZenLayout,
    pub active_tab: SourceTab,
    /// Local and SoundCloud. Not longer: three entries mean an old release's file.
    pub tab_views: [PlayerView; 2],
    pub spotify_view: PlayerView,
    pub youtube_view: PlayerView,
    pub spotify_player: SpotifyPlayer,
    /// The user's own app at developer.spotify.com.
    pub spotify_client_id: String,
    pub local_view: LocalView,
    pub zen_hands: bool,
    pub transition_particles: bool,
    /// Mini ASCII cover this many times finer than the terminal grid (`z`).
    pub art_scale: f32,
    pub audio_device: Option<String>,
    pub output_mode: OutputMode,
    pub equalizer: EqSettings,
    pub discord_rpc_enabled: bool,
    pub discord_rpc_client_id: String,
    /// Save every played SoundCloud track into the music folder.
    pub auto_save_played: bool,
    /// Play songs SoundCloud keeps to its own apps from YouTube.
    pub locked_from_youtube: bool,
    pub global_hotkeys_enabled: bool,
    pub hotkey_play_pause: String,
    pub hotkey_next: String,
    pub hotkey_previous: String,
    pub tray_enabled: bool,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

fn take_value<T: DeserializeOwned>(
    fields: &mut BTreeMap<String, serde_json::Value>,
    name: &str,
) -> Option<T> {
    serde_json::from_value(fields.remove(name)?).ok()
}

impl<'de> Deserialize<'de> for AppConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut fields = BTreeMap::deserialize(deserializer)?;
        let mut config = Self::default();
        let legacy_root: Option<PathBuf> = take_value(&mut fields, "music_dir");
        config.library_roots = take_value(&mut fields, "library_roots").unwrap_or_else(|| {
            legacy_root
                .filter(|path| !path.as_os_str().is_empty())
                .into_iter()
                .collect()
        });

        // A field from a newer release may be unreadable by this one. Keep the rest.
        macro_rules! read_fields {
            ($($field:ident),+ $(,)?) => {
                $(if let Some(value) = take_value(&mut fields, stringify!($field)) {
                    config.$field = value;
                })+
            };
        }
        read_fields!(
            version,
            volume,
            shuffle,
            repeat,
            icon_set,
            compatibility_mode,
            sort_field,
            sort_dir,
            cover_mode,
            glyph_palette,
            visualizer_mode,
            zen_layout,
            active_tab,
            spotify_view,
            youtube_view,
            spotify_player,
            spotify_client_id,
            local_view,
            zen_hands,
            transition_particles,
            art_scale,
            audio_device,
            output_mode,
            equalizer,
            discord_rpc_enabled,
            discord_rpc_client_id,
            auto_save_played,
            locked_from_youtube,
            global_hotkeys_enabled,
            hotkey_play_pause,
            hotkey_next,
            hotkey_previous,
            tray_enabled,
        );
        if let Some(serde_json::Value::Array(mut views)) = fields.remove("tab_views") {
            // Older releases stored more tabs; keep Local and SoundCloud
            // (five: Local, YouTube, Radio, Yandex, SoundCloud; three: Local, YouTube, SoundCloud).
            match views.len() {
                5 => views = vec![views[0].clone(), views[4].clone()],
                3 => views = vec![views[0].clone(), views[2].clone()],
                _ => {}
            }
            for (saved, value) in config.tab_views.iter_mut().zip(views) {
                if let Ok(view) = serde_json::from_value(value) {
                    *saved = view;
                }
            }
        }
        // a step that is gone (1.5x) becomes the nearest one
        config.art_scale = nearest_scale(config.art_scale);
        config.extra = fields;
        if config.zen_layout == ZenLayout::Towers {
            config.zen_layout = ZenLayout::CoverLyrics;
            config.visualizer_mode = VisualizerMode::Bars;
        }
        Ok(config)
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: 1,
            library_roots: Vec::new(),
            volume: 0.85,
            shuffle: false,
            repeat: RepeatMode::Off,
            icon_set: IconSet::default(),
            compatibility_mode: false,
            sort_field: SortField::Artist,
            sort_dir: SortDir::Asc,
            cover_mode: CoverMode::Disc,
            glyph_palette: GlyphPalette::AsciiMini,
            visualizer_mode: VisualizerMode::Bars,
            zen_layout: ZenLayout::CoverLyrics,
            active_tab: SourceTab::Local,
            tab_views: [PlayerView::Split; 2],
            spotify_view: PlayerView::Split,
            youtube_view: PlayerView::Split,
            spotify_player: SpotifyPlayer::BuiltIn,
            spotify_client_id: String::new(),
            local_view: LocalView::Tracks,
            zen_hands: false,
            transition_particles: true,
            art_scale: 1.0,
            audio_device: None,
            output_mode: OutputMode::Shared,
            equalizer: EqSettings::default(),
            discord_rpc_enabled: false,
            discord_rpc_client_id: String::new(),
            auto_save_played: true,
            locked_from_youtube: true,
            global_hotkeys_enabled: true,
            hotkey_play_pause: "Ctrl+Alt+Space".into(),
            hotkey_next: "Ctrl+Alt+Right".into(),
            hotkey_previous: "Ctrl+Alt+Left".into(),
            tray_enabled: true,
            extra: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    /// How the open tab is shown.
    pub fn view(&mut self) -> &mut PlayerView {
        match self.active_tab {
            SourceTab::Local => &mut self.tab_views[0],
            SourceTab::SoundCloud => &mut self.tab_views[1],
            SourceTab::Spotify => &mut self.spotify_view,
            SourceTab::YouTube => &mut self.youtube_view,
        }
    }
}

pub fn app_data_dir() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(resolve_app_data_dir).clone()
}

fn resolve_app_data_dir() -> PathBuf {
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        && local.is_absolute()
    {
        return local.join("term-player");
    }

    #[cfg(not(windows))]
    if let Some(path) = unix_config_dir(
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
        std::env::home_dir,
    ) {
        return path;
    }

    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".term-player")
}

#[cfg(any(not(windows), test))]
fn unix_config_dir(
    xdg: Option<PathBuf>,
    home: Option<PathBuf>,
    fallback_home: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(xdg) = xdg.filter(|path| path.is_absolute()) {
        return Some(xdg.join("term-player"));
    }
    home.filter(|path| path.is_absolute())
        .or_else(|| fallback_home().filter(|path| path.is_absolute()))
        .map(|path| path.join(".config").join("term-player"))
}

fn config_path() -> &'static Path {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| app_data_dir().join("config.json"))
}

pub fn library_cache_path() -> PathBuf {
    app_data_dir().join("library_cache.json")
}

pub fn lyrics_cache_dir() -> PathBuf {
    app_data_dir().join("lyrics_cache")
}

pub fn load_config() -> (AppConfig, Option<String>) {
    match read_config(config_path()) {
        Ok(config) => (config, None),
        Err(error) => (
            AppConfig::default(),
            Some(format!("Could not read settings: {error}")),
        ),
    }
}

fn read_config(path: &Path) -> io::Result<AppConfig> {
    match fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .map_err(|error| io::Error::other(format!("invalid JSON, line {}", error.line()))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(AppConfig::default()),
        Err(err) => Err(err),
    }
}

pub fn save_config_changes(previous: &AppConfig, current: &AppConfig) -> io::Result<()> {
    write_config_changes(config_path(), previous, current)
}

pub(crate) fn write_config_changes(
    path: &Path,
    previous: &AppConfig,
    current: &AppConfig,
) -> io::Result<()> {
    save_config_changes_at(path, previous, current, |cfg| {
        atomic_write(path, &serde_json::to_vec_pretty(cfg)?)
    })
}

fn save_config_changes_at(
    path: &Path,
    previous: &AppConfig,
    current: &AppConfig,
    write: impl FnOnce(&AppConfig) -> io::Result<()>,
) -> io::Result<()> {
    if previous == current {
        return Ok(());
    }

    let _lock = lock_atomic_write(path)?;
    let mut saved = read_config(path)?;
    if merge_config_changes(&mut saved, previous, current) {
        write(&saved)?;
    }
    Ok(())
}

pub fn lock_atomic_write(path: &Path) -> io::Result<fs::File> {
    // Keep the lock separate from the file replaced by the atomic rename.
    fs::create_dir_all(parent_dir(path))?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    Ok(lock)
}

fn merge_config_changes(saved: &mut AppConfig, previous: &AppConfig, current: &AppConfig) -> bool {
    let mut dirty = false;
    macro_rules! merge {
        ($($($field:ident).+),+ $(,)?) => {
            $(
                if previous.$($field).+ != current.$($field).+ && saved.$($field).+ != current.$($field).+ {
                    saved.$($field).+ = current.$($field).+.clone();
                    dirty = true;
                }
            )+
        };
    }
    merge!(
        library_roots,
        volume,
        shuffle,
        repeat,
        icon_set,
        compatibility_mode,
        sort_field,
        sort_dir,
        cover_mode,
        glyph_palette,
        visualizer_mode,
        zen_layout,
        active_tab,
        spotify_view,
        youtube_view,
        spotify_player,
        spotify_client_id,
        local_view,
        zen_hands,
        transition_particles,
        art_scale,
        auto_save_played,
        locked_from_youtube,
        equalizer.enabled,
        equalizer.preset,
        equalizer.custom_gains,
        discord_rpc_enabled,
        discord_rpc_client_id,
    );
    for (index, view) in saved.tab_views.iter_mut().enumerate() {
        if previous.tab_views[index] != current.tab_views[index]
            && *view != current.tab_views[index]
        {
            *view = current.tab_views[index];
            dirty = true;
        }
    }
    let current_output = (&current.audio_device, current.output_mode);
    let previous_output = (&previous.audio_device, previous.output_mode);
    if previous_output != current_output
        && (&saved.audio_device, saved.output_mode) != current_output
    {
        saved.audio_device.clone_from(&current.audio_device);
        saved.output_mode = current.output_mode;
        dirty = true;
    }
    dirty
}

#[derive(Debug, PartialEq, Eq)]
pub enum LibraryOrigin {
    Cli,
    Cwd,
    Saved,
    /// The system Music folder, used when nothing else is known.
    DefaultMusic,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StartupLibrary {
    Ready {
        roots: Vec<PathBuf>,
        origin: LibraryOrigin,
    },
    SingleFile(PathBuf),
    NeedsPicker(Option<String>),
}

pub fn resolve_startup_library(cli_paths: &[PathBuf], cfg: &AppConfig) -> StartupLibrary {
    // The home folder is where a terminal opens, not a chosen music folder.
    let home = std::env::home_dir();
    let cwd = std::env::current_dir()
        .ok()
        .filter(|cwd| home.as_ref() != Some(cwd));
    resolve_startup_library_at(
        cli_paths,
        cfg,
        cwd.as_deref(),
        default_music_dir().as_deref(),
    )
}

/// The user's Music folder: XDG_MUSIC_DIR from user-dirs.dirs, else ~/Music
/// (%USERPROFILE%\Music on Windows). Only returned if it exists.
pub fn default_music_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let candidate = std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join("Music"));
    #[cfg(not(windows))]
    let candidate = {
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        fs::read_to_string(config.join("user-dirs.dirs"))
            .ok()
            .and_then(|text| xdg_music_dir(&text, &home))
            .or_else(|| Some(home.join("Music")))
    };
    candidate.filter(|path| path.is_dir())
}

/// Parses `XDG_MUSIC_DIR="$HOME/Music"` from a user-dirs.dirs file.
#[cfg(not(windows))]
fn xdg_music_dir(text: &str, home: &Path) -> Option<PathBuf> {
    let value = text
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("XDG_MUSIC_DIR="))?
        .trim_matches('"');
    let path = match value.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => PathBuf::from(value),
    };
    // A value equal to $HOME means "disabled" in xdg-user-dirs.
    (path.is_absolute() && path != home).then_some(path)
}

fn resolve_startup_library_at(
    cli_paths: &[PathBuf],
    cfg: &AppConfig,
    cwd: Option<&Path>,
    default_music: Option<&Path>,
) -> StartupLibrary {
    if !cli_paths.is_empty() {
        if let [path] = cli_paths
            && let Ok((file, _)) = identify_path(path)
            && file.is_file()
        {
            if !is_supported_audio(&file) {
                return StartupLibrary::NeedsPicker(Some(format!(
                    "Unsupported audio file: {}",
                    path.display()
                )));
            }
            return match fs::File::open(&file) {
                Ok(_) => StartupLibrary::SingleFile(file),
                Err(error) => StartupLibrary::NeedsPicker(Some(format!(
                    "File unavailable: {} ({error})",
                    path.display()
                ))),
            };
        }
        return match normalize_roots(cli_paths) {
            Ok(roots) => StartupLibrary::Ready {
                roots,
                origin: LibraryOrigin::Cli,
            },
            Err(message) => StartupLibrary::NeedsPicker(Some(message)),
        };
    }
    if !cfg.library_roots.is_empty() {
        let paths: Vec<_> = cfg
            .library_roots
            .iter()
            .map(|path| path.to_str().map_or_else(|| path.clone(), expand_user_path))
            .collect();
        return match normalize_roots(&paths) {
            Ok(roots) => StartupLibrary::Ready {
                roots,
                origin: LibraryOrigin::Saved,
            },
            Err(message) => StartupLibrary::NeedsPicker(Some(message)),
        };
    }
    // A folder that holds the Music folder (/, /home) is not one either.
    if let Some(cwd) = cwd
        && default_music.is_none_or(|music| music == cwd || !music.starts_with(cwd))
        && dir_contains_audio(cwd) == AudioProbe::Found
        && let Ok(roots) = normalize_roots(&[cwd])
    {
        return StartupLibrary::Ready {
            roots,
            origin: LibraryOrigin::Cwd,
        };
    }
    if let Some(music) = default_music
        && let Ok(roots) = normalize_roots(&[music])
    {
        return StartupLibrary::Ready {
            roots,
            origin: LibraryOrigin::DefaultMusic,
        };
    }
    StartupLibrary::NeedsPicker(None)
}

pub fn normalize_roots(paths: &[impl AsRef<Path>]) -> Result<Vec<PathBuf>, String> {
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    for path in paths {
        let path = path.as_ref();
        let (root, identity) = identify_path(path)
            .and_then(|(root, identity)| fs::read_dir(&root).map(|_| (root, identity)))
            .map_err(|error| format!("Folder unavailable: {} ({error})", path.display()))?;
        if seen.insert(identity) {
            roots.push(root);
        }
    }
    Ok(roots)
}

fn identify_path(path: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let absolute = std::path::absolute(path)?;
    let identity = absolute.canonicalize()?;
    // Keep ordinary Windows paths compatible with profiles and cache keys from v0.2.1.
    let path = if cfg!(windows) && (real_directory(&absolute) || regular_file(&absolute)) {
        absolute
    } else {
        identity.clone()
    };
    Ok((path, identity))
}

pub fn suggested_music_folders() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    // The Music folder comes first so it is the default choice.
    if let Some(music) = default_music_dir() {
        out.push((format!("Music ({})", music.display()), music));
    }
    if let Ok(cwd) = std::env::current_dir()
        && !out.iter().any(|(_, p)| p == &cwd)
    {
        out.push((format!("current folder ({})", cwd.display()), cwd));
    }
    #[cfg(windows)]
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let music = PathBuf::from(profile).join("Music");
        if music.is_dir() && !out.iter().any(|(_, p)| p == &music) {
            out.push((format!("Music ({})", music.display()), music));
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg_music) = std::env::var("XDG_MUSIC_DIR")
            && !xdg_music.is_empty()
        {
            let music = PathBuf::from(xdg_music);
            if music.is_dir() && !out.iter().any(|(_, p)| p == &music) {
                out.push((format!("Music ({})", music.display()), music));
            }
        }
        if let Ok(home) = std::env::var("HOME")
            && !home.is_empty()
        {
            for sub in ["Music", "Музыка"] {
                let music = PathBuf::from(&home).join(sub);
                if music.is_dir() && !out.iter().any(|(_, p)| p == &music) {
                    out.push((format!("Music ({})", music.display()), music));
                }
            }
        }
    }
    out
}

pub fn expand_user_path(raw: &str) -> PathBuf {
    #[cfg(not(windows))]
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    } else if raw == "~"
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home);
    }
    PathBuf::from(raw)
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_with_mode(path, bytes, 0o600)
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub fn atomic_write_with_mode(path: &Path, bytes: &[u8], _mode: u32) -> io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    let parent = parent_dir(path);
    fs::create_dir_all(parent)?;
    let (tmp, mut file) = loop {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".term-player-{}-{serial}.tmp", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(_mode);
        }
        match options.open(&tmp) {
            Ok(file) => break (tmp, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    // Same-directory rename replaces the target on both Unix and Windows.
    let result = written.and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "term-player-test-{}-{time}-{id}",
                std::process::id()
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn expected_path(path: &Path) -> PathBuf {
        if cfg!(windows) {
            std::path::absolute(path).unwrap()
        } else {
            path.canonicalize().unwrap()
        }
    }

    #[test]
    fn cli_directories_take_precedence_and_are_deduplicated() {
        let dir = TestDir::new();
        let root = dir.0.join("cli");
        fs::create_dir(&root).unwrap();
        fs::write(dir.0.join("cwd.mp3"), b"").unwrap();
        let args = [root.clone(), root.join("..").join("cli")];
        let cfg = AppConfig {
            library_roots: vec![dir.0.clone()],
            ..AppConfig::default()
        };
        assert_eq!(
            resolve_startup_library_at(&args, &cfg, Some(&dir.0), None),
            StartupLibrary::Ready {
                roots: vec![expected_path(&root)],
                origin: LibraryOrigin::Cli,
            }
        );
        let relative = normalize_roots(&[PathBuf::from(".")]).unwrap();
        assert_eq!(
            relative,
            vec![expected_path(&std::env::current_dir().unwrap())]
        );
    }

    #[test]
    fn cli_single_audio_file_is_a_separate_session() {
        let dir = TestDir::new();
        let file = dir.0.join("Песня.FLAC");
        fs::write(&file, b"").unwrap();
        let cfg = AppConfig {
            library_roots: vec![dir.0.clone()],
            ..AppConfig::default()
        };
        assert_eq!(
            resolve_startup_library_at(std::slice::from_ref(&file), &cfg, Some(&dir.0), None),
            StartupLibrary::SingleFile(expected_path(&file))
        );
        assert_eq!(cfg.library_roots, vec![dir.0.clone()]);
        assert!(matches!(
            resolve_startup_library_at(&[file, dir.0.clone()], &cfg, None, None),
            StartupLibrary::NeedsPicker(Some(_))
        ));
    }

    #[test]
    fn invalid_explicit_arguments_open_picker_with_a_reason() {
        let dir = TestDir::new();
        let invalid = dir.0.join("не музыка.txt");
        fs::write(&invalid, b"").unwrap();
        for path in [invalid, dir.0.join("нет такой папки")] {
            let StartupLibrary::NeedsPicker(Some(reason)) = resolve_startup_library_at(
                std::slice::from_ref(&path),
                &AppConfig::default(),
                Some(&dir.0),
                None,
            ) else {
                panic!("expected picker for {}", path.display());
            };
            assert!(reason.contains(&path.to_string_lossy().to_string()));
        }
    }

    #[test]
    fn cwd_with_nested_audio_is_discovered_only_without_saved_roots() {
        let dir = TestDir::new();
        let cwd = dir.0.join("Музыка");
        let deep = cwd.join("a").join("b").join("c");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("track.ogg"), b"").unwrap();
        let mut cfg = AppConfig::default();
        assert_eq!(
            resolve_startup_library_at(&[], &cfg, Some(&cwd), None),
            StartupLibrary::Ready {
                roots: vec![expected_path(&cwd)],
                origin: LibraryOrigin::Cwd,
            }
        );
        cfg.library_roots = vec![dir.0.clone()];
        assert_eq!(
            resolve_startup_library_at(&[], &cfg, Some(&cwd), None),
            StartupLibrary::Ready {
                roots: vec![expected_path(&dir.0)],
                origin: LibraryOrigin::Saved,
            }
        );
    }

    #[test]
    fn a_folder_above_the_music_folder_is_not_taken_for_the_library() {
        let dir = TestDir::new();
        let music = dir.0.join("Music");
        fs::create_dir_all(dir.0.join("Downloads")).unwrap();
        fs::create_dir_all(&music).unwrap();
        fs::write(dir.0.join("Downloads").join("voice.ogg"), b"").unwrap();
        assert_eq!(
            resolve_startup_library_at(&[], &AppConfig::default(), Some(&dir.0), Some(&music)),
            StartupLibrary::Ready {
                roots: vec![expected_path(&music)],
                origin: LibraryOrigin::DefaultMusic,
            }
        );
    }

    #[test]
    fn music_folder_is_the_default_when_nothing_else_is_known() {
        let dir = TestDir::new();
        let music = dir.0.join("Music");
        let cwd = dir.0.join("empty");
        fs::create_dir_all(&music).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let cfg = AppConfig::default();
        assert_eq!(
            resolve_startup_library_at(&[], &cfg, Some(&cwd), Some(&music)),
            StartupLibrary::Ready {
                roots: vec![expected_path(&music)],
                origin: LibraryOrigin::DefaultMusic,
            }
        );
        assert!(matches!(
            resolve_startup_library_at(&[], &cfg, Some(&cwd), None),
            StartupLibrary::NeedsPicker(None)
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn music_folder_is_read_from_user_dirs() {
        let home = Path::new("/home/someone");
        assert_eq!(
            xdg_music_dir("# comment\nXDG_MUSIC_DIR=\"$HOME/Audio\"\n", home),
            Some(PathBuf::from("/home/someone/Audio"))
        );
        assert_eq!(xdg_music_dir("XDG_MUSIC_DIR=\"$HOME/\"", home), None);
    }

    #[test]
    fn empty_or_inconclusive_cwd_uses_saved_roots() {
        let dir = TestDir::new();
        let cwd = dir.0.join("cwd");
        fs::create_dir(&cwd).unwrap();
        let cfg = AppConfig {
            library_roots: vec![dir.0.clone()],
            ..AppConfig::default()
        };
        for cwd in [cwd, dir.0.join("missing")] {
            assert_eq!(
                resolve_startup_library_at(&[], &cfg, Some(&cwd), None),
                StartupLibrary::Ready {
                    roots: vec![expected_path(&dir.0)],
                    origin: LibraryOrigin::Saved,
                }
            );
        }
    }

    #[test]
    fn unavailable_saved_root_opens_picker_and_keeps_saved_selection() {
        let dir = TestDir::new();
        let roots = vec![dir.0.clone(), dir.0.join("offline")];
        let cfg = AppConfig {
            library_roots: roots.clone(),
            ..AppConfig::default()
        };
        assert!(matches!(
            resolve_startup_library_at(&[], &cfg, Some(&dir.0), None),
            StartupLibrary::NeedsPicker(Some(_))
        ));
        assert_eq!(cfg.library_roots, roots);
    }

    #[test]
    fn five_tab_views_from_older_releases_keep_soundcloud_and_drop_removed_tabs() {
        let config: AppConfig = serde_json::from_str(
            r#"{"active_tab": "Radio", "tab_views": ["CoverOnly", "Split", "Split", "Split", "CoverLyrics"]}"#,
        )
        .unwrap();
        assert_eq!(config.active_tab, SourceTab::Local);
        assert_eq!(
            config.tab_views,
            [PlayerView::CoverOnly, PlayerView::CoverLyrics]
        );
    }

    #[test]
    fn legacy_config_defaults_to_unicode_icons() {
        let cfg: AppConfig = serde_json::from_str(
            r#"{
            "version": 1, "library_roots": ["D:\\Музыка"], "volume": 0.6,
            "shuffle": true, "repeat": "One", "sort_field": "Album",
            "sort_dir": "Desc", "cover_mode": "Disc", "glyph_palette": "Ascii",
            "visualizer_mode": "Bars", "zen_layout": "CoverLyrics",
            "transition_particles": false, "audio_device": null,
            "output_mode": "Shared", "favorite_stations": []
        }"#,
        )
        .unwrap();
        assert_eq!(cfg.version, 1);
        assert_eq!(cfg.library_roots, vec![PathBuf::from(r"D:\Музыка")]);
        assert_eq!(cfg.repeat, RepeatMode::One);
        assert_eq!(cfg.icon_set, IconSet::Unicode);
        assert!(cfg.shuffle);
        assert!(!cfg.transition_particles);
    }

    #[test]
    fn legacy_music_dir_and_other_fields_survive_unknown_or_partial_preferences() {
        let config: AppConfig = serde_json::from_str(
            r#"{
                "music_dir": "My Music", "cover_mode": "FutureMode", "glyph_palette": "Pixel",
                "volume": null, "active_tab": "SoundCloud", "ytm_save_session": true,
                "tab_views": ["CoverOnly", "FutureView"], "future_setting": {"enabled": true}
            }"#,
        )
        .unwrap();
        assert_eq!(config.library_roots, [PathBuf::from("My Music")]);
        assert_eq!(config.cover_mode, CoverMode::Disc);
        assert_eq!(config.glyph_palette, GlyphPalette::Pixel);
        assert_eq!(config.volume, 0.85);
        assert_eq!(config.active_tab, SourceTab::SoundCloud);
        assert_eq!(config.tab_views, [PlayerView::CoverOnly, PlayerView::Split]);
        let serialized = serde_json::to_value(&config).unwrap();
        assert_eq!(serialized["future_setting"]["enabled"], true);
        assert!(serialized.get("music_dir").is_none());
        assert_eq!(
            serde_json::from_value::<AppConfig>(serialized).unwrap(),
            config
        );
        let empty: AppConfig =
            serde_json::from_str(r#"{"library_roots":[],"music_dir":"old"}"#).unwrap();
        assert!(empty.library_roots.is_empty());
    }

    #[test]
    fn unix_config_directory_ignores_relative_xdg_and_keeps_absolute_xdg_even_if_unwritable() {
        let dir = TestDir::new();
        let xdg = dir.0.join("not-a-directory");
        fs::write(&xdg, b"blocked").unwrap();
        let home = dir.0.join("home");
        let expected = home.join(".config").join("term-player");
        assert_eq!(
            unix_config_dir(Some(xdg.clone()), Some(home.clone()), || None),
            Some(xdg.join("term-player"))
        );
        assert_eq!(
            unix_config_dir(Some("relative-xdg".into()), Some(home.clone()), || None),
            Some(expected.clone())
        );
        assert_eq!(unix_config_dir(None, None, || Some(home)), Some(expected));
    }

    #[test]
    fn first_save_creates_the_config_directory_and_keeps_invalid_json_intact() {
        let dir = TestDir::new();
        let path = dir.0.join("fresh").join("config.json");
        let baseline = AppConfig::default();
        let mut current = baseline.clone();
        current.auto_save_played = false;
        write_config_changes(&path, &baseline, &current).unwrap();
        assert!(!read_config(&path).unwrap().auto_save_played);
        let invalid = br#"{"access_token":"fixture-private-value""#;
        fs::write(&path, invalid).unwrap();
        let error = write_config_changes(&path, &baseline, &current).unwrap_err();
        assert!(!error.to_string().contains("fixture-private-value"));
        assert_eq!(fs::read(path).unwrap(), invalid);
    }

    #[test]
    fn atomic_write_replaces_existing_file_and_cleans_up_on_failure() {
        let dir = TestDir::new();
        let path = dir.0.join("config.json");
        atomic_write(&path, b"old").unwrap();
        atomic_write(&path, b"new contents").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new contents");

        let blocked = dir.0.join("blocked.json");
        fs::create_dir(&blocked).unwrap();
        fs::write(blocked.join("marker"), b"keep").unwrap();
        assert!(atomic_write(&blocked, b"failure").is_err());
        assert_eq!(fs::read(blocked.join("marker")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
    }

    #[test]
    fn concurrent_config_updates_merge_fields_and_preserve_unknown_settings() {
        let dir = TestDir::new();
        let path = dir.0.join("config.json");
        atomic_write(&path, br#"{"future_setting": true}"#).unwrap();
        let baseline = AppConfig::default();
        let outcomes = [
            AppConfig {
                library_roots: vec![dir.0.clone()],
                ..baseline.clone()
            },
            AppConfig {
                volume: 0.5,
                ..baseline.clone()
            },
        ];
        let barrier = std::sync::Barrier::new(outcomes.len());
        std::thread::scope(|scope| {
            for config in &outcomes {
                scope.spawn(|| {
                    barrier.wait();
                    save_config_changes_at(&path, &baseline, config, |merged| {
                        atomic_write(&path, &serde_json::to_vec(merged)?)
                    })
                    .unwrap();
                });
            }
        });
        save_config_changes_at(&path, &baseline, &baseline, |_| {
            panic!("clean shutdown wrote config")
        })
        .unwrap();
        let merged: AppConfig = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(merged.library_roots, vec![dir.0.clone()]);
        assert_eq!(merged.volume, 0.5);
        assert_eq!(merged.extra["future_setting"], true);
    }

    #[test]
    fn failed_config_save_leaves_the_existing_file_available_for_retry() {
        let dir = TestDir::new();
        let path = dir.0.join("config.json");
        atomic_write(&path, b"{}").unwrap();
        let baseline = AppConfig::default();
        let current = AppConfig {
            library_roots: vec![dir.0.clone()],
            ..baseline.clone()
        };
        let result = save_config_changes_at(&path, &baseline, &current, |_| {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&path).unwrap(), b"{}");
        save_config_changes_at(&path, &baseline, &current, |merged| {
            atomic_write(&path, &serde_json::to_vec(merged)?)
        })
        .unwrap();
        let saved: AppConfig = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.library_roots, current.library_roots);
    }
}

#[cfg(test)]
mod phase_two_tests {
    use super::*;
    use crate::core::audio::eq::EqPreset;

    #[test]
    fn equalizer_and_discord_round_trip_and_merge_independently() {
        let baseline: AppConfig = serde_json::from_str(r#"{"volume":0.5}"#).unwrap();
        assert_eq!(baseline.equalizer, EqSettings::default());
        assert!(!baseline.discord_rpc_enabled);
        let partial: AppConfig = serde_json::from_str(r#"{"equalizer":{"enabled":true}}"#).unwrap();
        assert_eq!(partial.equalizer.preset, EqPreset::Flat);

        let mut saved = partial;
        saved.discord_rpc_client_id = "123456789012345678".into();
        let mut current = baseline.clone();
        current.equalizer.adjust(0, 5.0);
        current.discord_rpc_enabled = true;
        assert!(merge_config_changes(&mut saved, &baseline, &current));
        assert!(saved.equalizer.enabled);
        assert_eq!(saved.equalizer.preset, EqPreset::Custom);
        assert_eq!(saved.equalizer.custom_gains, [5.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(saved.discord_rpc_enabled);
        assert_eq!(saved.discord_rpc_client_id, "123456789012345678");
        assert_eq!(
            serde_json::from_str::<AppConfig>(&serde_json::to_string(&saved).unwrap()).unwrap(),
            saved
        );
    }

    #[test]
    fn concurrent_config_merge_preserves_a_confirmed_output_as_a_pair() {
        let previous = AppConfig {
            audio_device: Some("Previous".into()),
            ..AppConfig::default()
        };
        let mut saved = previous.clone();
        saved.output_mode = OutputMode::Exclusive;
        saved.volume = 0.6;
        let mut current = previous.clone();
        current.audio_device = Some("New".into());
        assert!(merge_config_changes(&mut saved, &previous, &current));
        assert_eq!(saved.audio_device.as_deref(), Some("New"));
        assert_eq!(saved.output_mode, OutputMode::Shared);
        assert_eq!(saved.volume, 0.6);
    }

    #[test]
    fn orbit_and_towers_migrate_and_serialize_to_current_values() {
        let orbit: AppConfig =
            serde_json::from_str(r#"{"visualizer_mode":"Orbit","zen_layout":"SideLyrics"}"#)
                .unwrap();
        assert_eq!(orbit.visualizer_mode, VisualizerMode::Perimeter);
        assert_eq!(orbit.zen_layout, ZenLayout::SideLyrics);
        assert_eq!(
            serde_json::to_value(&orbit).unwrap()["visualizer_mode"],
            "Perimeter"
        );

        for legacy_eq in ["Orbit", "Bars", "Off"] {
            let raw = format!(
                r#"{{"visualizer_mode":"{legacy_eq}","zen_layout":"Towers","future_setting":7}}"#
            );
            let migrated: AppConfig = serde_json::from_str(&raw).unwrap();
            assert_eq!(migrated.zen_layout, ZenLayout::CoverLyrics);
            assert_eq!(migrated.visualizer_mode, VisualizerMode::Bars);
            let serialized = serde_json::to_value(&migrated).unwrap();
            assert_eq!(serialized["zen_layout"], "CoverLyrics");
            assert_eq!(serialized["visualizer_mode"], "Bars");
            assert_eq!(serialized["future_setting"], 7);
        }
    }
}
