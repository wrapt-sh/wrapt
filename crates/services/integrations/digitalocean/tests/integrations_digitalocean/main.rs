//! wrapt-integrations-digitalocean integration tests: one binary, a module per file.

#[allow(clippy::needless_pass_by_value, clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod api;
mod cloud;
mod connect;
mod fake;
mod oauth;
mod refresh;
