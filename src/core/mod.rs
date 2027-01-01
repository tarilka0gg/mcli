pub mod art;
pub mod autosave;
pub mod audio;
pub mod bars;
pub mod diagnostics;
pub mod discord_rpc;
pub mod fft;
pub mod library;
pub mod lyrics;
pub mod lyrics_online;
pub mod marks;
pub mod media_controls;
pub mod queue;
pub mod sc;
pub mod secret_file;
pub mod spotify;
pub mod stream;
pub mod subsonic;
pub mod types;
pub mod yt;

// The legacy Android ARM target has no native 64-bit atomics in std.
#[cfg(all(target_os = "android", not(target_has_atomic = "64")))]
pub(crate) use portable_atomic::AtomicU64;
#[cfg(target_has_atomic = "64")]
pub(crate) use std::sync::atomic::AtomicU64;

/// For a name nobody else has: neither another player, nor the version this
/// process was before an update (see hot.rs), which had the same number.
pub fn unique() -> String {
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicU32, Ordering};
    static START: LazyLock<u32> = LazyLock::new(rand::random);
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{}-{:x}-{next}", std::process::id(), *START)
}
