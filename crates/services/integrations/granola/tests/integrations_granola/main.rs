//! wrapt-integrations-granola integration tests: integrations_granola. Each module is a former test binary.

#[allow(clippy::print_stdout)]
#[path = "../support/mod.rs"]
mod support;

mod client;
mod connect;
mod contract;
mod fake;
mod notes;
mod sync;
