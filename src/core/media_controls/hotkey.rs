use crate::config::AppConfig;
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    PlayPause,
    Next,
    Previous,
}

impl HotkeyAction {
    pub const ALL: [Self; 3] = [Self::PlayPause, Self::Next, Self::Previous];

    pub fn label(self) -> &'static str {
        match self {
            Self::PlayPause => "Pause / play",
            Self::Next => "Next track",
            Self::Previous => "Previous track",
        }
    }

    pub fn field(self, config: &AppConfig) -> &String {
        match self {
            Self::PlayPause => &config.hotkey_play_pause,
            Self::Next => &config.hotkey_next,
            Self::Previous => &config.hotkey_previous,
        }
    }

    pub fn field_mut(self, config: &mut AppConfig) -> &mut String {
        match self {
            Self::PlayPause => &mut config.hotkey_play_pause,
            Self::Next => &mut config.hotkey_next,
            Self::Previous => &mut config.hotkey_previous,
        }
    }
}

pub fn validate_binding(
    config: &AppConfig,
    action: HotkeyAction,
    input: &str,
) -> Result<Hotkey, String> {
    let hotkey = input.parse::<Hotkey>().map_err(str::to_owned)?;
    if let Some(other) = HotkeyAction::ALL.into_iter().find(|other| {
        *other != action && other.field(config).parse::<Hotkey>().ok() == Some(hotkey)
    }) {
        return Err(format!("{hotkey} is already assigned: {}", other.label()));
    }
    Ok(hotkey)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Key {
    Space,
    Left,
    Right,
    Up,
    Down,
    Alphanumeric(u8),
    Function(u8),
    MediaPlayPause,
    MediaNext,
    MediaPrev,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub(super) modifiers: u8,
    pub(super) key: Key,
}

impl Hotkey {
    pub(super) const CTRL: u8 = 1;
    pub(super) const ALT: u8 = 2;
    pub(super) const SHIFT: u8 = 4;
    pub(super) const SUPER: u8 = 8;
}

impl FromStr for Hotkey {
    type Err = &'static str;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let mut parts = input.rsplit('+').map(str::trim);
        let name = parts.next().unwrap_or_default().to_ascii_uppercase();
        let key = match name.as_str() {
            "SPACE" => Key::Space,
            "LEFT" => Key::Left,
            "RIGHT" => Key::Right,
            "UP" => Key::Up,
            "DOWN" => Key::Down,
            "MEDIAPLAYPAUSE" => Key::MediaPlayPause,
            "MEDIANEXT" => Key::MediaNext,
            "MEDIAPREV" => Key::MediaPrev,
            _ => match name.as_bytes() {
                [ch] if ch.is_ascii_alphanumeric() => Key::Alphanumeric(*ch),
                [b'F', n @ b'1'..=b'9'] => Key::Function(n - b'0'),
                [b'F', b'1', n @ b'0'..=b'2'] => Key::Function(10 + n - b'0'),
                _ => return Err("Unknown key. Example: Ctrl+Alt+Space"),
            },
        };
        let mut modifiers = 0;
        for part in parts {
            let modifier = match part.to_ascii_uppercase().as_str() {
                "CTRL" => Self::CTRL,
                "ALT" => Self::ALT,
                "SHIFT" => Self::SHIFT,
                "WIN" | "SUPER" => Self::SUPER,
                _ => return Err("Allowed modifiers: Ctrl, Alt, Shift, Super (Win)"),
            };
            if modifiers & modifier != 0 {
                return Err("Modifier given twice");
            }
            modifiers |= modifier;
        }
        Ok(Self { modifiers, key })
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (flag, name) in [
            (Self::CTRL, "Ctrl"),
            (Self::ALT, "Alt"),
            (Self::SHIFT, "Shift"),
            (Self::SUPER, "Super"),
        ] {
            if self.modifiers & flag != 0 {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(match self.key {
            Key::Space => "Space",
            Key::Left => "Left",
            Key::Right => "Right",
            Key::Up => "Up",
            Key::Down => "Down",
            Key::MediaPlayPause => "MediaPlayPause",
            Key::MediaNext => "MediaNext",
            Key::MediaPrev => "MediaPrev",
            Key::Alphanumeric(ch) => return write!(f, "{}", char::from(ch)),
            Key::Function(n) => return write!(f, "F{n}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_normalizes_all_supported_key_families() {
        for (input, canonical) in [
            (
                " shift + Win+ alt + CTRL + space ",
                "Ctrl+Alt+Shift+Super+Space",
            ),
            ("mediaPLAYpause", "MediaPlayPause"),
            ("MediaNext", "MediaNext"),
            ("mediaPrev", "MediaPrev"),
            ("ctrl+left", "Ctrl+Left"),
            ("Alt+right", "Alt+Right"),
            ("up", "Up"),
            ("DOWN", "Down"),
            ("super+f12", "Super+F12"),
            ("f10", "F10"),
            ("f1", "F1"),
            ("ctrl+z", "Ctrl+Z"),
            ("0", "0"),
        ] {
            let hotkey: Hotkey = input.parse().unwrap();
            assert_eq!(hotkey.to_string(), canonical);
            assert_eq!(canonical.parse(), Ok(hotkey));
        }
    }

    #[test]
    fn rejects_missing_extra_or_unknown_keys_and_repeated_modifiers() {
        for input in [
            "",
            "Ctrl",
            "Ctrl+",
            "Ctrl++A",
            "+B",
            "X+Y",
            "A+Ctrl",
            "Ctrl+Ctrl+x",
            "Win+Super+F1",
            "Cmd+Space",
            "Ctrl+F01",
            "F0",
            "F13",
            "Ctrl+Я",
            "Ctrl+A B",
        ] {
            assert!(input.parse::<Hotkey>().is_err(), "{input}");
        }
    }

    #[test]
    fn normalized_duplicates_are_rejected_across_actions() {
        let mut config = AppConfig::default();
        config.hotkey_next = "win+ctrl+Right".into();
        assert!(validate_binding(&config, HotkeyAction::Previous, "ctrl+super+right").is_err());
        assert!(validate_binding(&config, HotkeyAction::Next, "ctrl+super+right").is_ok());
        assert!(validate_binding(&config, HotkeyAction::Previous, "ctrl+super+left").is_ok());
    }

    #[test]
    fn old_configs_get_defaults_and_new_fields_round_trip() {
        let mut config: AppConfig = serde_json::from_str(r#"{"volume":0.45}"#).unwrap();
        let defaults = AppConfig::default();
        assert_eq!(
            config.global_hotkeys_enabled,
            defaults.global_hotkeys_enabled
        );
        assert_eq!(config.tray_enabled, defaults.tray_enabled);
        for action in HotkeyAction::ALL {
            assert_eq!(action.field(&config), action.field(&defaults));
            *action.field_mut(&mut config) = format!("Alt+F{}", action as u8 + 1);
        }
        config.global_hotkeys_enabled = false;
        config.tray_enabled = false;
        let encoded = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<AppConfig>(&encoded).unwrap(), config);
    }
}
