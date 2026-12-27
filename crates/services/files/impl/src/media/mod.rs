//! Media packaging and delivery for the `media` purpose (CC3 plan D1–D3): the ffmpeg toolchain
//! seam, the packaging profile, verification, the grant tokens and the app-served origin.

// Durations, sizes and rates arrive from ffprobe as decimal text and leave as milliseconds,
// pixels and bits: the conversions are between small, non-negative values by construction.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "ffprobe numbers are small and non-negative"
)]

pub mod grant;
pub mod origin_path;
pub mod peaks;
pub mod pipeline;
pub mod playlist;
pub mod profile;
pub mod thumbs;
pub mod toolchain;
pub mod verify;

#[cfg(feature = "testing")]
pub mod fake;

pub use toolchain::{
    DockerToolchain, MediaToolchain, NoToolchain, ProcessToolchain, Tool, ToolOutput,
    ToolchainError,
};
