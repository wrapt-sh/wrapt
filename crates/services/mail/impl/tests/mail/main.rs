//! wrapt-mail integration tests: mail. Each module is a former test binary.

#[path = "../support/g3.rs"]
mod g3;
#[allow(clippy::unwrap_used)]
#[path = "../support/mod.rs"]
mod support;

mod config;
mod direct;
mod privacy;
mod purge;
mod reconfigure;
mod schema;
mod send_job;
mod service;
mod smtp;
mod templates;
mod timing;
