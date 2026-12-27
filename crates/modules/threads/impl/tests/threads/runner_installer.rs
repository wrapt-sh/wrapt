//! OV4b T9: the Linux installer's runner mode, checked offline by its shell test (fake binaries
//! on `PATH`; no network, no root).

use std::process::Command;

#[test]
fn installer_offline_shell_tests_pass() {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/runner/test-wrapt-install.sh"
    );
    // No bash on this host: nothing to run (CI always has bash).
    let Ok(output) = Command::new("bash").arg(script).output() else {
        return;
    };
    assert!(
        output.status.success(),
        "test-wrapt-install.sh failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
