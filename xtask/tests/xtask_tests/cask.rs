//! OV3 D7: `xtask cask` renders `packaging/homebrew/wrapt.rb.in` exactly (golden file).
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use xtask::cask::{DEFAULT_BASE_URL, render, run};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn fixture(name: &str) -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/cask")
            .join(name),
    )
    .unwrap()
}

fn template() -> String {
    fs::read_to_string(root().join("packaging/homebrew/wrapt.rb.in")).unwrap()
}

#[test]
fn the_fixture_renders_exactly_the_golden_file() {
    let out = render(
        &template(),
        "1.2.3",
        &fixture("SHA256SUMS"),
        DEFAULT_BASE_URL,
    )
    .unwrap();
    assert_eq!(out, fixture("wrapt.rb.golden"));
}

#[test]
fn the_rendered_cask_has_what_d7_lists() {
    let out = render(
        &template(),
        "1.2.3",
        &fixture("SHA256SUMS"),
        DEFAULT_BASE_URL,
    )
    .unwrap();
    for needle in [
        r#"depends_on formula: "postgresql@17""#,
        r#"depends_on formula: "git""#,
        r#"depends_on formula: "tmux""#,
        r#"depends_on formula: "lima""#,
        r#"depends_on macos: ">= :sonoma""#,
        r#"app "Wrapt.app""#,
        "not signed",
        "on_arm do",
        "on_intel do",
    ] {
        assert!(out.contains(needle), "{needle}");
    }
    assert!(
        !out.contains('@') || !out.contains("@ARM"),
        "no placeholder is left"
    );
    assert!(!out.contains("@VERSION@") && !out.contains("_SHA256@") && !out.contains("_URL@"));
}

#[test]
fn a_missing_sha256_is_refused_naming_the_disk_image() {
    let sums = fixture("SHA256SUMS");
    let without_intel: String = sums
        .lines()
        .filter(|l| !l.contains("x86_64-apple-darwin.dmg"))
        .map(|l| format!("{l}\n"))
        .collect();
    let e = format!(
        "{:#}",
        render(&template(), "1.2.3", &without_intel, DEFAULT_BASE_URL).unwrap_err()
    );
    assert!(
        e.contains("wrapt-desktop-1.2.3-x86_64-apple-darwin.dmg"),
        "{e}"
    );
    let without_arm: String = sums
        .lines()
        .filter(|l| !l.contains("aarch64-apple-darwin.dmg"))
        .map(|l| format!("{l}\n"))
        .collect();
    let e = format!(
        "{:#}",
        render(&template(), "1.2.3", &without_arm, DEFAULT_BASE_URL).unwrap_err()
    );
    assert!(
        e.contains("wrapt-desktop-1.2.3-aarch64-apple-darwin.dmg"),
        "{e}"
    );
    let short = sums.replace(&"1".repeat(64), "abc");
    assert!(render(&template(), "1.2.3", &short, DEFAULT_BASE_URL).is_err());
    // Sums of another version do not count.
    assert!(render(&template(), "9.9.9", &sums, DEFAULT_BASE_URL).is_err());
}

#[test]
fn the_base_url_can_be_replaced_and_run_writes_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let sums = tmp.path().join("SHA256SUMS");
    fs::write(&sums, fixture("SHA256SUMS")).unwrap();
    let out = tmp.path().join("dist/wrapt.rb");
    let code = run(
        &root(),
        "1.2.3",
        &sums,
        &out,
        Some("https://mirror.example/v{version}/"),
    )
    .unwrap();
    assert_eq!(code, 0);
    let text = fs::read_to_string(&out).unwrap();
    assert!(
        text.contains(
            r#"url "https://mirror.example/v1.2.3/wrapt-desktop-1.2.3-aarch64-apple-darwin.dmg""#
        ),
        "{text}"
    );
}

#[test]
fn a_version_that_is_not_semver_is_refused() {
    assert!(
        render(
            &template(),
            "v1.2.3",
            &fixture("SHA256SUMS"),
            DEFAULT_BASE_URL
        )
        .is_err()
    );
}

#[test]
fn sums_with_only_the_old_tauri_default_names_are_refused() {
    let old = format!(
        "{}  Wrapt_1.2.3_aarch64.dmg\n{}  Wrapt_1.2.3_x64.dmg\n",
        "1".repeat(64),
        "2".repeat(64)
    );
    let e = format!(
        "{:#}",
        render(&template(), "1.2.3", &old, DEFAULT_BASE_URL).unwrap_err()
    );
    assert!(
        e.contains("wrapt-desktop-1.2.3-aarch64-apple-darwin.dmg"),
        "{e}"
    );
}
