//! The Campaigns module through the assembled HTTP app (CM1 group B3): the adapter mounts the
//! routes, the settings, events, jobs, search and privacy entry, and browser sessions exercise the
//! REST API with every JSON answer checked against the generated OpenAPI document. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod agents;
mod analytics_off;
mod attendees;
mod client;
mod errors;
mod journey;
mod measured;
mod measurement;
mod registration;
mod search;
mod seed;
mod tasks_index;
