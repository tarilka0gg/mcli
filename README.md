# mcli

A terminal music player for your own music folder, your own music server (Navidrome, Subsonic), SoundCloud and (experimental) YouTube Music and Spotify, written in Rust.

mcli plays your local library, streams SoundCloud, and keeps a copy of everything you listen to on disk. It is built to stay light while it plays: a spinning ASCII cover at full frame rate costs a few percent of one core, and an idle player sleeps.

The command is `music`.

## Screenshots

**Library.** Your music folder with the playing track's cover (here in pixel mode), the visualizer and the controls. `F1`–`F4` switch between all tracks, albums, artists and folders.

![Library](assets/screens/library.png)

**Now playing.** Full-screen cover (ASCII, spinning disc), spectrum bars and synced lyrics with the current word highlighted.

![Now playing](assets/screens/now-playing.png)

**SoundCloud.** Search works without an account; after logging in, `F2`/`F3` show your likes and playlists and `D` mirrors them to disk.

![SoundCloud search](assets/screens/soundcloud.png)

**Albums.** Tracks grouped by album; SoundCloud likes and playlists show up here as albums too.

![Albums](assets/screens/albums.png)

**Settings.** Library folder, audio output, SoundCloud auto-save and the 5-band equalizer (here the Bass Boost preset).

![Settings and equalizer](assets/screens/settings.png)

**Help.** `?` lists every key.

![Help](assets/screens/help.png)

<sub>Screenshots use a generated demo library; the SoundCloud results are a live public search.</sub>

## What it does

- **Local library.** Opens `~/Music` by default (or any folder you give it), indexes it at once and remembers where you were. Rows show the title first and the artist on the right.
- **SoundCloud.** Search, stream, your likes and your playlists. Log in once by pasting your `oauth_token` cookie.
- **Go+ and locked songs.** SoundCloud gives many label songs only to its own apps. mcli then plays the same song from YouTube and says so; `Y` takes another version. See [Songs SoundCloud keeps to itself](#songs-soundcloud-keeps-to-itself).
- **Your own music server.** Navidrome, gonic, Airsonic and others with the Subsonic or OpenSubsonic API: search, starred, playlists, albums and artists, in original quality and without gaps. Its tab appears only after you sign in. See [Music server](#music-server).
- **YouTube Music (experimental).** Search, your liked songs and your playlists, with the login your browser already has. Its tab appears only after you sign in. See [YouTube Music](#youtube-music-experimental).
- **Spotify (experimental).** Search, your liked songs and your playlists, for accounts with Premium. Its tab appears only after you sign in. See [Spotify](#spotify-experimental).
- **Keeps what you play.** Every SoundCloud track you play is saved into your music folder, tagged and with its cover embedded.
- **Mirrors your SoundCloud.** `D` downloads your likes into `SoundCloud/Likes/` and each playlist into `SoundCloud/Playlists/<name>/`, in SoundCloud's order, each list as one album with its cover and an `.m3u8`. Re-running only fetches what is new, four downloads at a time.
- **Covers.** Three styles, still or spinning, with a visualizer (`E`: bars in the style of cava, or bars around the cover). ASCII over a layer of half-size ASCII, the half-size layer alone, or the real image (Kitty / Sixel / iTerm2). The layered styles need Kitty graphics and fall back to plain ASCII elsewhere; on the same machine the layer goes through shared memory, so it costs little.
- **Lyrics.** Synced karaoke from `.lrc`, tags, lrclib.net or Kugou. SoundCloud-style names ("Artist - Song (sped up) [prod. X]") are cleaned up before searching, every hit is checked against artist and title, and sped-up or remixed versions get the lyrics as plain text.
- **5-band equalizer** with presets, **MPRIS** media keys and cover art for desktop media widgets, optional Discord status.
- **Formats.** FLAC, WAV, ALAC, MP3, OGG, Opus, AAC/M4A, all decoded in-process.

## Install from a release

For Linux there are archives with `music`, the `ffmpeg` it uses and its Spotify helper, on the [releases page](https://github.com/tarilka0gg/mcli/releases/latest): `linux-x86_64` for any 64-bit Intel or AMD processor, `linux-aarch64` for 64-bit ARM.

```sh
tar xf music-1.8.0-linux-x86_64.tar.xz
music-1.8.0-linux-x86_64/install.sh      # copies to ~/.local/share/mcli, links ~/.local/bin/music
```

It needs glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 and later) and the ALSA library.

Releases after 1.0.0 update themselves: `music --update` downloads the newest release, checks its checksum and puts it in place of the installed one. Settings and music stay, and players that are open go on as the new version, each in its window and with its song, on Linux. `music --renew` does that alone, for a `music` that was installed in another way. A `music` built from source is only told that a newer release is out.

## Build and install

Linux, with Rust (stable), ALSA headers and pkg-config:

```sh
git clone https://github.com/tarilka0gg/mcli
cd mcli
cargo build --release
install -Dm755 target/release/term-player ~/.local/bin/music
```

For Spotify also build the helper program and put it beside `music` or anywhere on your `PATH`:

```sh
cargo build --release --manifest-path spotify-helper/Cargo.toml
install -Dm755 spotify-helper/target/release/mcli-spotify ~/.local/bin/mcli-spotify
```

Packages for the build:

| Distro | Packages |
|---|---|
| Gentoo | `media-libs/alsa-lib` `virtual/pkgconfig` |
| Arch | `alsa-lib` `pkgconf` |
| Debian / Ubuntu | `libasound2-dev` `pkg-config` |
| Alpine (musl) | `rust` `cargo` `alsa-lib-dev` `pkgconf` |

`ffmpeg` is optional at runtime: with it, SoundCloud AAC downloads are repacked into normal `.m4a` files that every player can seek; without it they are kept as SoundCloud sends them.

Building on the machine you run it on? Add `RUSTFLAGS="-C target-cpu=native"` for a slightly cheaper cover animation.

mcli builds and runs on musl (Alpine) as well as glibc. On PipeWire systems ALSA must reach PipeWire: install your distro's `pipewire-alsa`, or put this in `~/.asoundrc`:

```
pcm.!default { type pipewire }
ctl.!default { type pipewire }
```

## Use

```sh
music            # last folder; first run: the current folder if it has music, else ~/Music
music ~/Music    # a specific folder
```

| Key | Action |
|---|---|
| `Space` | Play / pause |
| `←` `→` | Seek 10 s |
| `N` `P` | Next / previous |
| `A` | Play next: the selected song comes after the one that plays, from any list. Several play in the order you chose them, before the rest of the queue, also shuffled |
| `W` | Up next: the songs to come in the order they play, also shuffled. `Enter` jumps to one, `A` plays it next, `Delete` takes it out of the queue (not off the disk) |
| `C` | Show the playing track in the list (leaves folders and search) |
| `1` … `5` | Local / SoundCloud / then Spotify, YouTube Music and your music server, each once signed in |
| `F1` `F2` `F3` `F4` | All tracks / albums / artists / folders as playlists (`F5` plays a whole folder, or everything of an artist) |
| `/` `S` | Search / sort (`Shift+S` reverses) |
| `X` `R` | Shuffle (the whole list, each song once) / repeat (off, all, one) |
| `l` | Loop this track on/off |
| `Z` | ASCII size: 1x / 2x / 3x / 4x / 5x finer than the terminal grid (ascii+mini and mini styles) |
| `Tab` `F` | Player views; `Esc` goes back |
| `V` `G` `E` | Cover motion / cover style / visualizer |
| `Shift+L` | Log in to SoundCloud (when logged in: account box, `Shift+X` signs out) |
| `u` | Move the song to the top of the lists in mcli, and on SoundCloud (your likes or your own playlist) when SoundCloud lets apps do it. Again on the first song: back to its place |
| `Delete` | Delete the song from this computer (all saved copies go to the trash, and `D` does not download it again) |
| `Ctrl+Delete` | The same, and take it out of your SoundCloud likes and playlist |
| `D` | On the SoundCloud tab: download likes and playlists |
| `Y` | A SoundCloud song that plays from YouTube: take another version, and keep it |
| `T` | Attach lyrics to a local track |
| `O` | Settings (folder, output, equalizer, SoundCloud, music server, YouTube Music, Spotify, Discord) |
| `?` `Q` | Help / quit |

Media keys work through MPRIS: `playerctl --player=music_cli play-pause`.

Launchers and scripts can search the same way (Linux), in Spotify once signed in, else in SoundCloud:

```sh
playerctl --player=music_cli open 'mcli:search?q=nujabes'          # shows what is found
playerctl --player=music_cli open 'mcli:play?q=nujabes%20feather'  # and plays the first song
```

## SoundCloud login

SoundCloud's web login is two cookies: `oauth_token`, which lasts 24 hours, and `oauth_refresh_token`, which buys a new one. mcli keeps both and renews the token itself, so you log in once.

1. Open a private window, log in to soundcloud.com there.
2. Developer tools → Storage / Application → Cookies → `https://soundcloud.com`: copy `oauth_token` and `oauth_refresh_token`.
3. Close the private window **without logging out** (logging out revokes the login).
4. In mcli press `Shift+L` and paste `<oauth_token> <oauth_refresh_token>` (a space between), or a whole `Cookie:` line holding both.

Why a private window: every renewal replaces the refresh token, so mcli and a browser can't share one login; whichever renews second is logged out. For the same reason, log in separately (one private window each) on each computer that runs mcli.

Only `oauth_token` also works (any of `OAuth …`, `Bearer …`, an `Authorization:` header, `oauth_token=…`, a DevTools row, the JSON-array form), but then you are logged out when it expires.

The login is stored in `~/.config/term-player/sc-session`, readable only by you. Treat it like a password.

Auto-save can be switched off in Settings › SoundCloud or with `"auto_save_played": false` in `config.json`.

## Songs SoundCloud keeps to itself

Some songs are a 30-second preview without Go+, encrypted for SoundCloud's own apps (with Go+ too), or blocked in your country. In the lists they have a small `yt`. mcli does not break the encryption. It looks for the same recording on YouTube: title, artist and length must agree, the label's own upload comes first, and remixes, covers, live, slowed and sped-up versions are left out. If nothing fits, it says so instead of playing something else.

The song's name is sent to YouTube for this, without any login. What was found is kept in `~/.config/term-player/youtube-songs.json`, so each song is searched for once. These songs are only played, not saved. Settings › SoundCloud, or `"locked_from_youtube": false` in `config.json`, switches it off.

## Music server

Settings (`O`) › Music server › *Sign in*: the address, like `music.example.com` or `192.168.1.5:4533`, your user and your password. To sign in with an API key (OpenSubsonic servers such as Navidrome), leave the user empty and give the key as the password.

`F1` search, `F2` starred, `F3` playlists, `F4` albums, `F6` artists, `F5` refresh; `Enter` opens an album, artist or playlist, `Esc` goes back.

- Songs come as the files they are, so FLAC up to hi-res stays lossless, seeking works, and albums play without gaps. What mcli cannot decode (WMA, APE, WavPack, AIFF …) it asks the server to convert to MP3; those songs cannot be seeked in.
- Lyrics come from the server first, then from the usual places.
- mcli tells the server what plays, for its history, play counts and Last.fm if set up there. Settings › Music server switches that off.
- The password is not stored: only a hash made for mcli, in `~/.config/term-player/subsonic-session`, readable only by you. Servers that cannot check a hash (users from LDAP) need the password itself, which is then stored there. Treat the file like a password.
- With `http://` nothing is encrypted: fine at home or in a VPN, not over the internet. A certificate must be one that computers trust, such as Let's Encrypt's.

Tested with Navidrome 0.66, gonic 0.23 and Airsonic-Advanced. One server at a time; starring songs and editing playlists is not possible from mcli yet.

## YouTube Music (experimental)

Tested against stand-ins only, not yet with a real account. Reports are welcome.

Settings (`O`) › YouTube Music › *Sign in*:

- **Firefox, Zen, LibreWolf, Floorp, Waterfox:** choose the browser; you only have to be signed in to YouTube there. mcli keeps no copy of that login, it reads it from the browser each time.
- **Chrome and others** encrypt their cookies, so give the path of an exported `cookies.txt`, or paste the `Cookie` header of a request to music.youtube.com. A pasted login is stored in `~/.config/term-player/youtube-session`, readable only by you. It opens your whole Google account: treat it like a password.

`Shift+L` then `Shift+X` signs out in mcli; the browser stays signed in. Songs are only played, not saved.

YouTube has no official way in for other players, so a change on its side can stop this until mcli is updated. If a song does not start and [yt-dlp](https://github.com/yt-dlp/yt-dlp) is installed, mcli asks it for help. mcli is not made or endorsed by YouTube.

## Spotify (experimental)

Written from Spotify's documentation and tested against stand-ins only, not yet with a real Premium account. Reports are welcome.

You need Spotify Premium and a free app of your own at Spotify, because Spotify does not let one app be shared by everybody:

1. At [developer.spotify.com/dashboard](https://developer.spotify.com/dashboard) choose *Create app*. Any name; tick *Web API*; as redirect URI add exactly `http://127.0.0.1:8898/callback`.
2. In mcli open settings (`O`) › Spotify › *Sign in* and paste the app's *Client ID*. Your browser asks for permission, and its tab appears.

Two players can play the songs; the choice is in settings:

- **Built in** uses [librespot](https://github.com/librespot-org/librespot) in a helper program, `mcli-spotify`. The sound goes through mcli, so equalizer, visualizer and output device work as with any song. Spotify refuses such players for a growing number of accounts; mcli then says so.
- **Soloist** is Spotify's own player without a window. It needs a free key from [Spotify's Soloist page](https://developer.spotify.com/dashboard/soloist); mcli downloads the player from Spotify. The first time, pick the device `mcli` in the Spotify app on a phone or computer in the same network. It plays by itself, so mcli's equalizer, visualizer and output choice do not apply.

Spotify songs are only played: mcli does not save them, does not look up lyrics for them, and draws their covers in the style you have chosen. Signing out (`Shift+L`, then `Shift+X`) deletes the login, Soloist and its key from the computer.

mcli is not made or endorsed by Spotify.

## Tuning

- `MUSIC_AUDIO_PERIOD=<frames>`: the audio period on Linux (default 4096, i.e. about 170 ms queued at 48 kHz). The large default keeps playback clean when PipeWire runs a big quantum to save power; `0` returns to the ALSA default.
- `music --cache-info` shows where settings and caches live; `music --clear-cache` clears the index and lyrics cache. Your music is never touched.

## Credits

mcli started from [noobsera13-hash/music-cli](https://github.com/noobsera13-hash/music-cli) by noobsera13-hash and its contributors. This version is for Linux only, drops Yandex Music and internet radio, is English-only, adds the SoundCloud saving and mirroring, and reworks audio and drawing for lower CPU, memory and wakeups.

The Termux and Android code from the original is still in the tree but is not tested here. Windows and macOS were dropped after 1.6.0.

The layered cover styles are drawn by [underlay](https://github.com/tarilka0gg/underlay); its half-size letters are rendered from [JetBrains Mono](https://github.com/JetBrains/JetBrainsMono) Bold, © The JetBrains Mono Project Authors, under the SIL Open Font License 1.1.

MIT licence, see [LICENSE](LICENSE).
