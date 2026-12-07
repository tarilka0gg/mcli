# `term-player` — engineering implementation plan for Windows

> Note: this document describes the original upstream design. This fork has removed YouTube Music, Yandex Music and internet radio; the terminal app now has the local library and SoundCloud only.

**Decision:** ship `x86_64-pc-windows-msvc.exe`, output sound through `cpal` in WASAPI Shared and through `wasapi-rs` in Exclusive. Decode local and network sources through Symphonia with a separate Rust Opus decoder. Read YouTube VOD over HTTP Range after extracting the link with `yt-dlp`, and radio through a sequential source. Separate the audio engine, the playback clock and the visual scene model from the terminal interface.

The plan is based on [SPEC.md](<Z:/анимации/проекты/term-player/SPEC.md>). The build and the DAC check are still to be carried out against the criteria below. `butterfly.py`, `bloom3d.py` and `gods_hand.py` were not found in the accessible part of the project. The visual parameters are taken from the spec, and the comparison with the originals is deferred to the stage 2 acceptance.

## 1. Toolchain, dependencies and compatibility boundaries

### Toolchain

| | MSVC — release | GNU — alternative to be verified |
|---|---|---|
| Target | `x86_64-pc-windows-msvc` | `x86_64-pc-windows-gnu` |
| Build machine | Rust `1.95.0`, Visual Studio Build Tools with MSVC x64 and the Windows SDK | The same Rust, a matching WinLibs/MinGW-w64 x64, GCC and Binutils. For the first run, use the rustc reference points: GCC 14.2, Binutils 2.44, mingw-w64 12.0.0 |
| `cpal` / WASAPI | Shared uses Win32/COM. Exclusive is implemented as a separate backend | The same system APIs. Compatibility of the particular linker and launch is checked by building and playing back |
| Symphonia, Opus, Rubato, FFT, Image, Lofty | Rust code with the chosen features, audio and images without system codecs on the main path | No restrictions for x64 GNU found in the sources |
| Crossterm and Ratatui | Crossterm with `windows`, Ratatui with an adapter for the same Crossterm version | The same Win32 bindings and the same TUI |
| `ureq` or `reqwest` + Rustls | TLS on Rustls, the `ring` cryptography includes C/assembly at build time | For the chosen `ring`, check the build through GCC and HTTPS on a clean Windows |

MSVC lowers the risk at the junction of Win32, the SDK and native cryptography. GNU makes sense to keep as a smoke build if WinLibs is needed. The presence of the Rust target and the Windows bindings confirms that building from sources is possible. The criterion for GNU support is a successful link, HTTPS, real sound and a check of the PE imports. In the `cpal 0.18.2` sources, Windows output is opened with `AUDCLNT_SHAREMODE_SHARED`; changing the toolchain does not change that. [Rust MSVC](https://doc.rust-lang.org/rustc/platform-support/windows-msvc.html), [Rust GNU](https://doc.rust-lang.org/rustc/platform-support/windows-gnu.html), [WASAPI source in CPAL 0.18.2](https://github.com/RustAudio/cpal/blob/v0.18.2/src/host/wasapi/device.rs), [`ring` build](https://docs.rs/crate/ring/latest/source/build.rs)

### Pinning `Cargo.toml`

Pin direct versions with `=`, keep `Cargo.lock` in the repository and build with `--locked`. An empty feature set in the table means default features are disabled and there are no additional features. The `release` profile is thin LTO, `codegen-units = 1`. For distribution, check the MSVC build with a static CRT and its launch on a clean Windows 10/11 x64.

| Dependency | Exact version | Features |
|---|---:|---|
| `cpal` | `=0.18.2` | Empty. WASAPI is available on Windows out of the box |
| `wasapi` | `=0.27.0` | Empty. Windows-only, stage 4 |
| `symphonia` | `=0.6.1` | `flac`, `wav`, `pcm`, `mp3`, `ogg`, `vorbis`, `aac`, `alac`, `isomp4`, `mkv`, `id3v2` |
| `symphonia-opus` | `=0.1.3` | Empty. Register `OpusDecoder` in the shared `CodecRegistry` |
| `rubato`, `audioadapter-buffers` | `=1.0.1`, `=2.0.0` | Rubato without default features, sinc is available without `fft_resampler`. Defaults for the adapters |
| `ringbuf`, `crossbeam-channel` | `=0.4.8`, `=0.5.15` | Defaults. SPSC for PCM and analysis, bounded channels outside the callback |
| `rustfft` | `=6.4.1` | `avx`, `sse` with CPU capability detection at startup |
| `ratatui`, `crossterm` | `=0.30.2`, `=0.29.0` | `crossterm_0_29` for Ratatui. `events`, `windows`, `bracketed-paste` for Crossterm |
| `image` | `=0.25.10` | `jpeg`, `png`, `webp` |
| `lofty` | `=0.25.5` | `id3v2_compression_support` |
| `ureq` | `=3.5.2` | `rustls`, `json`. The only HTTP client in the main build |
| `serde`, `serde_json`, `rand` | `=1.0.228`, `=1.0.145`, `=0.9.2` | Defaults and `derive` for Serde. Defaults for the rest |
| `unicode-segmentation`, `unicode-width`, `url` | `=1.13.3`, `=0.2.2`, `=2.5.8` | Defaults |
| `sha2`, `zip` | `=0.10.9`, `=8.6.0` | Defaults for `sha2`. Only `deflate-flate2-zlib-rs` for `zip`, for the Deno archive |
| `windows` | `=0.62.2` | Windows-only. `Win32_Foundation`, `Win32_Media_Audio`, `Win32_Media_MediaFoundation`, `Win32_Security`, `Win32_Storage_FileSystem`, `Win32_System_Com`, `Win32_System_JobObjects`, `Win32_System_LibraryLoader`, `Win32_System_Threading` for direct Win32 calls |

Symphonia 0.6.1 separates containers and decoders. `isomp4` opens M4A, `aac` provides AAC-LC and an ADTS reader, `alac` decodes ALAC. `ogg` and `mkv` read containers with Opus, and Opus itself is added by `symphonia-opus`. In the first codec check, run Ogg Opus with `pre-skip` and WebM Opus with `CodecDelay` and preroll separately. [Symphonia features](https://docs.rs/crate/symphonia/0.6.1/features), [ADTS reader](https://docs.rs/symphonia-codec-aac/latest/symphonia_codec_aac/struct.AdtsReader.html), [Opus for Symphonia](https://docs.rs/crate/symphonia-opus/latest), [Rubato 1.0.1](https://docs.rs/crate/rubato/1.0.1), [Ratatui features](https://docs.rs/crate/ratatui/0.30.2/features), [Crossterm features](https://docs.rs/crate/crossterm/0.29.0/features), [Image features](https://docs.rs/crate/image/0.25.10/features), [Lofty features](https://docs.rs/crate/lofty/latest/features)

`ureq` was chosen for its synchronous API for dedicated workers and for `timeout_per_read`, which lets a live stream be held for hours while still detecting a hang of an individual read. For finite requests, also set an overall deadline. If asynchronous cancellation of a large number of connections is ever needed, the alternative profile is `reqwest =0.13.5` without defaults with `rustls-no-provider`, `json`, `query` and `rustls =0.23.46` without defaults with `std`, `ring`, `tls12`. Install the `ring` provider before creating the client. The standard `rustls` feature in Reqwest uses a different provider, so check the resulting feature graph. Keep a single HTTP stack in the release. [Ureq and TLS features](https://docs.rs/crate/ureq/3.5.2/features), [Ureq timeouts](https://docs.rs/ureq/3.5.2/ureq/config/struct.ConfigBuilder.html), [TLS in Reqwest](https://docs.rs/reqwest/0.13.5/reqwest/tls/index.html)

## 2. Threads, audio and synchronisation

### Thread ownership

| Thread | What it does | Connection to the others |
|---|---|---|
| **UI** | Owns the terminal and `AppState`. Reads the keyboard and mouse, applies events, draws at 30–60 fps during animation and on change when idle | `poll` with the frame deadline, then `read` only when there is an event. `try_send` / `try_recv`. Terminal output may wait on the OS, so it is isolated from the sound |
| **Audio control** | Owns the device, the transport state and the playback generation. Accepts commands, starts and cancels decoding, recovers the device | Bounded channels with the UI and workers. Passes compact atomic parameters and fixed messages into the callback |
| **Decoder** | Owns the `MediaSource`, the demuxer, the decoder and the resampler. Produces PCM and prepares the next track | The sole PCM SPSC producer. In network reads it waits with cancellation and a bounded timeout |
| **Output** | A shared buffer-fill function for the `cpal` callback and the event-driven WASAPI Exclusive. Reads PCM, applies gain, writes timing and data for analysis | SPSC and atomics. Memory is allocated before start. The fill function contains no file I/O, waiting, logging, FFT, allocations or destruction of heap objects |
| **Analyser** | Reads the signal delivered to the device, computes FFT, bass and the waveform, publishes the latest coherent frame | A separate SPSC from the output. On overload analysis data is dropped while PCM keeps flowing |
| **Background workers** | Scanning, cache, covers, LRC, catalogue requests, network transport and processes | Bounded queues. Playback, cancellation and stopping take priority over search, images and downloading |

The initial PCM setup is blocks of 256 frames, a ring with a capacity of the order of 250–350 ms, and local prefill before start of 50–100 ms. A frame contains the samples of all channels. A block carries `generation`, `track_id`, the position and the number of valid frames. For the network, raise the start threshold to 300–600 ms via a compressed-data buffer or a separate decoder reserve. The callback always fills the whole device-format buffer. On starvation it fills the remainder with silence, increments the underrun counter and moves the transport to `Buffering` via control. Recovery after an underrun is with a short ramp.

**Commands and telemetry.** `Open`, stop and device change receive acknowledgement. Series of seek and volume are coalesced to the last value. The UI keeps an unacknowledged transport command locally if the queue is temporarily full, and retries sending on the next tick. Frequent position/FFT/scan-progress updates are replaced by fresh snapshots. Stale results of covers, search, LRC and network are discarded by request keys. Callback errors are reduced to a compact code and a counter. Decoding them and displaying them happen in control and the UI.

### Output format and quality

- **Shared.** Request the configuration of the system or chosen endpoint. Convert channels and rate in the decoder to avoid extra rate conversion in Windows. When the rates match, skip the resampler. Support mono → stereo, stereo, and explicit multichannel conversion only when the layout is known. On a change of the default endpoint and on device removal, re-check the configuration, invalidate PCM of the previous format and resume from the last confirmed position. The user sees the source format and the output format separately. [CPAL configurations](https://docs.rs/cpal/0.18.2/cpal/struct.StreamConfig.html), [WASAPI changes in CPAL](https://github.com/RustAudio/cpal/blob/v0.18.2/CHANGELOG.md)
- **Resampling.** `rubato::Async` with sinc, a fixed input block and pre-allocated buffers. The starting parameters to verify are 256 taps, oversampling 128, Blackman-Harris and a cutoff per Rubato's recommendation for the chosen window. Account for `output_delay()`, drain the tail and limit output to the number of expected frames. Linear interpolation is fine for the visual waveform, where it is safe for audio quality. [Rubato documentation](https://docs.rs/rubato/1.0.1/rubato/)
- **Volume.** Display 0–100%, make the scale below maximum logarithmic. Smooth the target gain over 5–15 ms. With integer output, saturate the range and correctly pack 24 valid bits into a 32-bit container. For 24-bit PCM, normalisation by a power of two in `f32` is reversible with a correct conversion. Check the extreme samples and the low bits with a test.
- **Exclusive.** Use event-driven output through `wasapi-rs` on a separate thread with COM. Check `IsFormatSupported` for the source rate and a valid bit depth. Open event-driven render, set the event handle, fill the start buffer, start the client. On `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED`, reopen a new client with the aligned size. If the endpoint is busy, Exclusive is disallowed or the format is unsupported, fall back to Shared and show the reason. Store `[requested mode, actual mode]` separately. [WASAPI Exclusive](https://learn.microsoft.com/en-us/windows/win32/coreaudio/exclusive-mode-streams), [IAudioClient Initialize](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudioclient-initialize), [wasapi-rs event mode](https://docs.rs/wasapi/latest/wasapi/enum.StreamMode.html)
- **Quality indicator.** Show `Exclusive · native` when the rate, channels and exact sample packing match. The condition for passing the source PCM through unchanged is unity gain and no mixing, SRC or DSP on the verified stretch. Transitions with a ramp change the samples. The `Bit-perfect` indicator is allowed only after this path has been verified, and a claim about a specific DAC needs a check beyond the application's buffer.

### Seek, pause, gapless and the clock

1. **Seek** is a transaction by `request_id`. Fade out the old signal with a short ramp. The decoder stops supplying the old generation, the consumer flushes it after acknowledgement. Perform `SeekMode::Accurate` with the necessary preroll, reset the decoder and SRC. Decode from the actual position to the target sample by timestamp and time base. For MP3, check the warm-up of the bit reservoir; for Opus, the preroll after seek. Deliver the new PCM and raise the gain. When seeking while paused, prepare the PCM and stay paused. If the operation fails, return the confirmed position or explicitly move the source to a recoverable error. Repeated seeks cancel the previous result. [`FormatReader::seek` contract](https://docs.rs/symphonia-core/0.6.1/symphonia_core/formats/trait.FormatReader.html)
2. **Pause** — after the ramp, do not advance the content cursor. For a local source, keep a short prepared buffer. For live radio, close the stream and on resume connect to the current broadcast. For the UI, store the user's intent and the actual `Buffering` / `Playing` / `Paused` state separately.
3. **Gapless** — open the next local track in advance and prepare its start while the previous one plays. Account for decoder delay and padding exactly once. In Symphonia 0.6, gapless is enabled by default in `AudioDecoderOptions`; for a plugged-in decoder, compare the length of the actual PCM with `Packet::dur` and the trim fields. With the same output format, the next track begins in the same output stream immediately after the last valid frame. When the source rate changes in Shared, bring both segments to a fixed output format and measure the boundary taking the SRC delay into account. When reopening Exclusive for a new rate, a hardware pause is possible. For MP4/AAC without reliable priming data, guarantee a join without a pause added by the application, preserving the format limitation. [Gapless in Symphonia 0.6.1](https://github.com/pdeljanov/Symphonia/blob/v0.6.1/GETTING_STARTED.md), [`Packet` semantics](https://docs.rs/symphonia-core/0.6.1/symphonia_core/packet/struct.Packet.html)
4. **Unified clock.** The callback publishes the mapping `track_id + media_frame → playback timestamp`. Progress, metadata changes and LRC use it, taking the device queue and SRC delay into account. Limit extrapolation by monotonic time to the end of the buffer actually delivered. Silence during an underrun does not advance the track position. Bind `TrackChanged` and `Ended` to the expected output of the corresponding frame, not to the decoder's read.

### FFT and oscilloscope

Capture the signal after gain from the frames delivered to output, before packing into an integer format. Pass blocks with `generation`, playback time and rate to the analyser. On overflow the producer drops a block, the consumer detects the gap by number and resets the window. The PCM ring has exactly one consumer.

In the analyser, bring the stream to 48 kHz with anti-aliasing. For the spectrum, use two L/R windows with the powers combined, so that out-of-phase stereo does not "vanish". Hann, `N=2048`, hop 512, pre-computed window, logarithmic band edges of 20 Hz–16 kHz and scratch for `process_with_scratch`. Low bands should be merged where the FFT gives a single independent bin. For the glow, take the bass from the 45–150 Hz energy with an adaptive floor, an attack of about 25 ms and a decay of 180–250 ms. For the wave, store min/max or short samples per column and draw them in Braille 2×4. In `Off`, disable the FFT and wave data. If cover reaction is enabled, keep a cheap bass meter in the analyser.

A 2048 window at 48 kHz takes 42.7 ms, and its centre is 21.3 ms from the freshest sample. So the visualisation contract is **no decoder queue and no interference with the sound**, with a measurable offset relative to the output clock. For acceptance, set p95 within 80 ms on a local signal in Windows Terminal.

## 3. Streaming through Symphonia

`MediaSource` requires `Read + Seek + Send + Sync`, but whether real seeking is possible is determined through `is_seekable()`. `Read` may wait only in the network or decoder thread. A temporary shortage of bytes does not return `Ok(0)`, otherwise the demuxer will see EOF. `MediaSourceStream` provides its own buffering, which does not replace random access to the container. [MediaSource contract](https://docs.rs/symphonia-core/0.6.1/symphonia_core/io/trait.MediaSource.html)

### YouTube and finite HTTP files

1. **Extraction.** `yt-dlp` is launched without a shell, with separate arguments and `--ignore-config`. Search returns a bounded list through `ytsearchN`, playlists are expanded page by page or with a hard limit. For the selected track, obtain structured JSON, metadata and audio-only candidates in order of quality. For the direct path, HTTP(S) WebM/Opus and M4A/AAC with a self-contained URL and the required `http_headers` are allowed. YouTube Music URLs go through the same resolver. Text search is against the YouTube catalogue; a separate YouTube Music listing is not part of this plan. [yt-dlp formats and extractors documentation](https://github.com/yt-dlp/yt-dlp)
2. **HTTP Range.** With the first request, check a small range with `Accept-Encoding: identity`. Confirm `206`, the `Content-Range` bounds and the full object length. Implement `RangeMediaSource` with a byte position, `SeekFrom::{Start, Current, End}`, pages of the order of 256–512 KiB, an LRU of 16–32 MiB and read-ahead of the adjacent page. `seek` changes the cursor, loading starts on `read`. Control the object's identity by a strong ETag where there is one, and by length. When the object changes, reset the cache. On `200` in response to a non-zero Range, forbid random access. On `416`, re-check the length. For `403` on an expired CDN URL, repeat the extraction once, then reconnect the demuxer to the same entry and restore the confirmed time. Do not merge the cache of the old and new URL without an identity check. [RFC 9110 — Range](https://www.rfc-editor.org/rfc/rfc9110.html#name-range-requests)
3. **Containers.** M4A with `moov` at the end is opened by reading the needed tail and returning to `mdat`. WebM can play sequentially if the headers come first, but seeking depends on the file structure and the index. For a source without Range, first try a proven sequential container, for example WebM with early headers. If M4A requires random access, try another format from the listing. If only such an M4A is available, offer a separate action of downloading into a bounded temporary file. This way streaming mode starts without downloading the whole object.
4. **Pipes.** Use `yt-dlp -o -` as a fallback for a selected stream that passes the sequential demuxing test. Collect the exit code and stderr separately, otherwise a full stderr can block the process. A pipe gives no random seek and does not fix an MP4 with a late `moov`. An optional `ffmpeg.exe` is a fallback for HLS/DASH and unsupported containers. Its output in a known PCM format can be connected straight to the ordinary PCM pipeline, without relaunching Symphonia. In the base release, direct URLs and supported radio work without FFmpeg.

**"Out of the box" for YouTube.** Look for `yt-dlp.exe` next to the player, then in `PATH`. The installer from the YouTube tab, on an explicit click, downloads the official `yt-dlp.exe` and, if necessary, `deno.exe`. The player release has a verified set of versions and SHA-256. Download into a temporary file, verify the hash, accept only the expected `deno.exe` from the ZIP, verify that it runs and then install. If the player folder is read-only, use a managed directory in `%LOCALAPPDATA%`. Both helpers can be put into the portable ZIP. Cancelling closes the child process tree, including the JS Runtime. For `D`, save the selected original audio format via a temporary file, with name validation and without overwriting an existing track. The player shows separate statuses for a missing Runtime, access restrictions and an extractor failure. The availability of a particular video depends on YouTube and the extractor version. [Official EJS Setup Guide](https://github.com/yt-dlp/yt-dlp/wiki/ejs), [announcement of the external JS Runtime](https://github.com/yt-dlp/yt-dlp/issues/15012), [YouTube extraction restrictions](https://github.com/yt-dlp/yt-dlp/wiki/PO-Token-Guide)

### Radio and live HTTP streams

- **Main path:** HTTP(S) → HTTP body with chunked framing handled → ICY filter → bounded byte buffer → sequential `MediaSource` → Symphonia → PCM. The sequential source reports `is_seekable = false`, an unknown length and `Unsupported` for random seek. MP3, ADTS AAC-LC, Ogg Vorbis/Opus and native FLAC are checked by content. MIME and extension serve as a hint.
- **ICY:** request `Icy-MetaData: 1`. After every `icy-metaint` audio bytes, read the length byte, then `16 × length` bytes of metadata. The block may be cut by any network read. Remove it before the demuxer and send `StreamTitle` as a separate event. For the old status line `ICY 200 OK`, provide a separate Ureq transport adapter that normalises the first line before the HTTP parser. Check the fragmentation of this line and that no first audio bytes are lost. [Ureq transport interface](https://docs.rs/ureq/latest/ureq/unversioned/transport/index.html)
- **AAC:** the built-in Symphonia decoder supports LC. For ADTS HE-AAC v1/v2 on ordinary Windows 10/11, provide the system Media Foundation AAC MFT. For radio with an unknown profile, check this path from the first frame on samples with implicit SBR/PS. Handle the MFT output format change and recreate the SRC when the rate or channels change. Load Media Foundation lazily, so that Windows without media components still runs the base player. There, AAC-LC through Symphonia remains, with an explicit message for an unsupported profile. [Symphonia AAC profiles](https://docs.rs/crate/symphonia-codec-aac/latest), [AAC Decoder in Media Foundation](https://learn.microsoft.com/en-us/windows/win32/medfound/aac-decoder)
- **Reliability:** limits on the startup probing, HTTP headers and playlists, a bounded buffer of the order of 1 MiB for compressed bytes, and a separate limit on accumulated PCM. In live mode, set a timeout for a single read and no overall session deadline. On a drop — reconnect with backoff, a new PCM generation and a ramp. The single listener is disconnected on the Stop command; timeouts and cancellation release the decoder even when the server hangs. For `.pls`/`.m3u`, allow bounded link parsing and a redirect depth. Recognise HLS by `#EXT-X-*` and route it to the optional backend.
- **Radio Browser:** server discovery per the API recommendation, rotation on timeout, paginated `/json/stations/search`, playback by `url_resolved`. Store favourites by `stationuuid`. When a station is selected, send `/json/url/{stationuuid}` according to the service protocol. Search, the catalogue and favourites work independently of the current station connection. [Radio Browser API](https://api.radio-browser.info/)

## 4. ASCII engine and visualisation

### Contract and texture preparation

`core/art.rs` accepts a `CoverScene` and `GridMetrics` and writes into a reusable `AsciiFrame`. `CoverScene` holds the texture, the palette, the mode, the angle, the transition phase, the bass and the spectrum. `GridMetrics` is the number of visible cells, their aspect and the cover area. `AsciiCell` contains a single-cell glyph, RGB foreground/background and coverage. Blending and brightness computation inside the engine happen in linear RGB, with a conversion to sRGB before output. The terminal adapter transfers the finished characters and colours into the `ratatui::Buffer`.

Loading on the worker goes in the order `front cover` from the tags → `cover.*` → `folder.*` → `front.*` → a procedural record with a stable seed. Limit the bytes, pixels and decode size. Bring the image to a texture of up to 512×512 and pre-build several downscaled levels for sampling under heavy minification. Keep the crop and 2–4 stable dominant colours. If the cover is late, show the procedural one immediately and assemble the real one when it arrives for the same `track_id`.

### Frame math

1. **Proportions.** With `a = cell_w / cell_h ≈ 0.5`, convert the cell-centre coordinates into scene space as `x = (col + 0.5 − cx) × a / s`, `y = (cy − row − 0.5) / s`, where `s` is the scale in units of cell height. Radius, perspective and particle distances are computed in this space. One circle takes roughly twice as many columns as rows. `a` is configurable, because the cell size depends on the font and zoom. A similar conversion already exists in [ascii_engine.py](<Z:/анимации/проекты/ascii-video/ascii_engine.py:263>).
2. **Vinyl / CD.** Mask the circle by `r² = x²+y²`, define the hole, the image zone and the outer rim separately. To sample the cover, rotate the coordinates by `−θ`. Build the thin grooves as a function of radius with attenuation at frequencies above the grid resolution. Define the wide highlight with an angular mask in scene coordinates, so that the disc rotates relative to the light. The target speed is `ω₀ = 2π × 33⅓ / 60` rad/s. On every tick `ω ← ωtarget + (ω − ωtarget) exp(−Δt/τ)` and integrate the angle, with `τ` of the order of 0.25–0.45 s. On pause the target speed is zero. A long skipped UI frame must not cause a jump in the transition phase.
3. **3D around Y.** The model is a thin square cuboid of size `2 × 2 × 0.06`. The camera is at `z = D`, for example `D = 3.5`, looking toward the origin. The projection of a point is `X = Dx/(D−z)`, `Y = Dy/(D−z)`. For a cell, build a ray through `(x,y,0)`, rotate the ray by `−θ` around Y and find the nearest intersection with the box by the slab method. This gives perspective-correct UV, the visible face and a stable edge at 90°. The front is the cover, the back is a shaded design. The lighting of each face is `ambient + diffuse × max(0, n·l)`, with a thin emissive edge. In edge cells, take several fixed sub-samples, preserving a stable silhouette.
4. **Bloom and alpha.** From the linear brightness `Y = 0.2126R + 0.7152G + 0.0722B`, extract a bright mask with a soft threshold. Blur it with a separable box blur using running sums, 2–3 pairs of passes, `O(width × height)` per pair. For an equal physical radius, the horizontal radius in cells is about `ry/a`. Add scattered light of the local palette colour, modulating the strength with the smoothed bass. On the outer halo use sparse glyphs and a black background. During fading, coverage lowers the glyph density and the contribution of its colour. Choose the density table by the user's palette, with slight hysteresis at the level boundaries. For half-block use two vertical probes, the upper and the lower, as the glyph and background colours.
5. **Assembly on track change.** The seed is fixed by the track ID and the transition. At the start, define a bounded set of particles with targets in the visible cells. Targets appear with a delay based on radius and fixed noise. The position is interpolated toward the target by `smoothstep`, colour and coverage build up separately. On a collision, pick the brighter particle, resolving a tie stably. Duration 0.6–0.9 s. On a quick Next, cancel the old transition; on resize, recompute the bindings from normalised coordinates. In reduced motion, show the new art immediately or via a short fade.
6. **Bars / Wave / Orbit.** Bars use the spectrum and falling peaks, with colours from the cover palette. Wave converts vertices into Braille points with min/max sampling so that transients are preserved. Orbit places the bases of the rays on a circle in the physical cell coordinates, leaving room for the glow and clipping the excess in the compact layout.

### Windows Terminal budget

Enable the alternate screen, raw mode and mouse capture once per TUI session. Restore the terminal on exit, error and panic. In a normal frame use the Ratatui diff, one buffered output and one flush. A full redraw is permitted on resize and session restore. Remove per-cell string formatting and random noise that changes the colour of all cells every frame. Reuse the `Grid`, the blur maps, the particles and the temporary strings. Check that the artwork's glyphs are one cell wide. Measure metadata by grapheme clusters and display width, stripping control sequences from tags and the network.

On a stable frame, draw only on changes. During animation, measure separately the grid construction, the diff/write, the number of changed cells and the bytes per frame. Under overload, successively lower the cover rate to 30 fps, limit the bloom area and simplify Orbit. The acceptance below requires measurement in a real terminal, since fast CPU rendering alone does not confirm smooth delivery through ConPTY.

## 5. Modules and contracts

| Contract | Fields and semantics |
|---|---|
| `AudioCommand` | `Open { playable, autoplay, request_id }`, `SetPaused(bool)`, `Seek { target, request_id }`, `SetVolume`, `SetDevice { endpoint_id, requested_mode }`, `PrimeNext { playable, queue_revision }`, `Stop`, `Shutdown`. Next/Prev/Repeat choose in `app` which track to open or prepare |
| `AudioEvent` | `Opened { meta, capabilities, generation }`, `TransportChanged`, `SeekCompleted { request_id, actual }`, `TrackChanged`, `Ended`, `DeviceChanged { actual_format, actual_mode }`, `Error { source, kind, recoverable }`. The frequent position and counters go through a separate `PlaybackSnapshot` |
| `TrackMeta` | Stable ID, source identifier, title, artist, album, disc/number, duration?, container, codec, source rate, channels, bit depth?, bitrate?, artwork key. A temporary CDN URL and signed headers stay inside `stream` |
| `AppState` | Layout, tab, input focus, selected IDs, source, queue and history, sort/filter, transport snapshot, settings, `LyricsState` and the cover key. Mutated by the UI thread through a single reducer that returns effects |
| `LyricsState` | `Idle`, `Loading { track_id, request_id }`, `Synced { lines, source }`, `Plain { text, source }`, `Instrumental`, `Unavailable`. The active line is computed from the playback clock by binary search |
| `AsciiFrame` | `Grid<AsciiCell>`, size and aspect, frame identifier. `CoverScene` is available to another frontend and contains the material for pixel rendering, including the texture and the glow parameters |
| `Playable` / `SourceCapabilities` | The source to open, `seekable`, `is_live`, duration?, reconnect capability. Capabilities are refined after probing. The progress bar and the seek commands use the same set of capabilities |

**Library.** The order of roots is CLI arguments, the current music folder, the saved library. If the list of roots is empty, the player offers to choose a folder. Scanning in batches, without following junctions/reparse points by default. The `config/cache.json` cache lives under the application state directory, by default in `%LOCALAPPDATA%\term-player`. The entry key is the path and a fingerprint of size and modification time; version the cache file format. Write through an adjacent temporary file and an atomic replace on Windows. An access error on a whole root is not treated as deletion of the entire library. Keep existing entries until a successful pass. Sorting is stable, with the ID as the last key and unknown values at the end. "Date added" is the time of first observation, mtime is stored separately. Search uses pre-computed strings and a snapshot of the catalogue. Fisher–Yates shuffles the tail of the queue, the Prev history is stored separately, and a change of sorting does not start a different track.

**Lyrics.** Priority `.lrc` → tags → LRCLIB cache → network. For LRC, support BOM, `[mm:ss.xx]` and milliseconds, several tags per line, `[offset:±ms]`, repeated and unordered timecodes. For `SYLT`, use Lofty's typed ID3v2 access and `SynchronizedTextFrame::parse` for the binary payload. Convert timestamps in MPEG frames only when the frame duration is known. `USLT`/`LYRICS` pass as plain, or as LRC if valid timecodes are present. For LRCLIB, call `/api/get` with encoded artist/title/album/duration, check the metadata and the duration within about two seconds. Cache what is found and, briefly, a confirmed miss. A timeout and `429/503` count as a temporary state. Karaoke follows seek and freezes on pause. [Reading SYLT in Lofty](https://docs.rs/lofty/latest/src/lofty/id3/v2/tag.rs.html), [LRCLIB contract and matching](https://github.com/tranxuanthang/lrclib/blob/main/ARCHITECTURE.md)

## 6. Four stages and Definition of Done

### Stage 1 — local MVP

**Files:** `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.cargo/config.toml`, `src/main.rs`, `src/app.rs`, `src/config.rs`, `src/core/{mod,types,audio,library}.rs`, `src/core/audio/{decode,output,shared}.rs`, `src/ui/{mod,input,player_pane,list_pane}.rs`.

Implementation order — decoding into a test PCM sink, then Shared and the clock, then control, the queue and the library. Do a minimal link run for both targets. On MSVC, check the ladder of 44.1 / 48 / 88.2 / 96 / 192 kHz on fixtures, even if the endpoint accepts only one of these rates. The minimum for the stage is FLAC, WAV, MP3 and Ogg Opus. Before moving on, also open ALAC, AAC-LC, Ogg Vorbis and WebM Opus through the same interfaces.

**Done when:**

- `cargo check --locked`, Clippy and the tests pass on MSVC. GNU has a recorded result of a separate build and launch.
- Synthetic PCM/FLAC fixtures pass the seek test with an error of up to one source frame. MP3/Opus are checked against a reference decode after preroll. Fifty quick seeks, pauses and switches do not let PCM of the old generation out after a confirmed change.
- Two adjacent PCM tracks give an exact concatenation in the test sink. For MP3 and Opus, encoder delay, padding and the absence of an extra pause at the join are verified.
- The 42/58 split, keyboard, mouse, clicks on the progress bar, six sort orders, shuffle history and three repeat modes pass a manual scenario. Scanning a large catalogue and reopening the cache do not interfere with input and sound. 30 minutes of local playback without software underruns under ordinary background load.

### Stage 2 — ASCII, covers and FFT

**Files:** `src/core/{art,fft}.rs`, `src/core/art/{texture,geometry,particles}.rs`, `src/ui/art_widget.rs`, additions to `output.rs` and `player_pane.rs`.

First static golden frames, then the disc and 3D, then blur and particles, then analysis with the output clock. The test frames are 0°, 45°, 89°, 90°, 91°, 180°, as well as resize and a track change in the middle of the reveal.

**Done when:**

- Disc, Spin 3D, Static Glow, four glyph palettes, a switchable assembly, Bars/Wave/Orbit/Off are present. The circle is physically round, the edge is visible at 90°, the back-side texture is oriented predictably.
- An impulse gives a predictable oscilloscope trace, 60 Hz excites the bass and bloom, 1 kHz lands in its own band. When analysis frames are skipped, the sound does not break up. The p95 desynchronisation from local playback is ≤80 ms.
- On a saved Windows Terminal profile, for example 140×45 cells in Split and 160×55 in Zen, the p95 frame time including output is ≤33 ms at the target 30 fps. Enable 60 fps if p95 ≤16.7 ms on the same test. A screen recording confirms the absence of visible flicker during animation, resize and cover change.
- For the final visual acceptance, compare the silhouette, glowing edge, particle transition, colour and motion with the three original references. The files themselves or recordings of them running are needed.

### Stage 3 — Zen and subtitles

**Files:** `src/core/lyrics.rs`, `src/core/lyrics/{lrc,tags,lrclib}.rs`, `src/ui/zen_view.rs`, additions to `app.rs` and `config.rs`.

**Done when:** `Tab`/`F` toggle Split and Zen, `L` cycles through the three layouts. The 3–5 karaoke lines, full-screen art with the visualiser and the side lyrics panel are verified. The LRC fixtures with offset, USLT, SYLT, Vorbis/MP4 tags, instrumental, a wrong match duration and the offline cache pass. Two track switches in a row do not substitute the result of the old request. Pause, a quick seek backward and a natural gapless transition update the line and the cover by the shared clock. In a small window, the text and progress are readable without overlap.

### Stage 4 — streaming, Exclusive and `.exe`

**Files:** `src/core/stream.rs`, `src/core/stream/{http_source,icy,youtube,radio_browser,helpers}.rs`, `src/core/audio/{exclusive,mf_aac}.rs`, `src/ui/{source_tabs,settings,help}.rs`, `dist/`.

Start with a local HTTP test bench, then connect the catalogues and real sources. Check Exclusive on the system endpoint and on a separate USB DAC. The release will include the main `.exe`, instructions and the dependency licence notices in the archive. Add the verified `yt-dlp.exe` and `deno.exe` to the YouTube bundle.

**Done when:**

- The bench passes MP4 with `moov` at the beginning and at the end, WebM with and without an index, HTTP `206/200/416`, a short range response, an expired URL, a redirect and a body cut-off. A large ranged file plays until the download finishes. A long session holds the set memory budget.
- Radio passes MP3, AAC-LC, HE-AAC on Windows with Media Foundation, Ogg Vorbis/Opus and FLAC. Chunked, ICY metadata across block boundaries, `ICY 200 OK`, reconnect, pause and the absence of seek for live are verified.
- YouTube is verified from scratch on a clean system: search, a YouTube Music URL, a playlist, playback, VOD seek where supported, installation of both helpers and `D`. Cancelling leaves no child processes and no half-written files passed off as a finished track.
- Exclusive is verified at a supported rate and with a genuinely busy or disconnected device. On fallback, sound is restored and the UI shows Shared and the reason. On the verified native 24-bit path, the samples before being handed to WASAPI match the source PCM.
- Clean Win10/11 x64 machines run the `.exe` without Rust, Build Tools, OpenSSL, FFmpeg and third-party audio DLLs for local music. The PE imports are checked via `dumpbin /DEPENDENTS` or an equivalent. The release is built from the pinned lockfile.

## 7. Risks and the move to Option A

| Risk | How we check and what we do |
|---|---|
| The terminal grid loses texture, depth and halo | At stage 2, compare the original references in motion with three different covers, including a dark and a fine-detailed one. If 30 fps is reached only at the cost of a noticeable degradation of silhouette or glow, move to a GPU prototype |
| DACs and drivers differ in Exclusive and valid bits | One shared output contract, a matrix of real devices, an explicit fallback. Do not substitute the ability to open the device for confirmation of the format |
| Gapless depends on the container, trim and the device rate | Exact fixtures and separate metrics for software pause, source padding and endpoint reopening |
| YouTube changes its output, CDN and JS requirements | A versioned resolver and an updatable helper bundle. Checking real videos before release, with the network core covered by the local HTTP bench |
| Media Foundation is missing or the device changes format on air | Lazy loading, a test on Windows without media components and a test of dynamic MFT output format change |

**Option A.** Add a windowed frontend as a separate build target. It uses `AppState`, the reducer, the commands, the clock, `CoverScene` and the same spectrum and lyrics models. `egui` handles layout, input and settings, `wgpu` draws the scene. For the ASCII aesthetic — a glyph atlas and batched instance drawing. For a true glow — the scene in a linear HDR texture, bright-pass, downsample and blur at several resolutions, an additive composite, then tone mapping and sRGB. The control text is drawn on top of the final light. Since `CoverScene` contains the original texture and the 3D parameters, the GPU can draw a detailed scene with the same angle, phase and bass.

The first GPU prototype must play the same track, draw Disc, 3D and the assembly, show a p95 measurement at 60 fps and pass the same seek, Zen and device-switching scenarios. Take the decision on the move from paired recordings of the same material in the TUI and the GPU.
