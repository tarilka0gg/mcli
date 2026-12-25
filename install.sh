#!/usr/bin/env sh
# music-cli installer for Linux and macOS
# Usage: curl -fsSL https://raw.githubusercontent.com/noobsera13-hash/music-cli/main/install.sh | sh -s -- [--name NAME]

set -eu

repo="${OWNER:-noobsera13-hash}/${REPO:-music-cli}"
ref="${REF:-main}"
bin_dir="${BIN_DIR:-$HOME/.local/bin}"
name=music
explicit_name=false
uninstall=false
purge=false

die() { printf '%s\n' "$*" >&2; exit 1; }

while [ "$#" -gt 0 ]; do
    case "$1" in
        --name)
            [ "$#" -ge 2 ] || die "Usage: --name NAME"
            name=$2
            explicit_name=true
            shift
            ;;
        --uninstall) uninstall=true ;;
        --purge-data) purge=true ;;
        *) die "Unknown option: $1" ;;
    esac
    shift
done
case "$name" in
    ''|[-_]*|*[!a-zA-Z0-9_-]*) die "Invalid command name: $name" ;;
esac
case "$bin_dir" in
    /*) ;;
    *) bin_dir="$PWD/$bin_dir" ;;
esac
if "$purge" && ! "$uninstall"; then die "--purge-data requires --uninstall."; fi

hash_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum < "$1"
    else
        shasum -a 256 < "$1"
    fi | awk '{ print tolower($1) }'
}

owned() {
    [ -f "$1" ] && [ ! -L "$1" ] || return 1
    digest=$(hash_file "$1")
    [ -n "$digest" ] || return 1
    # Pre-marker release assets, including installations made by the old script.
    case "$digest" in
        57c9eb06373f36bf01082a86923f261f2f24c53922624c3979bb284de65e30eb|\
        fa9d961821bd36e2dc79921c2a734cf1560ff9bfa5c490b53ea6c7c44831e1c2|\
        3b0a268dff97ce2770097dc970be7e615e0f298112f9cf0f7eaf4e1df1097c53|\
        e56bc802853793d6b330e134a1dd8f1a77b5c43554474dba687ad77699e45a8f) return 0 ;;
    esac
    [ -f "$1.music-cli.sha256" ] && [ ! -L "$1.music-cli.sha256" ] &&
        grep -Fxq "$digest" "$1.music-cli.sha256"
}

conflict() {
    target="$bin_dir/$1"
    if { [ -e "$target" ] || [ -L "$target" ]; } && ! owned "$target"; then
        return 0
    fi
    resolved=$(command -v "$1" || :)
    [ -n "$resolved" ] && [ "$resolved" != "$target" ]
}

purge_data() {
    case "${XDG_CONFIG_HOME:-}" in
        /*) data_dir="$XDG_CONFIG_HOME/term-player" ;;
        *) data_dir="$HOME/.config/term-player" ;;
    esac
    [ ! -L "$data_dir" ] || die "Data directory is a link: $data_dir"
    for managed_dir in lyrics_cache bin sc-cache soloist; do
        [ ! -L "$data_dir/$managed_dir" ] ||
            die "Managed directory is a link: $data_dir/$managed_dir"
    done
    # Soloist, its key and its Spotify login
    rm -rf -- "$data_dir/soloist"
    rm -f -- "$data_dir/config.json" "$data_dir/config.lock" "$data_dir/library_cache.json" \
        "$data_dir/ytm-session" "$data_dir/ym-session" "$data_dir/sc-session" \
        "$data_dir/spotify-session" "$data_dir/spotify-session.lock" "$data_dir/spotify.log" \
        "$data_dir/playlists.json" "$data_dir/imported-playlists.json" \
        "$data_dir/playlists.lock" "$data_dir/imported-playlists.lock" "$data_dir/bin/yt-dlp"
    for lyric in "$data_dir"/lyrics_cache/*.json; do
        id=${lyric##*/}
        id=${id%.json}
        case "$id" in ''|*[!0-9a-fA-F]*) continue ;; esac
        [ "${#id}" -ne 16 ] || rm -f -- "$lyric"
    done
    for cached in "$data_dir"/sc-cache/*; do
        if [ -f "$cached" ] || [ -L "$cached" ]; then rm -f -- "$cached"; fi
    done
    rmdir -- "$data_dir/lyrics_cache" "$data_dir/bin" "$data_dir/sc-cache" "$data_dir" 2>/dev/null || :
    printf 'Purged settings, caches, sessions, imported playlists and helper. Library and downloads remain in place.\n'
}

command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1 ||
    die "sha256sum or shasum is required."
if "$uninstall"; then
    target="$bin_dir/$name"
    if [ -e "$target" ] || [ -L "$target" ]; then
        owned "$target" || die "Cannot verify ownership of $target. Choose the installed name with --name."
        rm -f -- "$target" "$target.music-cli.sha256"
        printf 'Removed %s\n' "$target"
    else
        printf 'No installation at %s\n' "$target"
    fi
    if "$purge"; then purge_data; fi
    exit 0
fi

if conflict "$name"; then
    printf 'Command %s already belongs to another installation, alias or function.\n' "$name" >&2
    if "$explicit_name"; then die "Choose a free name with --name (for example music-cli)."; fi
    name=music-cli
    if conflict "$name"; then die "music-cli is taken too. Choose a free name with --name NAME."; fi
    printf 'Installing as %s.\n' "$name"
fi

os=$(uname -s)
arch=$(uname -m)
case "$os:$arch" in
    Linux:x86_64|Linux:amd64) asset=music-linux-x86_64 ;;
    Linux:aarch64|Linux:arm64) asset=music-linux-aarch64 ;;
    Darwin:arm64) asset=music-macos-arm64 ;;
    Darwin:x86_64) asset=music-macos-x86_64 ;;
    Linux:*) die "No prebuilt binary for this architecture. A manual source build needs Rust, ALSA development packages and may use several GB." ;;
    Darwin:*) die "Unsupported macOS architecture: $arch." ;;
    *) die "Unsupported OS: $os. On Windows use install.ps1." ;;
esac

if command -v curl >/dev/null 2>&1; then
    fetch() { curl -fsSL "$1" -o "$2"; }
elif command -v wget >/dev/null 2>&1; then
    fetch() { wget -qO "$2" "$1"; }
else
    die "curl or wget is required."
fi

mkdir -p "$bin_dir"
stage=$(mktemp -d "$bin_dir/.music-cli.XXXXXXXX")
src_tmp=
cleanup() {
    if [ -n "$src_tmp" ]; then rm -rf -- "$src_tmp"; fi
    rm -f -- "$stage"/release.json "$stage"/player "$stage"/sums "$stage"/owner "$stage"/launch
    rmdir -- "$stage"
}
trap cleanup 0
trap 'exit 1' HUP INT TERM
has_release_json=0
if fetch "https://api.github.com/repos/$repo/releases/latest" "$stage/release.json"; then
    has_release_json=1
    tag=$(sed -n 's/^[[:space:]]*"tag_name"[[:space:]]*:[[:space:]]*"\([a-zA-Z0-9._-]*\)".*/\1/p' "$stage/release.json")
else
    # Fallback to web redirect when GitHub API rate-limits shared VPN/NAT IPs.
    latest_url=""
    if command -v curl >/dev/null 2>&1; then
        latest_url=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest" 2>/dev/null || :)
    elif command -v wget >/dev/null 2>&1; then
        latest_url=$(wget --max-redirect=5 --spider -S "https://github.com/$repo/releases/latest" 2>&1 | awk '/^  Location: / { loc=$2 } END { gsub(/\r/, "", loc); print loc }')
    fi
    case "$latest_url" in
        */releases/tag/*) tag=${latest_url##*/releases/tag/} ;;
        *) die "Could not read the latest release metadata." ;;
    esac
fi
case "$tag" in ''|.|..|*[!a-zA-Z0-9._-]*) die "Invalid release tag." ;; esac
release="https://github.com/$repo/releases/download/$tag"
release_has_asset() {
    [ "$has_release_json" -eq 1 ] || return 1
    awk -F '"' -v asset="$1" '$2 == "name" && $4 == asset { found = 1 } END { exit !found }' "$stage/release.json"
}

if [ "$os" = Darwin ] && [ "$has_release_json" -eq 1 ] && ! release_has_asset "$asset"; then
    printf '%s has no %s. Building from source (%s).\n' "$tag" "$asset" "$ref"
    src_tmp=$(mktemp -d "${TMPDIR:-/tmp}/music-cli.XXXXXXXX")
    fetch "https://codeload.github.com/$repo/tar.gz/$ref" "$src_tmp/source.tar.gz" ||
        die "Could not download the source archive."
    tar -xzf "$src_tmp/source.tar.gz" -C "$src_tmp" --strip-components 1 ||
        die "Could not extract the source archive."
    [ -f "$src_tmp/scripts/build-macos.sh" ] || die "The source ref does not contain scripts/build-macos.sh."
    BIN_DIR="$bin_dir" sh "$src_tmp/scripts/build-macos.sh" --name "$name"
    exit 0
fi

if ! fetch "$release/$asset" "$stage/player"; then
    if [ "$os" = Linux ]; then
        die "No usable $asset in $tag. A manual source build needs Rust, ALSA development packages and may use several GB."
    fi
    die "Could not download $asset from $tag."
fi

actual=$(hash_file "$stage/player")
[ "${#actual}" -eq 64 ] || die "Could not compute the release SHA-256."
if [ "$os" = Darwin ] || [ "$has_release_json" -eq 0 ] || release_has_asset SHA256SUMS; then
    if fetch "$release/SHA256SUMS" "$stage/sums"; then
        expected=$(awk -v asset="$asset" '{ file=$2; sub(/\r$/, "", file); sub(/^\*/, "", file); sub(/^\.\//, "", file); if (file == asset) print tolower($1) }' "$stage/sums")
        [ -n "$expected" ] && [ "$actual" = "$expected" ] ||
            die "SHA-256 mismatch or missing/duplicate checksum for $asset."
    elif [ "$os" = Darwin ] || [ "$has_release_json" -eq 1 ]; then
        die "Could not download SHA256SUMS."
    else
        printf '%s has no SHA256SUMS asset.\n' "$tag" >&2
    fi
else
    printf '%s has no SHA256SUMS asset.\n' "$tag" >&2
fi

chmod 755 "$stage/player"
verify_launch() {
    if [ "$os" = Darwin ]; then
        version=$(perl -e 'alarm 10; exec @ARGV or die $!' -- "$1" --version </dev/null) || return 1
    else
        command -v timeout >/dev/null || die "timeout is required to test the release binary."
        case "$tag" in
            v0.2.0|v0.2.1|v0.3.0|v0.3.1)
                # Old builds interpret --version as a path. Run without a controlling
                # TTY so the expected Rust startup error is captured without a TUI.
                command -v setsid >/dev/null || die "setsid is required to test the legacy release."
                setsid --wait timeout --kill-after=2s 10s "$1" --version </dev/null > "$stage/launch" 2>&1 && return 0
                grep -q '^Error: ' "$stage/launch"
                return
                ;;
        esac
        version=$(timeout --kill-after=2s 10s "$1" --version </dev/null) || return 1
    fi
    case "$version" in 'music-cli '*) return 0 ;; *) return 1 ;; esac
}

if ! verify_launch "$stage/player"; then
    if [ "$os" = Linux ]; then
        die "The release binary could not launch. Check that the ALSA runtime and a compatible glibc are installed."
    fi
    die "The release binary could not launch on this Mac."
fi
target="$bin_dir/$name"
# Recheck after network I/O in case the command appeared while downloading.
if conflict "$name"; then die "Command $name became occupied. Choose another name with --name."; fi
[ ! -L "$target.music-cli.sha256" ] || die "Installation metadata path is a link."
[ ! -e "$target.music-cli.sha256" ] || [ -f "$target.music-cli.sha256" ] ||
    die "Installation metadata path is occupied: $target.music-cli.sha256"
printf '%s\n' "$actual" > "$stage/owner"
if owned "$target"; then hash_file "$target" >> "$stage/owner"; fi
mv -f -- "$stage/owner" "$target.music-cli.sha256"
mv -f -- "$stage/player" "$target"
verify_launch "$target" || die "Installed file could not launch: $target"

printf 'Installed %s at %s\n' "$tag" "$target"
if [ "$(command -v "$name" || :)" = "$target" ]; then
    printf 'Run: %s\n' "$name"
else
    printf 'Run now: "%s"\n' "$target"
    printf 'Add %s to PATH in your shell.\n' "$bin_dir"
    printf 'Then run: %s\n' "$name"
fi
