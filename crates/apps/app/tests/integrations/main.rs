//! wrapt-app integration tests: integrations. Each module is a former test binary.

// Without the plugins some helpers have no caller: their tests are not compiled.
#![cfg_attr(not(feature = "bundled-plugins"), allow(dead_code, unused_imports))]

#[cfg(feature = "bundled-plugins")]
#[allow(clippy::too_many_lines)]
#[path = "../support/meetings_world.rs"]
mod meetings_world;
#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod integrations_api;
mod integrations_digitalocean;
mod integrations_github_user;
#[cfg(feature = "bundled-plugins")]
mod integrations_google;
#[cfg(feature = "bundled-plugins")]
mod integrations_granola;
mod integrations_ingress;
mod integrations_local_key;
mod integrations_recovery;
mod integrations_sync;
#[cfg(feature = "bundled-plugins")]
mod integrations_zoom;
mod mail;
mod mail_settings;
#[cfg(feature = "bundled-plugins")]
mod meetings_calendar;
#[cfg(feature = "bundled-plugins")]
mod meetings_crm;
#[cfg(feature = "bundled-plugins")]
mod meetings_import;
#[cfg(feature = "bundled-plugins")]
mod meetings_media;
#[cfg(feature = "bundled-plugins")]
mod meetings_recordings;
#[cfg(feature = "bundled-plugins")]
mod search_meetings;
#[cfg(feature = "bundled-plugins")]
mod seed_meetings;
