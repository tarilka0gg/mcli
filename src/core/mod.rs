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
pub mod types;
pub mod yt;

// The legacy Android ARM target has no native 64-bit atomics in std.
#[cfg(all(target_os = "android", not(target_has_atomic = "64")))]
pub(crate) use portable_atomic::AtomicU64;
#[cfg(target_has_atomic = "64")]
pub(crate) use std::sync::atomic::AtomicU64;
