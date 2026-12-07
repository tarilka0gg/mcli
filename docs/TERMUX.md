# music-cli in Termux

The terminal version is built from source directly in Termux. For an app with a system notification and lock-screen controls, use the [Android app](../README.md#android) instead.

## Installation

In a regular Termux session, install the build tools and PulseAudio:

```sh
pkg update
pkg install git rust clang pkg-config coreutils pulseaudio
cd "$HOME"
git clone https://github.com/noobsera13-hash/music-cli.git
cd music-cli
sh scripts/build-termux.sh
```

The script uses the Android target of the installed Rust toolchain, for example `aarch64-linux-android` on ARM64 or `armv7-linux-androideabi` on 32-bit ARM. It builds with `cargo build --release --locked` and installs the `music` command into `$PREFIX/bin` next to a `music.music-cli.sha256` marker. Run `music --version` to check the result.

- Build without installing: `sh scripts/build-termux.sh --no-install`.
- Install under a different name: `sh scripts/build-termux.sh --name music-cli`.
- To access the "Music" folder in internal storage, run `termux-setup-storage`, grant the Android permission, then start `music "$HOME/storage/music"`. Keep the sources and `target` inside Termux's `$HOME`, where running binaries is allowed.

## Audio and background playback

```sh
pulseaudio --start
pactl info
termux-wake-lock
music "$HOME/storage/music"
# After quitting the player
termux-wake-unlock
```

The CLI sends 48 kHz stereo PCM through `pacat` to the system PulseAudio output. The Termux PulseAudio package uses OpenSL ES by default. If you hear silence on Android 8.0+, you can disable `load-module module-sles-sink` in `$PREFIX/etc/pulse/default.pa`, enable `load-module module-aaudio-sink`, and restart PulseAudio with `pulseaudio --kill` and `pulseaudio --start`. [Termux package configuration](https://github.com/termux/termux-packages/blob/master/packages/pulseaudio/build.sh)

Keep the Termux session open. `termux-wake-lock` keeps the CPU awake while the screen is off. If Android kills Termux, check the system's background-activity and battery-saver restrictions.

## SoundCloud

The terminal player has two sources: the local library and SoundCloud. To log in, press `L` and paste the value of the `oauth_token` cookie from soundcloud.com (see the [README](../README.md#soundcloud)). No extra tools such as `yt-dlp` or Node.js are needed.

## Limitations

- The terminal version supports only the shared PulseAudio output; route selection is handled by Android. CPAL AAudio is used in apps with a Java context. Linux MPRIS, Windows WASAPI Exclusive and Discord Rich Presence are not available in a regular Termux session.
- Android may kill Termux when memory runs low or under power-saving rules. For system media buttons and the lock screen, use the native APK.
