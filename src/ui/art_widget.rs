use crate::core::art::{AsciiFrame, Rgb};
use crate::core::bars::Bars;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::widgets::Widget;

pub struct AsciiFrameWidget<'a> {
    pub frame: &'a AsciiFrame,
}

impl Widget for AsciiFrameWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let w = (area.width as usize).min(self.frame.width);
        let h = (area.height as usize).min(self.frame.height);
        for row in 0..h {
            for col in 0..w {
                let src = self.frame.cells[row * self.frame.width + col];
                if let Some(cell) = buf.cell_mut((area.x + col as u16, area.y + row as u16)) {
                    cell.set_char(src.ch);
                    if src.ch != ' ' {
                        cell.set_fg(Color::Rgb(src.fg.r, src.fg.g, src.fg.b));
                    }
                    if let Some(bg) = src.bg {
                        cell.set_bg(Color::Rgb(bg.r, bg.g, bg.b));
                    }
                }
            }
        }
    }
}

/// Bars as cava draws them: two columns wide, one apart, centered, coloured by
/// height, with a thin line left where there is no sound.
pub struct CavaWidget<'a> {
    pub bars: &'a Bars,
    /// Colours at the bottom and at the top.
    pub colors: (Rgb, Rgb),
}

const BAR: u16 = 2;
const GAP: u16 = 1;

/// How many bars fit; an even number, as both channels get the same.
pub fn bar_count(width: u16) -> usize {
    usize::from((width + GAP) / (BAR + GAP) / 2 * 2).max(1)
}

impl Widget for CavaWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        const BLOCKS: [char; 7] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇'];
        if area.is_empty() {
            return;
        }
        let count = bar_count(area.width) as u16;
        let used = (count * (BAR + GAP) - GAP).min(area.width);
        let left = area.x + (area.width - used) / 2;
        for row in 0..area.height {
            let height = area.height - 1 - row;
            let t = f32::from(height) / f32::from((area.height - 1).max(1));
            let color = lerp_rgb(self.colors.0, self.colors.1, t);
            for bar in 0..count {
                let level = self.bars.level(bar.into()).clamp(0.0, 1.0);
                let eighths = (level * f32::from(area.height * 8)).round().max(1.0) as u16;
                let fill = eighths.saturating_sub(height * 8).min(8);
                if fill == 0 {
                    continue;
                }
                for column in 0..BAR {
                    let x = left + bar * (BAR + GAP) + column;
                    if x < area.right()
                        && let Some(cell) = buf.cell_mut((x, area.y + row))
                    {
                        let color = Color::Rgb(color.r, color.g, color.b);
                        if fill == 8 {
                            // Many fonts' █ leaves a seam between cells.
                            cell.set_char(' ').set_bg(color);
                        } else {
                            cell.set_char(BLOCKS[usize::from(fill) - 1]).set_fg(color);
                        }
                    }
                }
            }
        }
    }
}

#[inline]
pub(super) fn lerp_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    Rgb::new(
        (a.r as f32 * (1.0 - t) + b.r as f32 * t).round() as u8,
        (a.g as f32 * (1.0 - t) + b.g as f32 * t).round() as u8,
        (a.b as f32 * (1.0 - t) + b.b as f32 * t).round() as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_are_two_wide_one_apart_and_coloured_by_height() {
        let mut bars = Bars::new(48_000.0);
        bars.show(&[1.0, 0.5, 0.0, 0.3125]);
        let area = Rect::new(3, 2, 12, 4);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 8));
        let colors = (Rgb::new(0, 0, 0), Rgb::new(90, 60, 30));
        CavaWidget { bars: &bars, colors }.render(area, &mut buffer);
        let row = |y: u16| {
            (3..15)
                .map(|x| match &buffer[(x, y)] {
                    cell if cell.bg != Color::Reset => "█",
                    cell => cell.symbol(),
                })
                .collect::<String>()
        };
        assert_eq!(
            [row(2), row(3), row(4), row(5)],
            ["██          ", "██          ", "██ ██    ▂▂ ", "██ ██ ▁▁ ██ "]
        );
        assert_eq!(buffer[(3, 2)].bg, Color::Rgb(90, 60, 30));
        assert_eq!(buffer[(3, 5)].bg, Color::Rgb(0, 0, 0));
        assert_eq!(buffer[(3, 4)].bg, buffer[(6, 4)].bg, "same height, same colour");
        assert_eq!([1, 5, 11, 12, 80].map(bar_count), [1, 2, 4, 4, 26]);
    }
}
