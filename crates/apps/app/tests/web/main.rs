//! wrapt-app integration tests: web. Each module is a former test binary.

#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod eb_signals;
mod flags_delivery;
mod web_api;
mod web_companies;
mod web_creation_sources;
mod web_directory;
mod web_goal_metrics;
mod web_headers_file;
mod web_identification;
mod web_rebuild;
mod web_reports;
mod web_signals;
mod web_static;
mod web_tracking_health;
