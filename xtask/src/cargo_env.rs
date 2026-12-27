//! Keeps a nested `cargo` from inheriting the parent's cargo-set variables.
//!
//! `ring`'s build script declares `rerun-if-env-changed` on `CARGO_MANIFEST_DIR`
//! and `CARGO_PKG_*`. A cargo started from inside `cargo xtask` carries the
//! parent's values, so `ring` and everything above it rebuild, and the next
//! top-level cargo rebuilds them again.

use std::process::Command;

/// Variables cargo sets for the running package, besides the `CARGO_PKG_` family.
const SCRUBBED: &[&str] = &[
    "CARGO_MANIFEST_DIR",
    "CARGO_MANIFEST_PATH",
    "CARGO_CRATE_NAME",
    "CARGO_BIN_NAME",
    "CARGO_PRIMARY_PACKAGE",
    "OUT_DIR",
];

/// Removes the cargo-set package variables from `cmd`'s environment.
pub fn scrub(cmd: &mut Command) -> &mut Command {
    for name in SCRUBBED {
        cmd.env_remove(name);
    }
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("CARGO_PKG_") {
            cmd.env_remove(name);
        }
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn removed(cmd: &Command, name: &str) -> bool {
        cmd.get_envs()
            .any(|(k, v)| k == OsStr::new(name) && v.is_none())
    }

    #[test]
    fn scrub_removes_package_variables_set_on_the_command() {
        let mut cmd = Command::new("cargo");
        for name in SCRUBBED {
            cmd.env(name, "x");
        }
        scrub(&mut cmd);
        for name in SCRUBBED {
            assert!(removed(&cmd, name), "{name} must be removed");
        }
    }

    #[test]
    fn scrub_removes_cargo_pkg_variables_of_the_current_process() {
        // Cargo sets CARGO_PKG_NAME for every test process.
        assert!(std::env::var_os("CARGO_PKG_NAME").is_some());
        let mut cmd = Command::new("cargo");
        scrub(&mut cmd);
        assert!(removed(&cmd, "CARGO_PKG_NAME"));
    }

    #[test]
    fn scrub_keeps_unrelated_variables() {
        let mut cmd = Command::new("cargo");
        cmd.env("CARGO_INCREMENTAL", "0");
        scrub(&mut cmd);
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == OsStr::new("CARGO_INCREMENTAL") && v.is_some())
        );
    }
}
