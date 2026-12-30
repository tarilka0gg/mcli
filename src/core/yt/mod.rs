//! YouTube Music: the songs SoundCloud does not let mcli play, and a tab of
//! its own for who signs in to it.

pub mod api;
#[cfg(not(target_os = "android"))]
pub mod browsers;
pub mod elsewhere;
pub mod login;
pub mod matching;
pub mod model;
pub mod streams;
#[cfg(test)]
mod tests;
pub mod worker;
