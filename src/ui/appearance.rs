use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

pub fn auto_compatibility() -> bool {
    let term = std::env::var("TERM").unwrap_or_default();
    std::env::var_os("NO_COLOR").is_some()
        || matches!(
            term.as_str(),
            "linux" | "dumb" | "vt100" | "vt220" | "cons25"
        )
}

pub fn apply_compatibility(buffer: &mut Buffer) {
    for cell in &mut buffer.content {
        let fallback = match cell.symbol() {
            "─" | "–" | "−" | "—" | "▔" => "-",
            "━" => "=",
            "│" => "|",
            "┌" | "┐" | "└" | "┘" => "+",
            "▁" | "▂" | "▏" | "▎" => ".",
            "▃" | "▄" | "▀" | "▍" | "▌" | "▐" => ":",
            "▅" | "▆" | "▇" | "▋" | "▊" | "▉" => "*",
            "█" | "▓" | "■" | "▤" => "#",
            "⣿" | "◆" | "★" | "✦" => "*",
            "·" | "…" | "▪" => ".",
            "▶" | "→" | "▸" | "›" | "↗" | "»" => ">",
            "◀" | "←" | "‹" | "«" => "<",
            "↑" => "^",
            "↓" => "v",
            "✓" | "±" => "+",
            "×" => "x",
            "●" | "○" => "o",
            "♪" | "♫" | "•" => "*",
            "Ⅱ" => "|",
            "≡" => "=",
            _ => "",
        };
        if !fallback.is_empty() {
            cell.set_symbol(fallback);
        }
        cell.fg = Color::Reset;
        if cell.bg != Color::Reset && cell.symbol() != " " {
            cell.modifier.insert(Modifier::REVERSED);
        }
        cell.bg = Color::Reset;
        cell.modifier.remove(Modifier::DIM);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    #[test]
    fn compatibility_replaces_ui_symbols_and_keeps_wide_graphemes() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 12, 1));
        buffer.set_string(0, 0, "┌─●█ 日本👩‍🎤", Color::Cyan);
        apply_compatibility(&mut buffer);
        assert_eq!(buffer[(0, 0)].symbol(), "+");
        assert_eq!(buffer[(1, 0)].symbol(), "-");
        assert_eq!(buffer[(2, 0)].symbol(), "o");
        assert_eq!(buffer[(3, 0)].symbol(), "#");
        assert_eq!(buffer[(5, 0)].symbol(), "日");
        assert_eq!(buffer[(7, 0)].symbol(), "本");
        assert_eq!(buffer[(9, 0)].symbol(), "👩‍🎤");
        assert!(buffer.content.iter().all(|cell| cell.fg == Color::Reset));
    }
}
