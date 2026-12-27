//! `xtask licence-map`: every package carries the one licence, and published ones its texts.

#![allow(clippy::expect_used)]

use std::fs;
use std::path::Path;

use xtask::licence_map::check;

const APACHE: &str = "Apache-2.0";

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

fn apache_text() -> &'static str {
    "Apache License\nVersion 2.0, January 2004\n"
}

/// A tree that passes: a crate through the workspace, an SDK package, REUSE and texts.
fn clean() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let r = dir.path();
    write(r, "LICENSE", apache_text());
    write(r, "LICENSES/Apache-2.0.txt", "text");
    write(
        r,
        "REUSE.toml",
        "version = 1\n[[annotations]]\npath = \"**\"\nSPDX-License-Identifier = \"Apache-2.0\"\n",
    );
    write(
        r,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/a\"]\n[workspace.package]\nlicense = \"Apache-2.0\"\n",
    );
    write(
        r,
        "crates/a/Cargo.toml",
        "[package]\nname = \"a\"\nlicense.workspace = true\n",
    );
    write(r, "package.json", &format!("{{\"license\":\"{APACHE}\"}}"));
    write(
        r,
        "sdks/x/package.json",
        &format!("{{\"license\":\"{APACHE}\"}}"),
    );
    write(r, "sdks/x/LICENSE", apache_text());
    write(r, "sdks/x/NOTICE", "Notice\n");
    dir
}

fn errors(dir: &tempfile::TempDir) -> Vec<String> {
    check(dir.path()).expect("check runs").errors
}

fn assert_one(dir: &tempfile::TempDir, needle: &str) {
    let e = errors(dir);
    assert!(
        e.iter().any(|m| m.contains(needle)),
        "no error contains {needle:?}: {e:?}"
    );
}

#[test]
fn clean_tree_passes() {
    assert_eq!(errors(&clean()), Vec::<String>::new());
}

#[test]
fn missing_crate_license_is_an_error() {
    let d = clean();
    write(d.path(), "crates/b/Cargo.toml", "[package]\nname = \"b\"\n");
    assert_one(&d, "crates/b/Cargo.toml");
}

#[test]
fn wrong_crate_license_is_an_error() {
    let d = clean();
    write(
        d.path(),
        "crates/b/Cargo.toml",
        "[package]\nname = \"b\"\nlicense = \"MIT\"\n",
    );
    assert_one(&d, "crates/b/Cargo.toml");
}

#[test]
fn the_old_licence_is_an_error() {
    let d = clean();
    write(
        d.path(),
        "sdks/x/Cargo.toml",
        "[package]\nname = \"x\"\nlicense = \"FSL-1.1-ALv2\"\n",
    );
    assert_one(&d, "sdks/x/Cargo.toml");
}

#[test]
fn an_explicit_licence_passes() {
    let d = clean();
    write(
        d.path(),
        "sdks/x/Cargo.toml",
        "[package]\nname = \"x\"\nlicense = \"Apache-2.0\"\n",
    );
    assert_eq!(errors(&d), Vec::<String>::new());
}

#[test]
fn package_json_missing_or_wrong_license_is_an_error() {
    let d = clean();
    write(d.path(), "apps/web/package.json", "{\"name\":\"web\"}");
    assert_one(&d, "apps/web/package.json");
    write(d.path(), "apps/web/package.json", "{\"license\":\"MIT\"}");
    assert_one(&d, "apps/web/package.json");
}

#[test]
fn unlicensed_plugin_json_is_an_error() {
    let d = clean();
    write(
        d.path(),
        "sdks/agent-plugin/.claude-plugin/plugin.json",
        "{\"license\":\"UNLICENSED\"}",
    );
    write(d.path(), "sdks/agent-plugin/LICENSE", apache_text());
    write(d.path(), "sdks/agent-plugin/NOTICE", "n");
    assert_one(&d, "plugin.json");
}

#[test]
fn published_dir_without_license_or_notice_is_an_error() {
    let d = clean();
    fs::remove_file(d.path().join("sdks/x/NOTICE")).expect("rm");
    assert_one(&d, "sdks/x/NOTICE");
    fs::remove_file(d.path().join("sdks/x/LICENSE")).expect("rm");
    assert_one(&d, "sdks/x/LICENSE");
}

#[test]
fn published_license_without_apache_text_is_an_error() {
    let d = clean();
    write(d.path(), "sdks/x/LICENSE", "something else");
    assert_one(&d, "sdks/x/LICENSE");
}

#[test]
fn go_mod_dir_needs_license_and_notice() {
    let d = clean();
    write(d.path(), "sdks/g/go.mod", "module g.example/g\n");
    assert_one(&d, "sdks/g/LICENSE");
    assert_one(&d, "sdks/g/NOTICE");
}

#[test]
fn missing_licenses_file_is_an_error() {
    let d = clean();
    fs::remove_file(d.path().join("LICENSES/Apache-2.0.txt")).expect("rm");
    assert_one(&d, "LICENSES/Apache-2.0.txt");
}

#[test]
fn reuse_spdx_ids_need_a_licenses_file() {
    let d = clean();
    write(
        d.path(),
        "REUSE.toml",
        "version = 1\n[[annotations]]\npath = [\"**\"]\nSPDX-License-Identifier = \"Apache-2.0\"\n[[annotations]]\npath = \"v/**\"\nSPDX-License-Identifier = \"MIT\"\n",
    );
    assert_one(&d, "LICENSES/MIT.txt");
}

#[test]
fn reuse_without_catch_all_or_missing_is_an_error() {
    let d = clean();
    write(
        d.path(),
        "REUSE.toml",
        "version = 1\n[[annotations]]\npath = \"src/**\"\nSPDX-License-Identifier = \"Apache-2.0\"\n",
    );
    assert_one(&d, "REUSE.toml");
    fs::remove_file(d.path().join("REUSE.toml")).expect("rm");
    assert_one(&d, "REUSE.toml");
}

#[test]
fn root_license_must_be_apache() {
    let d = clean();
    write(d.path(), "LICENSE", "other");
    assert_one(&d, "LICENSE");
}

#[test]
fn excluded_dirs_are_ignored() {
    let d = clean();
    for dir in [
        "node_modules/p",
        "target/p",
        ".git/p",
        "xtask/tests/fixtures/p",
    ] {
        write(
            d.path(),
            &format!("{dir}/Cargo.toml"),
            "[package]\nname=\"z\"\n",
        );
        write(d.path(), &format!("{dir}/package.json"), "{}");
        write(d.path(), &format!("{dir}/go.mod"), "module z\n");
    }
    assert_eq!(errors(&d), Vec::<String>::new());
}

#[test]
fn real_repository_passes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root");
    let report = check(root).expect("check runs");
    assert_eq!(report.errors, Vec::<String>::new());
}

#[test]
fn a_published_crate_needs_license_and_notice() {
    let d = clean();
    write(
        d.path(),
        "sdks/rs/Cargo.toml",
        "[package]\nname = \"rs\"\nlicense = \"Apache-2.0\"\n",
    );
    assert_one(&d, "sdks/rs/LICENSE");
    assert_one(&d, "sdks/rs/NOTICE");
}

#[test]
fn an_unpublished_go_module_needs_no_licence_files() {
    let d = clean();
    write(d.path(), "crates/g/go.mod", "module g.example/g\n");
    assert_eq!(errors(&d), Vec::<String>::new());
}
