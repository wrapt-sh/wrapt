//! Playback of stored recordings (CC3 plan D4, D5): the manifest with its grants, and the
//! captions and speaker timeline generated from the current transcript. The packaging job lives
//! with the other recording jobs in `recordings::package`.

pub mod clock;
mod manifest;
#[cfg(feature = "test-hooks")]
pub use manifest::hooks;
pub mod tracks;

pub(crate) use manifest::{captions, manifest, timeline};
