//! wrapt-app integration tests: web. Each module is a former test binary.

// Without the plugins some helpers have no caller: their tests are not compiled.
#![cfg_attr(not(feature = "bundled-plugins"), allow(dead_code, unused_imports))]

#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

#[cfg(feature = "bundled-plugins")]
mod eb_signals;
#[cfg(feature = "bundled-plugins")]
mod flags_delivery;
#[cfg(feature = "bundled-plugins")]
mod web_api;
#[cfg(feature = "bundled-plugins")]
mod web_companies;
#[cfg(feature = "bundled-plugins")]
mod web_creation_sources;
#[cfg(feature = "bundled-plugins")]
mod web_directory;
#[cfg(feature = "bundled-plugins")]
mod web_goal_metrics;
mod web_headers_file;
#[cfg(feature = "bundled-plugins")]
mod web_identification;
#[cfg(feature = "bundled-plugins")]
mod web_rebuild;
#[cfg(feature = "bundled-plugins")]
mod web_reports;
#[cfg(feature = "bundled-plugins")]
mod web_signals;
mod web_static;
#[cfg(feature = "bundled-plugins")]
mod web_tracking_health;
