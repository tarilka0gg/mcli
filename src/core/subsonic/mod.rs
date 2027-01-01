//! The user's own music server: Navidrome, gonic, Airsonic and the others that
//! speak the Subsonic API, with what OpenSubsonic adds to it.

pub mod api;
pub mod login;
pub mod model;
#[cfg(test)]
pub(crate) mod tests;
pub mod worker;
