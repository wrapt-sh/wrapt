//! wrapt-app integration tests: privacy. Each module is a former test binary.

#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod identity_sweep;
mod privacy_ab;
mod privacy_api;
mod privacy_crm;
mod privacy_directory;
mod privacy_e2e;
mod privacy_meetings;
mod privacy_platform;
mod privacy_registry;
mod privacy_restore;
mod privacy_sweep;
