<p align="center">
  <img src="assets/banner.svg" alt="music-cli — Hi-Res Terminal Audio Player in Rust" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/tarilka0gg/music-cli/releases/latest">
    <img src="https://img.shields.io/github/v/release/tarilka0gg/music-cli?style=for-the-badge&logo=github&color=3FE0A8&labelColor=0D1117" alt="Latest Release" />
  </a>
  <a href="https://github.com/tarilka0gg/music-cli/actions/workflows/build.yml">
    <img src="https://img.shields.io/github/actions/workflow/status/tarilka0gg/music-cli/build.yml?branch=main&style=for-the-badge&logo=githubactions&logoColor=white&label=CI&labelColor=0D1117" alt="CI Status" />
  </a>
  <a href="https://github.com/tarilka0gg/music-cli/releases">
    <img src="https://img.shields.io/github/downloads/tarilka0gg/music-cli/total?style=for-the-badge&logo=icloud&logoColor=5CE1E6&color=5CE1E6&labelColor=0D1117" alt="Downloads" />
  </a>
  <a href="https://github.com/tarilka0gg/music-cli/stargazers">
    <img src="https://img.shields.io/github/stars/tarilka0gg/music-cli?style=for-the-badge&logo=starship&logoColor=FFBD2E&color=FFBD2E&labelColor=0D1117" alt="Stars" />
  </a>
  <a href="LICENSE">
    <img src="https://img.shields.io/github/license/tarilka0gg/music-cli?style=for-the-badge&color=7B8CFF&labelColor=0D1117" alt="License MIT" />
  </a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-2024-DEA584?style=flat-square&logo=rust&logoColor=white&labelColor=121A24" alt="Rust" />
  <img src="https://img.shields.io/badge/Windows-x64%20%7C%20x86-0078D6?style=flat-square&logo=windows&logoColor=white&labelColor=121A24" alt="Windows" />
  <img src="https://img.shields.io/badge/Linux-x86__64%20%7C%20Arch-FCC624?style=flat-square&logo=linux&logoColor=black&labelColor=121A24" alt="Linux" />
  <img src="https://img.shields.io/badge/macOS-Apple%20Silicon%20%7C%20Intel-999999?style=flat-square&logo=apple&logoColor=white&labelColor=121A24" alt="macOS" />
  <img src="https://img.shields.io/badge/Android-8.0%2B%20APK-3DDC84?style=flat-square&logo=android&logoColor=white&labelColor=121A24" alt="Android" />
  <img src="https://img.shields.io/badge/Termux-CLI-000000?style=flat-square&logo=gnubash&logoColor=white&labelColor=121A24" alt="Termux" />
</p>

<p align="center">
  <b>A fast, portable Hi-Res terminal audio player in Rust</b> (<code>ratatui</code>, <code>symphonia</code>, <code>cpal</code>, <code>rustfft</code>)<br/>
  Local lossless library, SoundCloud, karaoke, a 5-band EQ, and a separate Android app.
</p>

<p align="center">
  <a href="#platforms"><b>Platforms</b></a> ·
  <a href="#features"><b>Features</b></a> ·
  <a href="#installation"><b>Installation</b></a> ·
  <a href="#android"><b>Android</b></a> ·
  <a href="#main-keys"><b>Keys</b></a> ·
  <a href="docs/APPEARANCE.md"><b>Appearance</b></a> ·
  <a href="docs/SECURITY.md"><b>Security</b></a>
</p>

---

<p align="center">
  <img src="assets/demo.gif" alt="music-cli demo" width="820" />
  <br/>
  <sub><a href="docs/APPEARANCE.md">How to set up the font, colors and HD covers as in the video →</a></sub>
</p>

<p align="center">
  <img src="assets/platforms-card.svg" alt="music-cli ecosystem: 2 sources, Rust core, 5 platforms" width="100%" />
</p>

---

## Features

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>🎧 Hi-Res sound out of the box</h3>
      A single binary with no external codecs: <b>FLAC, WAV, ALAC, MP3, OGG, Opus, AAC/M4A</b>, sinc resampling (<code>rubato</code>).<br/>
      • <b>Windows:</b> WASAPI Shared + event-driven <b>WASAPI Exclusive</b> with DAC selection (<code>O</code>)<br/>
      • <b>Linux:</b> ALSA / PipeWire / PulseAudio (F32/F64/I32/I16/U16)<br/>
      • <b>macOS:</b> native CoreAudio with automatic recovery when a DAC is unplugged
    </td>
    <td width="50%" valign="top">
      <h3>🎨 Covers, FFT and Zen karaoke</h3>
      • Cover modes: <code>ASCII</code>, <code>Pixel</code> (<code>▀</code>) and <code>HD</code> (Kitty / Sixel / iTerm2)<br/>
      • Animations: <code>disc</code>, <code>3d axis</code>, <code>static</code> (<code>V</code>), particle assembly<br/>
      • Live <b>FFT visualizer</b> around the cover or as bars (<code>E</code>)<br/>
      • <b>Karaoke</b> with active-word highlighting (<code>.lrc</code>, tags, <code>lrclib.net</code>, attach with <code>T</code>)
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🌐 2 music sources</h3>
      • <b>[1] Local library:</b> all tracks (<code>F1</code>), folder playlists (<code>F4</code>), instant indexing<br/>
      • <b>[2] SoundCloud:</b> search, streaming, likes and playlists; log in with <code>L</code>, download everything with <code>D</code><br/>
      • <b>Auto-save:</b> every SoundCloud track you play is saved into your music folder with tags and cover
    </td>
    <td width="50%" valign="top">
      <h3>🎛️ EQ, background control, playlists and Discord</h3>
      • <b>5-band real-time equalizer</b> with presets (Flat, Bass Boost, Vocal, Rock, Electronic, Acoustic, Custom)<br/>
      • <b>Background control:</b> Windows SMTC + global hotkeys + tray (<code>F8</code>), Linux MPRIS2<br/>
      • <b>Playlist import (<code>F7</code>):</b> Spotify links, <code>.m3u/.m3u8</code>, Exportify <code>.csv</code>, <code>.txt</code>, <code>.json</code>, matched against your local files<br/>
      • <b>Discord Rich Presence</b> in settings (<code>O</code>) with no third-party libraries
    </td>
  </tr>
</table>

---

## Platforms

| Platform | How to get it |
|---|---|
| **Linux x64 / ARM64 / Arch** | [Build from source](#installation) |
| **Windows x64 / x86** | [Build from source](#build-from-source-on-windows-and-macos) |
| **macOS (Apple Silicon & Intel)** | [Build from source](#build-from-source-on-windows-and-macos) |
| **Android 8.0+** | [Native app (Compose + Media3)](#android), built from `android/` |
| **Termux (Android CLI)** | [Build in Termux](docs/TERMUX.md) (`scripts/build-termux.sh`) |

> [!NOTE]
> Based on [noobsera13-hash/music-cli](https://github.com/noobsera13-hash/music-cli). This version of the terminal app has only two sources: the local library and SoundCloud. The [upstream releases](https://github.com/noobsera13-hash/music-cli/releases/latest) and their `install.sh` / `install.ps1` installers ship the original version, which still includes YouTube Music, Yandex Music and internet radio. They are not the same program as this one, so build from source to get the current version.

<p align="center">
  <a href="https://github.com/tarilka0gg/music-cli/releases/latest">
    <img src="https://img.shields.io/badge/Upstream_releases-GitHub_Releases-3FE0A8?style=for-the-badge&logo=github&logoColor=0D1117&labelColor=102924" alt="Upstream releases" />
  </a>
  <a href="docs/SECURITY.md">
    <img src="https://img.shields.io/badge/SHA--256_and_Security-docs%2FSECURITY.md-5CE1E6?style=for-the-badge&logo=shield&logoColor=0D1117&labelColor=132232" alt="Security and SHA-256" />
  </a>
</p>

---

## Installation

### Build from source

You need Rust (`cargo`), a C compiler, and `pkg-config`. On Linux you also need the ALSA development headers:

- Debian / Ubuntu: `sudo apt install libasound2-dev pkg-config`
- Fedora: `sudo dnf install alsa-lib-devel pkgconf-pkg-config`
- Arch / Manjaro / EndeavourOS: `sudo pacman -S alsa-lib pkgconf`

```sh
cargo build --release
install -Dm755 target/release/term-player "$HOME/.local/bin/music"
```

The binary is `target/release/term-player`; copying it to `~/.local/bin/music` gives you the `music` command. Make sure `$HOME/.local/bin` is in your `PATH`.

> [!TIP]
> **"Audio device not available" on PipeWire.** If your system has no PipeWire ALSA default device, create `~/.asoundrc` with:
> ```
> pcm.!default { type pipewire }
> ctl.!default { type pipewire }
> ```

### Build from source on Windows and macOS

**Windows:** install [Rust](https://rustup.rs/) with the MSVC toolchain, run `cargo build --release`, and use `target\release\term-player.exe`. A Visual C++ Redistributable of the same bitness may be needed to run it.

**macOS:** install [Rust](https://rustup.rs/) and the Command Line Tools:
```sh
xcode-select --install
./scripts/build-macos.sh
```
To cross-build for Intel on Apple Silicon: `CARGO_TARGET=x86_64-apple-darwin ./scripts/build-macos.sh --no-install`. HD covers work in Kitty, iTerm2 and Sixel-capable terminals.

**Termux (Android CLI):** see [docs/TERMUX.md](docs/TERMUX.md).

---

## Android

A separate native app for **Android 8.0+** is available, built with **Kotlin + Jetpack Compose + AndroidX Media3 (ExoPlayer)** in the `music-cli` terminal style. It is independent of the terminal player and its feature set differs from it:

- Local library (FLAC, MP3 and more via MediaStore) with search, folder filter and covers
- Online catalog search, queue, repeat, shuffle and seeking
- Background playback (`MediaSessionService`), notification and lock-screen controls

See [android/README.md](android/README.md) for build instructions and permissions.

---

## Running in the terminal

```sh
music                # restore the last folder and tab
music ~/Music        # Linux / macOS - open a specific folder
music "D:\Music"     # Windows - open a specific folder
```

- `F1` - **all tracks** in the library without duplicates (the copy closest to the root wins).
- `F4` - **playlists** by folder; `F5` plays a whole folder including subfolders.
- `F7` - **playlist import** from `.m3u/.m3u8`, `.csv` (Exportify/Spotify), `.txt`, `.json`, or public Spotify links (`open.spotify.com/...`), matched against your local library only.

## Main keys

| Key | Action |
|---|---|
| `Space` | Pause / Play |
| `←` / `→` | Seek -10s / +10s |
| `N` / `P` | Next / Previous track |
| `Tab` / `F` | Player view: Split → Cover + karaoke → Cover \| text → Clean cover · `Esc` to go back |
| `V` / `G` / `E` | Cover mode (`disc` / `3d axis` / `static`) · `ASCII → Pixel → HD` · FFT visualizer |
| `H` | Show or hide the hands in Zen mode |
| `1` / `2` | Local / SoundCloud |
| `/` · `S` · `Z` / `R` | Search · Sort (`Shift+S` reverses) · Shuffle (`⇄`) / Repeat (`↻`) |
| `L` / `D` | Log in to SoundCloud · on the SoundCloud tab, download all likes and playlists into `SoundCloud/` |
| `O` | Settings: folder (`C`), DAC, WASAPI (`M`), equalizer, background control, Discord RPC, SoundCloud |
| `F7` / `F8` / `T` | Playlist import · Windows tray · Attach local lyrics (`.lrc` / `.txt`) |
| `?` / `Q` | Help / Quit |

---

## SoundCloud

### Logging in

Press `L` and paste the raw value of the `oauth_token` cookie from soundcloud.com (copy it from your browser's developer tools, under Application/Storage → Cookies). Paste the whole value: newer cookies are a JSON array, and the app handles that.

### Auto-save

- Every SoundCloud track you play is saved into the opened music folder, with tags and the cover embedded in the file. To turn it off, use Settings › SoundCloud or set `"auto_save_played": false` in `config.json`.
- `D` on the SoundCloud tab mirrors your likes into `SoundCloud/Likes/` and each playlist into `SoundCloud/Playlists/<name>/` (with `cover.jpg`). Files carry an `[sc-<id>]` marker in their name, so re-running skips tracks that already exist. Downloads run 4 at a time.
- SoundCloud order is preserved through track numbers in the tags (1 = newest like; album artist "SoundCloud", sort by Album with `S`) and a `<name>.m3u8` playlist (for example `Likes.m3u8`) in each folder.

## Details and fine-tuning

<details>
<summary><b>🎛️ Equalizer, Discord Rich Presence and local lyrics</b></summary>

- **Equalizer (`O → Equalizer`):** toggle it with `Enter`, pick a preset with `←` / `→` (`Flat`, `Bass Boost`, `Vocal`, `Rock`, `Electronic`, `Acoustic`), or adjust the bands from -12 to +12 dB (saved as `Custom`).
- **Discord Rich Presence (`O → Background control`):** enter an Application ID from the [Discord Developer Portal](https://discord.com/developers/applications) and enable the integration. It shows the track, artist, album and a timer, and clears on pause. Off by default.
- **Local lyrics (`T`):** on a selected local track or in Zen, enter the path to a UTF-8 `.lrc`/`.txt`, or switch with `Tab` to paste text and save with `F2`. LRC timestamps are picked up immediately.

</details>

<details>
<summary><b>⌨️ Background control, tray and hotkey config</b></summary>

- **Windows:** the system media panel (SMTC), media keys and headset buttons work in the background. In `O → Background control` you can remap the shortcuts and enable the tray (`F8` hides/restores the classic console; in Windows Terminal the tray menu stays active without hiding the whole window).
- **Linux:** media keys work through MPRIS2 (for example `playerctl --player=music_cli play-pause`, `next`, `previous`). Without D-Bus the player keeps working normally.
- **macOS:** media keys in terminals that support the Kitty protocol; Discord RPC over a local socket.
- **DAC recovery:** when a device is unplugged, the player switches to the system output and keeps the local track's position.

| `config.json` field | Default |
|---|---|
| `global_hotkeys_enabled` | `true` |
| `hotkey_play_pause` | `Ctrl+Alt+Space` |
| `hotkey_next` | `Ctrl+Alt+Right` |
| `hotkey_previous` | `Ctrl+Alt+Left` |
| `tray_enabled` | `true` (Windows) |

Supported modifiers are `Ctrl`, `Alt`, `Shift`, `Super` (`Win`), and keys `Space`, arrows, `A`-`Z`, `0`-`9`, `F1`-`F12`, `MediaPlayPause`, `MediaNext`, `MediaPrev`.

</details>

<details>
<summary><b>🧹 Cache and removal</b></summary>

- `music --cache-info` - paths and sizes of settings, the index, the lyrics cache and downloaded tracks.
- `music --clear-cache` - clears the library index and lyrics cache (close other copies of the player first).
- If you installed by copying the binary, remove it with `rm ~/.local/bin/music`. Settings and caches live in the paths shown by `music --cache-info`.

Local music and downloaded tracks are never touched on removal.

</details>

---

## Contributors

Credits for the original project:

- [@obezglavlen](https://github.com/obezglavlen) - first version of macOS support ([PR #12](https://github.com/noobsera13-hash/music-cli/pull/12))
- [@mijock](https://github.com/mijock) - fix for HTTP 403 when starting a new YouTube Music stream ([PR #15](https://github.com/noobsera13-hash/music-cli/pull/15)), a feature no longer present in this build
- [@vrtxm](https://github.com/vrtxm) and [@scitchy](https://github.com/scitchy) - ideas and user forks for Yandex Music and SoundCloud
- [@Namilsk](https://github.com/Namilsk) - help with the Arch Linux package ([PR #1](https://github.com/noobsera13-hash/music-cli/pull/1))

Thanks to everyone and the Telegram community for testing, bug reports and ideas for new platforms!

---

<p align="center">
  <sub>Made with Rust · Released under the <a href="LICENSE">MIT</a> license</sub>
</p>
