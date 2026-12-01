//! Optional Windows hardware media paths. The driver is loaded at runtime.
pub mod decoder;

#[cfg(feature = "windows-capture")]
pub(crate) mod capture;
mod cuda;
pub mod encoder;
#[cfg(feature = "windows-capture")]
pub mod quality;
