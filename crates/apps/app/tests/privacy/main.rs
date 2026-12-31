//! wrapt-app integration tests: privacy. Each module is a former test binary.

// Without the plugins some helpers have no caller: their tests are not compiled.
#![cfg_attr(not(feature = "bundled-plugins"), allow(dead_code, unused_imports))]

#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod identity_sweep;
#[cfg(feature = "bundled-plugins")]
mod privacy_ab;
mod privacy_api;
#[cfg(feature = "bundled-plugins")]
mod privacy_crm;
#[cfg(feature = "bundled-plugins")]
mod privacy_directory;
#[cfg(feature = "bundled-plugins")]
mod privacy_e2e;
#[cfg(feature = "bundled-plugins")]
mod privacy_meetings;
mod privacy_platform;
mod privacy_registry;
#[cfg(feature = "bundled-plugins")]
mod privacy_restore;
mod privacy_sweep;
