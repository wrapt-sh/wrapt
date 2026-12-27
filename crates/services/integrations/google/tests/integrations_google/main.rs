//! wrapt-integrations-google integration tests: integrations_google. Each module is a former test binary.

#[allow(clippy::needless_pass_by_value, clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod calendar;
mod channel;
mod connect;
mod drive;
mod fake;
mod mail;
mod meet;
mod minimize;
mod oauth;
mod poll;
mod refresh;
mod sync;
mod webhook;
