//! wrapt-integrations-stripe integration tests: integrations_stripe. Each module is a former test binary.

#[allow(clippy::print_stderr, clippy::print_stdout)]
#[path = "../common/mod.rs"]
mod common;

mod api;
mod client;
mod connector;
mod contract;
mod fake;
mod fixtures;
mod limiter;
mod pagination;
mod source_default;
mod webhook;
