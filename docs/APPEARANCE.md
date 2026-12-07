# Getting the look from the demo video

1. **Transparency.** Start with 85-90% opacity and a dark background. Configure your terminal:

   | Terminal | Where to configure |
   | --- | --- |
   | Windows Terminal | Settings → profile → Appearance → Transparency. In the profile JSON use `"opacity": 85`, and `"useAcrylic": true` for blur. [Docs](https://learn.microsoft.com/en-us/windows/terminal/customize-settings/profile-appearance) |
   | Alacritty | In `alacritty.toml`, add `opacity = 0.85` to the `[window]` section. [Docs](https://alacritty.org/config-alacritty.html) |
   | Kitty | In `kitty.conf`, add `background_opacity 0.85`. [Docs](https://sw.kovidgoyal.net/kitty/conf/#opt-kitty.background_opacity) |
   | WezTerm | In your `.wezterm.lua` config table, add `window_background_opacity = 0.85`. [Docs](https://wezterm.org/config/appearance.html#window-background-opacity) |

2. **HD covers.** Run `music` and press `G` until you reach `g:hd`. Kitty or WezTerm is a good first choice. The player uses Kitty, Sixel or iTerm2 graphics when the terminal supports the protocol and reports its cell size. If you see `g:hd>pixel`, the reason is shown in the bottom line and in the `O` settings. `V` switches between disc, axis rotation and static.
3. **Zen and the visualizer.** Press `Tab` or `F` to choose "Cover + karaoke" or "Clean cover". Press `H` to show the hands next to the central cover. If space is tight, widen the window or reduce the font size. `E` cycles the visualizer through around the cover, bars and off.
4. **Synced lyrics.** For a local track, put a file with the same name and a `.lrc` extension next to it (for example `song.flac` and `song.lrc`). Lines with timestamps such as `[00:32.50]` are highlighted during playback. The player also reads embedded lyrics and looks them up on LRCLIB.

## If you see squares instead of characters

Pick a font that covers the languages and emoji you need. The transport icons can be changed with `A`. Run `music --ascii` for ASCII borders, bars and uncoloured covers. To use this mode permanently, add `"compatibility_mode": true` to the JSON settings; `music --cache-info` shows the exact path. The player also enables this mode in the legacy Windows Console Host, the Linux TTY (`TERM=linux`), limited terminals, and when `NO_COLOR` is set. Track titles and lyrics still need a terminal font with the right glyphs.
