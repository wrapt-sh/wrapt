//! G6 start steps use local repositories, real relay sockets and the G5 fake process.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::fake;
#[path = "../g6/parser.rs"]
mod parser;
#[path = "../g6/steps.rs"]
mod steps;

/// The libtest name of `fake_driver` below, for the step tests that spawn it as the driver.
pub fn fake_driver_entry() -> String {
    fake::qualified(module_path!(), "fake_driver")
}

#[test]
fn fake_driver() {
    if std::env::var_os("WRAPT_DRIVER_NONCE").is_some() {
        fake::run();
    }
}
