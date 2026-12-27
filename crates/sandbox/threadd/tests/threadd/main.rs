//! wrapt-threadd integration tests: threadd. Each module is a former test binary.

#[allow(clippy::expect_used, clippy::unwrap_used)]
#[allow(dead_code)]
#[path = "../agent/common.rs"]
mod common;
#[allow(clippy::expect_used, clippy::unwrap_used)]
#[allow(dead_code)]
#[path = "../g5a/fake.rs"]
mod fake;

mod cli;
mod compat;
mod daemon;
mod dial_out;
mod g4a;
mod g4b;
mod g4c;
mod g5a;
mod g5b;
mod g6;
mod git_status;
mod hooks;
mod ports;
mod recording;
mod relay_cli;
