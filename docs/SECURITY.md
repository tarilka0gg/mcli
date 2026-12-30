# Your logins, and how to check a download

## Account data

Every login is a file in the app data folder (`music --cache-info` shows where), written with owner-only permissions (`0600`); mcli refuses to read it if other users can. Treat them like passwords. Signing out in mcli deletes them.

- **SoundCloud:** you paste the `oauth_token` cookie yourself (`Shift+L`), kept in `sc-session`. To revoke it, log out of soundcloud.com in the browser.
- **YouTube Music:** if you choose a browser at *Sign in*, mcli reads the YouTube cookies, and no others, from that browser's profile each time it needs them. It works on a private copy that is deleted at once, and keeps only which profile to read. Nothing is opened before you choose. Cookies you paste yourself are kept in `youtube-session`.
- **Spotify:** a sign-in in your browser, kept in `spotify-session`.

## How to verify a file

Download the file and `SHA256SUMS` from the same release page, then in that folder:

```sh
sha256sum --ignore-missing -c SHA256SUMS
```

The `.tar.xz` archives have a `.sha256` file of their own: `sha256sum -c music-*.tar.xz.sha256`.

To build it yourself: `cargo build --release --locked`, then take `target/release/term-player`.
