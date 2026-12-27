//! G5a driver supervision through the real sockets and a Node-free child driver.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::daemon::common as console_fixture;
use crate::fake;
#[path = "../g5a/supervisor.rs"]
mod supervisor;

// The child runs exactly this test in the current test executable. No extra binary target,
// compiler invocation, Python, Node or test dependency is required.
/// The libtest name of `fake_driver` below, for the supervisor tests that spawn it as the driver.
pub fn fake_driver_entry() -> String {
    fake::qualified(module_path!(), "fake_driver")
}

#[test]
fn fake_driver() {
    if std::env::var_os("WRAPT_DRIVER_NONCE").is_some() {
        fake::run();
    }
}
