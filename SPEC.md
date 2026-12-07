# Specification: `term-player` — a terminal Hi-Res audio player with ASCII animations

> Note: this document describes the original upstream design. This fork has removed YouTube Music, Yandex Music and internet radio; the terminal app now has the local library and SoundCloud only.

**Status:** draft specification awaiting approval  
**Project folder:** `проекты/term-player/`  
**Platform:** Windows (Windows Terminal, PowerShell; cross-platform Rust skeleton)  
**Stack:** Rust (`ratatui` + `crossterm` + `symphonia` + `cpal` + `rustfft` + `lofty` + `image` + `reqwest`)

---

## 1. Goal and the key architectural principle

Build a fast, self-contained terminal music player in a single `.exe`:
- plays local music at maximum quality (FLAC/WAV/ALAC up to 24-bit/192 kHz, MP3/OGG/Opus/AAC) out of the box, with no codecs or DLLs to install;
- supports streaming (YouTube / YouTube Music + direct URLs / internet radio);
- renders cover art with coloured ASCII characters, smooth 30–60 fps animations, pseudo-glow (halo) and transparency/fading in the style of the references (`butterfly.py`, `bloom3d.py`, `gods_hand.py`);
- shows live sound visualisation (FFT / waveform) and synchronised subtitles (song lyrics).

**Important architectural decision (insurance in case of a move to a GPU window):**  
The engine is strictly split into independent modules:
- `core/` — audio decoder, WASAPI output, FFT analyser, library, streaming, LRC subtitles, the cover ASCII buffer (`Grid<AsciiCell>` with RGB, brightness, pseudo-bloom and alpha);
- `ui/` — `ratatui` rendering in a real terminal.

If we later decide to move to a graphical GPU window with a real bloom shader (Option A), the whole of `core/` stays unchanged — only the `ui/` layer gets replaced.

---

## 2. Interface and screens

### 2.1. Main mode (Split View — from the user's sketch)
The left column (~42% of the width) is the player, the right column (~58% of the width) is the library and search.

```text
┌────────── Player (~42%) ─────────┬──────── Library (~58%) ───────────┐
│                                  │ [Local] [YouTube] [Radio]         │
│        .::+*#%@%#*+::.           │ / Search...   [Sort: Artist ▼]    │
│      .:+*#  (●)  #*+:.           │ ───────────────────────────────── │
│        '::+*#%@%#*+::'           │ ▶ 01. Track One      FLAC 24/96   │
│    [Disc · 3D · Reveal · Static] │   02. Track Two      FLAC 16/44   │
│                                  │   03. Track Three    OPUS Stream  │
│  ▂▅█▇▄▆█▅▃▂▁▂▄▆█▇▅▃  (FFT/Wave)  │   04. Track Four     FLAC 16/44   │
│                                  │   ...                             │
│  ARTIST                          │                                   │
│  TRACK TITLE      [FLAC 24/96]   │                                   │
│  -10  ⏮  ⏯  ⏭  +10   🔀 🔁 🔊85% │                                   │
│  0:00 ━━━━━●━━━━━━━━━━━━━━ 1:50  │                                   │
└──────────────────────────────────┴───────────────────────────────────┘
```

- **Left pane:**
  1. **Cover art** (large, scales adaptively to the window height, taking into account the terminal font cell aspect ratio of ~1:2).
  2. **Visualiser** directly under the cover (or hidden).
  3. **Artist** (muted colour) and **track title** (bold/bright, scrolling marquee for long titles) + **format badge** (`FLAC 24-bit/96kHz`, `OPUS 160k`).
  4. **Button bar:** `-10s`, `⏮`, `⏯`, `⏭`, `+10s`, indicators for `Shuffle`, `Repeat (Off/All/One)`, `Volume`. All buttons respond to both mouse clicks and keys.
  5. **Progress bar:** `0:00 ━━━━━●━━━━━━━━━━ 1:50`, seeking by clicking anywhere on the bar.

- **Right pane:**
  1. **Source tabs:** `1` Local · `2` YouTube / Streaming · `3` Radio / URL.
  2. **Search line (`/`)** and **sort indicator (`s`)** + order (`↑`/`↓`).
  3. **Track list:** number, title, artist, duration, quality badge. Scrolling with the mouse wheel and arrows / `j`/`k`.

### 2.2. "Focus / Zen" mode (toggled with `Tab` or `F`)
The list is hidden completely, and the screen works as a meditative visual player:

```text
┌──────────────────────────────────────────────────────────────────────┐
│                                                                      │
│                       .::+*#%@@@@%#*+::.                             │
│                     .:+*#%   (●)   %#*+:.   ← enlarged cover         │
│                       '::+*#%@@@@%#*+::'      + pseudo-glow to beat  │
│                                                                      │
│                   previous line of text (dim)                        │
│                 ▶ CURRENT LINE OF TEXT (bright + accent)             │
│                   next line of text (dim)                            │
│                                                                      │
│  ARTIST — TITLE           0:00 ━━━━●━━━━━━━━ 1:50     [Tab: list]    │
└──────────────────────────────────────────────────────────────────────┘
```

- Supports switching the sub-layout in Zen mode (`L`):
  - **Cover in the centre + 3–5 lines of karaoke subtitles below** (default);
  - **Only a huge cover + visualiser** (if the track has no lyrics or you want a clean visual);
  - **Cover on the left + full scrolling lyrics on the right**.

---

## 3. Covers, ASCII style, pseudo-glow and animations

### 3.1. Visual style (adapting the references to the terminal)
Since a real terminal cannot do a pixel-level GPU `BLEND_ADD` shader, we use techniques that bring the picture as close as possible to the references (`butterfly.py` / `bloom3d.py` / `gods_hand.py`):
- **Character density palette:** from thin dots to dense glyphs: `` ` .,:;i1tfLCG08@# `` (or configurable sets: `ASCII Classic`, `Minimal Dots`, `Blocks/Shade ░▒▓█`, `Half-block ▀▄`).
- **24-bit TrueColor + dynamic brightness:** the colour is taken directly from the cover pixels, with a slight saturation boost for a juicy glow on a pure black `#000000` background.
- **Pseudo-bloom (glow halo):**
  - we compute a map of the cover's bright pixels and apply a soft 2D blur (Gaussian/box blur, 2–3 passes) on the cell grid;
  - empty cells around the bright edges of the cover are filled with sparse characters (`.`, `:`, `·`) at reduced colour intensity and a muted background/text colour — this creates a soft glowing halo;
  - the halo intensity **pulses gently with the low frequencies (bass)** from the FFT.
- **Transparency / fading (alpha):** modelled by blending RGB toward the background colour `#000000` + gradually lowering the "weight" of the character (`@` → `#` → `*` → `:` → `.` → ` `), so edges and particles dissolve into the dark, as in the references.

### 3.2. Cover modes (switched with the `V` key)
1. **Vinyl / CD disc (`Disc`):**
   - a round cover mask + a dark rim ring, light groove highlights and a central spindle hole;
   - smooth 2D rotation (33⅓ rpm — configurable speed), stopping with soft inertia on pause and spinning up on start.
2. **Rotation around its own axis (`Spin 3D`):**
   - the square cover rotates around the vertical Y axis in 3D with perspective (a `z` coordinate), slight darkening when turned sideways and a thin glowing edge at 90°;
   - the reverse side (180°–360°) can show either the mirrored cover or a stylised "back side" (logo/format/duration, or the same art with an inverted tint).
3. **Static + breathing (`Static Glow`):**
   - a flat coloured ASCII cover with a breathing glow halo in time with the bass.
4. **Transition on track change (as in `butterfly.py` / `bloom3d.py`):**
   - a ~0.6–0.9 s assembly animation: characters appear from the centre/random particles with glitch flicker and settle into the new cover. (Can be disabled in settings.)

*(Note: for maximum beauty in Windows Terminal, the user should reduce the terminal font to ~8–10 pt or zoom out with `Ctrl + wheel` — then the character grid becomes very dense, almost like the references. We will show a short hint in the `?` help.)*

---

## 4. Music visualisation (switched with the `E` key)

We take samples directly from the ring buffer of the audio stream being played (no delay relative to the sound) → Hann window → FFT (`rustfft`, 2048 samples) → logarithmic split into bands (20 Hz – 16 kHz) + attack/decay smoothing and peak "caps".

Visualisation modes:
1. **Spectrum bars (EQ Bars):** vertical bars (`▁▂▃▄▅▆▇█`), with a gradient colour from the current cover's palette (automatic extraction of the cover's dominant colours!) + falling peaks.
2. **Symmetric wave / Oscilloscope (`Wave`):** a live oscilloscope using Braille characters (`⠀-⣿`) for high sub-pixel resolution (2×4 dots in one cell!).
3. **Circular spectrum around the disc (`Orbit` — in Zen mode / when the size allows):** spectrum rays radiate from the edges of the rotating disc.
4. **Off (`Off`)** — minimal CPU load.

---

## 5. Audio engine and "out of the box"

- **Formats (built in natively via `symphonia`, no external DLLs):**
  FLAC, WAV, ALAC, MP3, OGG Vorbis, Opus, AAC / M4A.
- **Audio output (`cpal` / WASAPI on Windows):**
  - by default it automatically uses the Windows system device (starts immediately for any user with no configuration);
  - honest decoding to 32-bit float / the native sample rate (supports 44.1 / 48 / 88.2 / 96 / 192 kHz, with no needless quality loss);
  - in the settings menu (`O`): choice of a specific audio device (for example a DAC / IEM directly) + a **WASAPI Exclusive** option (bit-perfect, with a safe fallback to Shared if the device is busy).
- **Seeking (`seek`), pause, volume, gapless transition** to the next track.
- **Handling missing cover art:** look for an embedded picture in the tags (`lofty`) → files alongside (`cover.*`, `folder.*`, `front.*`) → if none, a procedurally generated ASCII record coloured from a hash of the title.

---

## 6. Library, sorting, shuffle and streaming

### 6.1. Local library
- The player opens the folder from a command-line argument, the current music folder, or a saved library. On first launch on Windows it offers the current folder and `%USERPROFILE%\Music`, if it exists.
- Recursive scanning in a background thread (the UI does not hang), metadata cache in `config/cache.json` for an instant restart.
- **Sorting (`S`, direction `Shift+S`):**
  1. By title (A–Z)
  2. By artist → album → track number
  3. By album
  4. By file added/modified date (newest first)
  5. By duration
  6. By quality (FLAC/Hi-Res first, by bitrate/bit depth)
- **Shuffle (`Z`):** a proper Fisher-Yates shuffle (going back through history works correctly, the current track stays in place).
- **Repeat (`R`):** `Off` → `All` → `One`.
- **Instant filter/search (`/`):** live search by title, artist, album and file name.

### 6.2. Streaming (the `YouTube` and `Radio` tabs)
- **YouTube / YouTube Music:**
  - search for tracks right from the search line in the `YouTube` tab;
  - obtaining a direct maximum-quality audio link (`bestaudio`, usually Opus 160 kbps / M4A) + cover art via `yt-dlp`;
  - streaming the audio directly into the decoder without downloading the whole file (plus a "Download track to a local folder" option on `D`).
  - **Portability:** the player looks for `yt-dlp.exe` first next to `term-player.exe`, then in `PATH`. If `yt-dlp.exe` is not found (for example, you sent a friend only the `.exe`), a button **"Download yt-dlp.exe automatically"** appears in the YouTube tab (it pulls the official release from GitHub into the folder next to the player). All local music and direct streams/radio work without `yt-dlp` at all.
- **Internet radio / Direct URLs:**
  - pasting any direct stream link (MP3/AAC/OGG/FLAC radio, or a link to a YouTube track/playlist);
  - built-in search for free radio stations via the open `radio-browser.info` API + a list of favourite stations.

---

## 7. Subtitles (song lyrics)

Sources (in priority order):
1. A local file `<track_name>.lrc` next to the audio file (with `[mm:ss.xx]` timecodes).
2. Embedded lyrics tags (`USLT` / `SYLT` / `LYRICS`) via `lofty`.
3. An automatic online request to the open API **`lrclib.net`** by `(artist, title, album, duration)` — free, no API keys. The retrieved `.lrc` files are cached locally in the cache folder so the network is not hit again.
- Both synchronised lyrics (highlighting the current line by track time + auto-scroll) and plain unsynchronised lyrics (manual scrolling) are supported.

---

## 8. Controls (keyboard + mouse)

| Action | Key | Mouse |
|---|---|---|
| Pause / Play | `Space` | Click `⏯` |
| Next / Previous track | `N` / `P` or `Shift+→` / `Shift+←` | Click `⏭` / `⏮` |
| Seek −10s / +10s | `←` / `→` | Click `-10` / `+10` or the progress bar |
| Volume − / + | `-` / `+` (or `[` / `]`) | Mouse wheel over the volume slider |
| Switch cover mode (Disc / 3D / Static) | `V` | Click the mode label |
| Switch visualiser (Bars / Wave / Orbit / Off) | `E` | Click the visualiser |
| "Focus / Zen" mode (cover + subtitles) | `Tab` or `F` | Click the `[Zen]` icon |
| Subtitle layout in Zen | `L` | — |
| Shuffle / Repeat | `Z` / `R` | Click `🔀` / `🔁` |
| Sort / direction | `S` / `Shift+S` | Click `[Sort: ...]` |
| Search (local or YouTube) | `/` | Click the search line |
| Tabs (Local / YouTube / Radio) | `1` / `2` / `3` | Click a tab |
| Settings (folders, DAC/WASAPI, character set) | `O` | Click `[⚙]` |
| Help / Quit | `?` / `Q` | — |

---

## 9. Project structure (`проекты/term-player/`)

```text
проекты/term-player/
├── SPEC.md                 ← this specification
├── Cargo.toml
├── src/
│   ├── main.rs             ← entry point, CLI arguments, main 30–60 fps loop
│   ├── config.rs           ← settings, saved folders, cache
│   ├── core/
│   │   ├── audio.rs        ← symphonia decoder + cpal/WASAPI output + seek + ringbuffer
│   │   ├── fft.rs          ← real FFT spectrum, bands, bass detector, oscilloscope
│   │   ├── library.rs      ← folder scanner, lofty tags, sorting, shuffle, search
│   │   ├── stream.rs       ← yt-dlp integration, yt-dlp auto-download, radio-browser
│   │   ├── lyrics.rs       ← LRC parser, tag reading, lrclib.net client
│   │   └── art.rs          ← cover loading, ASCII buffer, 2D disc, 3D axis, pseudo-bloom, reveal
│   └── ui/
│       ├── mod.rs          ← screen manager (Split / Zen / Settings / Help)
│       ├── player_pane.rs  ← left column (cover, visualiser, buttons, progress)
│       ├── list_pane.rs    ← right column (tabs, search, sorting, list)
│       └── zen_view.rs     ← central cover + karaoke subtitles
└── dist/                   ← built release .exe (and optionally yt-dlp.exe for portability)
```

---

## 10. Implementation stages

- **Stage 1 — Audio core and basic TUI (MVP):**
  Rust project setup, local library scanner, FLAC/WAV/MP3/Opus decoding via `symphonia` + WASAPI output via `cpal`, the main two-column screen, buttons `-10 < || > +10`, progress bar, mouse clicks, sorting, shuffle, search.
- **Stage 2 — Covers, ASCII engine and visualisation:**
  The `core/art.rs` module: TrueColor ASCII renderer, pseudo-bloom reacting to bass, 3 modes (Vinyl disc, 3D rotation around the axis, Static) + the assembly animation on track change; `core/fft.rs`: EQ bars, Braille wave, circular spectrum.
- **Stage 3 — "Focus / Zen" mode and subtitles:**
  A screen without the list, a large cover in the centre, `.lrc` parser + tags + `lrclib.net` auto-lookup, karaoke line highlighting.
- **Stage 4 — Streaming and "out of the box" polish:**
  The `YouTube` tab (search, playback, automatic `yt-dlp.exe` download) and `Radio` (`radio-browser.info` + direct URLs), audio device selection / WASAPI Exclusive, building the release `.exe` (`--release` + LTO) and a launch check.
