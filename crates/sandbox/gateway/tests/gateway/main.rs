//! wrapt-gateway integration tests: gateway. Each module is a former test binary.

#[allow(clippy::expect_used)]
#[path = "../common/mod.rs"]
mod common;

mod browser;
mod configuration;
mod connections;
#[path = "core.rs"]
mod core_tests;
mod end_to_end;
mod previews;
mod recordings;
mod topology;
mod tunnels;
