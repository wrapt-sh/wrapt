//! wrapt-app integration tests: integrations. Each module is a former test binary.

#[allow(clippy::too_many_lines)]
#[path = "../support/meetings_world.rs"]
mod meetings_world;
#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod integrations_api;
mod integrations_digitalocean;
mod integrations_github_user;
mod integrations_google;
mod integrations_granola;
mod integrations_ingress;
mod integrations_local_key;
mod integrations_recovery;
mod integrations_sync;
mod integrations_zoom;
mod mail;
mod mail_settings;
mod meetings_calendar;
mod meetings_crm;
mod meetings_import;
mod meetings_media;
mod meetings_recordings;
mod search_meetings;
mod seed_meetings;
