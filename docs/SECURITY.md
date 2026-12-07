# Trust in the Windows build

The upstream `music.exe` is built in GitHub Actions from open source and released without an Authenticode signature. SmartScreen takes publisher and per-file hash reputation into account, so a new binary may show a warning. Antivirus scoring can also be influenced by HTTPS connections and Windows DPAPI calls, which the player uses to fetch media and protect its own session file. The reason for any specific antivirus detection is determined by that engine's report. [How SmartScreen evaluates reputation](https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation)

## Account data

The player never reads your browser profile. To log in to SoundCloud you press `L` and paste the value of the `oauth_token` cookie yourself; nothing is extracted from the browser automatically. Treat that token like a password: anyone who has it can act as your SoundCloud account. To revoke it, log out of soundcloud.com in the browser.

The token is saved in the `sc-session` file in the app data folder (`music --cache-info` shows where). On Windows the file is encrypted with DPAPI for your user account; on Linux and macOS it is written with owner-only permissions (`0600`), and the player refuses to read it if other users can access it. Logging out with `L` deletes it.

## How to verify a file

Download the release binary and `SHA256SUMS` from the same release page. In PowerShell, from the download folder, run:

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath .\music.exe
Select-String -LiteralPath .\SHA256SUMS -Pattern '\s+music\.exe$'
```

Compare all 64 characters of the SHA-256. A match confirms the file is identical to the published artifact. Note that the upstream releases are the original version of the project and still include sources (such as YouTube Music) that were removed from this build.

To build it yourself, open the source of the release you need, run `cargo build --release --locked` in a Rust MSVC environment, and take `target\release\term-player.exe`.
