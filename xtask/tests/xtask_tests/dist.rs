//! OS3a: `xtask dist`, `dist-check` and `release-gate` over a fixture repository.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};
use tempfile::TempDir;
use xtask::dist::{DistArgs, GateInput, assemble, check, release_gate};

const TARGET: &str = "x86_64-unknown-linux-gnu";
const VERSION: &str = "1.2.3";

const KINDS: &[(&str, &str)] = &[
    ("wrapt-server", "crates/apps/server"),
    ("wrapt-worker", "crates/apps/worker"),
    ("wrapt-collect", "crates/apps/collect"),
    ("wrapt", "crates/apps/cli"),
    ("wrapt-sandbox", "crates/sandbox/sandbox"),
    ("wrapt-threadd", "crates/sandbox/threadd"),
];

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

struct Fx {
    dir: TempDir,
}

impl Fx {
    fn new(selfhost: bool) -> Fx {
        let dir = TempDir::new().expect("tempdir");
        let r = dir.path();
        write(&r.join("LICENSE"), "licence text\n");
        write(&r.join("NOTICE"), "notice text\n");
        let mut arts = Vec::new();
        for (id, d) in KINDS {
            arts.push(format!(
                r#"{{"id":"{id}","output":"{d}/THIRD_PARTY_NOTICES.md"}}"#
            ));
            write(
                &r.join(d).join("THIRD_PARTY_NOTICES.md"),
                &format!("notices of {id}\n"),
            );
        }
        arts.push(r#"{"id":"web","output":"apps/web/THIRD_PARTY_NOTICES.md"}"#.into());
        arts.push(
            r#"{"id":"toolchain","output":"packaging/toolchain/THIRD_PARTY_NOTICES.md"}"#.into(),
        );
        write(
            &r.join("packaging/toolchain/THIRD_PARTY_NOTICES.md"),
            "notices of toolchain\n",
        );
        write(
            &r.join("dev/licences/notices.json"),
            &format!(r#"{{"artifacts":[{}]}}"#, arts.join(",")),
        );
        write(
            &r.join("config/default.toml"),
            "[server]\nlisten = \"x\"\n\n[release]\nversion = \"dev\"\nmin_client_version = \"0\"\n\n[environment]\ndata_mode = \"real\"\n",
        );
        write(
            &r.join("config/collect/default.toml"),
            "[collect]\nlisten = \"y\"\n",
        );
        for s in ["analytics-web", "flags-web"] {
            write(&r.join(format!("sdks/{s}/dist/a.js")), "js\n");
            write(
                &r.join(format!("sdks/{s}/THIRD_PARTY_NOTICES.md")),
                &format!("notices of {s}\n"),
            );
        }
        write(&r.join("fake-web/index.html"), "<html></html>\n");
        write(&r.join("fake-bin"), "#!/bin/sh\necho hi\n");
        // The output of `host-toolchain --with-deps`, reduced to what `dist toolchain` requires.
        let tc = r.join("fake-toolchain");
        for exe in ["bin/wrapt", "node/bin/node"] {
            write(&tc.join(exe), "#!/bin/sh\necho hi\n");
            fs::set_permissions(tc.join(exe), fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        write(&tc.join("VERSION"), "0.1.0+abc\n");
        write(&tc.join("agents/package.json"), "{}\n");
        write(&tc.join("agents/package-lock.json"), "{}\n");
        write(
            &tc.join("node/lib/node_modules/npm/bin/npm-cli.js"),
            "// npm\n",
        );
        fs::set_permissions(
            tc.join("node/lib/node_modules/npm/bin/npm-cli.js"),
            fs::Permissions::from_mode(0o755),
        )
        .expect("chmod");
        std::os::unix::fs::symlink(
            "../lib/node_modules/npm/bin/npm-cli.js",
            tc.join("node/bin/npm"),
        )
        .expect("symlink");
        if selfhost {
            write(&r.join("compose.selfhost.yaml"), "services: {}\n");
        }
        Fx { dir }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn args(&self, binary: &str) -> DistArgs {
        DistArgs {
            binary: binary.into(),
            bin_path: self.root().join("fake-bin"),
            target: TARGET.into(),
            version: VERSION.into(),
            out: self.root().join("out"),
            web_dir: Some(self.root().join("fake-web")),
            root: self.root().to_path_buf(),
        }
    }

    fn build(&self, binary: &str) -> PathBuf {
        assemble(&self.args(binary)).expect("assemble")
    }
}

fn top(binary: &str) -> String {
    format!("{binary}-{VERSION}-{TARGET}")
}

fn list(archive: &Path) -> Vec<String> {
    let o = Command::new("tar")
        .arg("-tzf")
        .arg(archive)
        .output()
        .expect("tar");
    assert!(o.status.success());
    let mut v: Vec<String> = String::from_utf8(o.stdout)
        .expect("utf8")
        .lines()
        .map(|l| l.trim_end_matches('/').to_string())
        .collect();
    v.sort();
    v
}

/// Files only (no directory entries), relative to the top directory.
fn files(archive: &Path, binary: &str) -> Vec<String> {
    let t = format!("{}/", top(binary));
    let extracted = TempDir::new().expect("tmp");
    untar(archive, extracted.path());
    let base = extracted.path().join(top(binary));
    let mut out = Vec::new();
    walk(&base, &base, &mut out);
    for l in list(archive) {
        assert!(
            l == top(binary) || l.starts_with(&t),
            "entry outside the top directory: {l}"
        );
    }
    out.sort();
    out
}

fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
    for e in fs::read_dir(dir).expect("dir") {
        let p = e.expect("entry").path();
        if p.is_dir() {
            walk(base, &p, out);
        } else {
            out.push(
                p.strip_prefix(base)
                    .expect("prefix")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
}

fn untar(archive: &Path, into: &Path) {
    let s = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(into)
        .status()
        .expect("tar");
    assert!(s.success());
}

fn sha_of(path: &Path) -> String {
    let mut h = Sha256::new();
    h.update(fs::read(path).expect("read"));
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn sha_path(archive: &Path) -> PathBuf {
    let mut s = archive.as_os_str().to_os_string();
    s.push(".sha256");
    PathBuf::from(s)
}

/// Extract, let `mutate` change the top directory, repack and rewrite the checksum.
fn repack(archive: &Path, binary: &str, mutate: impl FnOnce(&Path)) {
    let tmp = TempDir::new().expect("tmp");
    untar(archive, tmp.path());
    mutate(&tmp.path().join(top(binary)));
    let s = Command::new("tar")
        .arg("-czf")
        .arg(archive)
        .arg("-C")
        .arg(tmp.path())
        .arg(top(binary))
        .status()
        .expect("tar");
    assert!(s.success());
    let name = archive.file_name().expect("name").to_string_lossy();
    fs::write(sha_path(archive), format!("{}  {name}\n", sha_of(archive))).expect("sha");
}

fn err_text(r: anyhow::Result<impl std::fmt::Debug>) -> String {
    format!("{:#}", r.expect_err("expected an error"))
}

// ---- T1 ----

#[test]
fn wp_archive_has_exactly_the_four_files() {
    let fx = Fx::new(true);
    let a = fx.build("wrapt");
    assert_eq!(
        a.file_name().expect("n").to_string_lossy(),
        format!("{}.tar.gz", top("wrapt"))
    );
    assert_eq!(
        files(&a, "wrapt"),
        ["LICENSE", "NOTICE", "THIRD_PARTY_NOTICES.md", "wrapt"]
    );
    let tmp = TempDir::new().expect("tmp");
    untar(&a, tmp.path());
    let notices = fs::read_to_string(tmp.path().join(top("wrapt")).join("THIRD_PARTY_NOTICES.md"))
        .expect("read");
    assert_eq!(notices, "notices of wrapt\n");
}

#[test]
fn server_archive_carries_dist_config_and_optional_compose() {
    let fx = Fx::new(false);
    let a = fx.build("wrapt-server");
    let f = files(&a, "wrapt-server");
    assert!(f.contains(&"dist/index.html".to_string()));
    assert!(f.contains(&"config/default.toml".to_string()));
    assert!(f.contains(&"config/collect/default.toml".to_string()));
    assert!(!f.contains(&"compose.selfhost.yaml".to_string()));

    let fx = Fx::new(true);
    let a = fx.build("wrapt-server");
    assert!(files(&a, "wrapt-server").contains(&"compose.selfhost.yaml".to_string()));
}

#[test]
fn sandbox_and_threadd_build_for_every_target_macos_included() {
    // OV3 D7: OV2 runs them natively on a Mac, so the macOS archives exist too.
    let fx = Fx::new(true);
    for kind in ["wrapt-sandbox", "wrapt-threadd"] {
        for target in [
            "aarch64-apple-darwin",
            "x86_64-apple-darwin",
            "aarch64-unknown-linux-gnu",
            "x86_64-unknown-linux-gnu",
        ] {
            let mut args = fx.args(kind);
            args.target = target.into();
            let a = assemble(&args).unwrap_or_else(|e| panic!("{kind} {target}: {e:#}"));
            assert_eq!(
                a.file_name().expect("n").to_string_lossy(),
                format!("{kind}-{VERSION}-{target}.tar.gz")
            );
            assert!(!list(&a).iter().any(|f| f.contains("/dist")));
            check(&a, None, fx.root()).unwrap_or_else(|e| panic!("{kind} {target}: {e:#}"));
        }
        let mut args = fx.args(kind);
        args.target = "x86_64-pc-windows-msvc".into();
        assert!(err_text(assemble(&args)).contains("x86_64-pc-windows-msvc"));
    }
}

// ---- OV3 G5a: the `toolchain` kind ----

fn toolchain_args(fx: &Fx, target: &str) -> DistArgs {
    let mut args = fx.args("toolchain");
    args.bin_path = fx.root().join("fake-toolchain");
    args.web_dir = None;
    args.target = target.into();
    args
}

#[test]
fn toolchain_archive_carries_the_bundle_under_toolchain_with_its_notices() {
    let fx = Fx::new(true);
    for target in [
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
    ] {
        let a =
            assemble(&toolchain_args(&fx, target)).unwrap_or_else(|e| panic!("{target}: {e:#}"));
        let name = format!("toolchain-{VERSION}-{target}");
        assert_eq!(
            a.file_name().expect("n").to_string_lossy(),
            format!("{name}.tar.gz")
        );
        let f = {
            let tmp = TempDir::new().expect("tmp");
            untar(&a, tmp.path());
            let base = tmp.path().join(&name);
            let mut out = Vec::new();
            walk(&base, &base, &mut out);
            out.sort();
            out
        };
        assert_eq!(
            f,
            [
                "LICENSE",
                "NOTICE",
                "THIRD_PARTY_NOTICES.md",
                "toolchain/VERSION",
                "toolchain/agents/package-lock.json",
                "toolchain/agents/package.json",
                "toolchain/bin/wrapt",
                "toolchain/node/bin/node",
                "toolchain/node/bin/npm",
                "toolchain/node/lib/node_modules/npm/bin/npm-cli.js",
            ]
        );
        let tmp = TempDir::new().expect("tmp");
        untar(&a, tmp.path());
        let top_dir = tmp.path().join(&name);
        assert_eq!(
            fs::read_to_string(top_dir.join("THIRD_PARTY_NOTICES.md")).expect("r"),
            "notices of toolchain\n"
        );
        // The npm launcher stays a relative link into the npm tree (a copy would break its requires).
        let link = fs::read_link(top_dir.join("toolchain/node/bin/npm")).expect("npm is a symlink");
        assert_eq!(
            link.to_string_lossy(),
            "../lib/node_modules/npm/bin/npm-cli.js"
        );
        check(&a, None, fx.root()).unwrap_or_else(|e| panic!("{target}: {e:#}"));
        check(&a, Some("toolchain"), fx.root()).expect("explicit kind");
    }
    let args = toolchain_args(&fx, "x86_64-pc-windows-msvc");
    assert!(err_text(assemble(&args)).contains("x86_64-pc-windows-msvc"));
}

#[test]
fn toolchain_needs_a_complete_bundle_directory() {
    let fx = Fx::new(true);
    for missing in [
        "VERSION",
        "bin/wrapt",
        "node/bin/node",
        "node/bin/npm",
        "agents/package.json",
        "agents/package-lock.json",
    ] {
        let fx2 = Fx::new(true);
        fs::remove_file(fx2.root().join("fake-toolchain").join(missing)).expect("rm");
        let e = err_text(assemble(&toolchain_args(&fx2, "x86_64-unknown-linux-gnu")));
        assert!(e.contains(missing), "{missing}: {e}");
    }
    let mut args = toolchain_args(&fx, "x86_64-unknown-linux-gnu");
    args.bin_path = fx.root().join("fake-bin");
    assert!(err_text(assemble(&args)).contains("directory"));
}

#[test]
fn toolchain_check_rejects_missing_parts_and_a_non_executable_node() {
    let fx = Fx::new(true);
    let target = "x86_64-unknown-linux-gnu";
    let name = format!("toolchain-{VERSION}-{target}");
    for rel in [
        "THIRD_PARTY_NOTICES.md",
        "toolchain/node/bin/node",
        "toolchain/agents/package-lock.json",
    ] {
        let a = assemble(&toolchain_args(&fx, target)).expect("assemble");
        let tmp = TempDir::new().expect("tmp");
        untar(&a, tmp.path());
        fs::remove_file(tmp.path().join(&name).join(rel)).expect("rm");
        let s = Command::new("tar")
            .arg("-czf")
            .arg(&a)
            .arg("-C")
            .arg(tmp.path())
            .arg(&name)
            .status()
            .expect("tar");
        assert!(s.success());
        fs::write(sha_path(&a), format!("{}  {name}.tar.gz\n", sha_of(&a))).expect("sha");
        let e = err_text(check(&a, None, fx.root()));
        assert!(e.contains(rel), "{rel}: {e}");
    }
    let a = assemble(&toolchain_args(&fx, target)).expect("assemble");
    let tmp = TempDir::new().expect("tmp");
    untar(&a, tmp.path());
    fs::set_permissions(
        tmp.path().join(&name).join("toolchain/node/bin/node"),
        fs::Permissions::from_mode(0o644),
    )
    .expect("chmod");
    let s = Command::new("tar")
        .arg("-czf")
        .arg(&a)
        .arg("-C")
        .arg(tmp.path())
        .arg(&name)
        .status()
        .expect("tar");
    assert!(s.success());
    fs::write(sha_path(&a), format!("{}  {name}.tar.gz\n", sha_of(&a))).expect("sha");
    let e = err_text(check(&a, None, fx.root()));
    assert!(e.contains("executable") && e.contains("node"), "{e}");
}

#[test]
fn macos_targets_are_accepted_for_wp() {
    let fx = Fx::new(true);
    for t in ["aarch64-apple-darwin", "x86_64-apple-darwin"] {
        let mut args = fx.args("wrapt");
        args.target = t.into();
        assemble(&args).expect(t);
    }
    let mut args = fx.args("wrapt");
    args.target = "x86_64-pc-windows-msvc".into();
    assert!(err_text(assemble(&args)).contains("x86_64-pc-windows-msvc"));
}

#[test]
fn bad_inputs_name_the_path() {
    let fx = Fx::new(true);

    let mut args = fx.args("nope");
    assert!(err_text(assemble(&args)).contains("nope"));

    args = fx.args("wrapt");
    args.bin_path = fx.root().join("missing-bin");
    assert!(err_text(assemble(&args)).contains("missing-bin"));

    fs::remove_file(fx.root().join("crates/apps/cli/THIRD_PARTY_NOTICES.md")).expect("rm");
    assert!(
        err_text(assemble(&fx.args("wrapt"))).contains("crates/apps/cli/THIRD_PARTY_NOTICES.md")
    );

    let mut args = fx.args("wrapt-server");
    args.web_dir = Some(fx.root().join("no-web"));
    assert!(err_text(assemble(&args)).contains("no-web"));
    args.web_dir = None;
    assert!(err_text(assemble(&args)).contains("web"));
}

#[test]
fn checksum_file_has_sha256sum_form_and_matches() {
    let fx = Fx::new(true);
    let a = fx.build("wrapt");
    let text = fs::read_to_string(sha_path(&a)).expect("sha file");
    let name = a.file_name().expect("n").to_string_lossy().into_owned();
    let (hash, rest) = text.split_once("  ").expect("two spaces");
    assert_eq!(hash.len(), 64);
    assert!(
        hash.chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    );
    assert_eq!(rest, format!("{name}\n"));
    assert_eq!(hash, sha_of(&a));
}

#[test]
fn binary_keeps_its_executable_bit() {
    let fx = Fx::new(true);
    let a = fx.build("wrapt");
    let tmp = TempDir::new().expect("tmp");
    untar(&a, tmp.path());
    let mode = fs::metadata(tmp.path().join(top("wrapt")).join("wrapt"))
        .expect("meta")
        .permissions()
        .mode();
    assert_ne!(mode & 0o111, 0);
}

// ---- T2 ----

#[test]
fn check_accepts_every_good_archive() {
    let fx = Fx::new(true);
    for (kind, _) in KINDS {
        let a = fx.build(kind);
        check(&a, None, fx.root()).unwrap_or_else(|e| panic!("{kind}: {e:#}"));
        check(&a, Some(kind), fx.root()).expect("explicit kind");
    }
}

#[test]
fn check_rejects_each_missing_required_file() {
    let fx = Fx::new(true);
    for (kind, name) in [
        ("wrapt", "LICENSE"),
        ("wrapt", "NOTICE"),
        ("wrapt", "THIRD_PARTY_NOTICES.md"),
        ("wrapt-server", "dist"),
        ("wrapt-server", "config"),
        ("wrapt-server", "wrapt-server"),
    ] {
        let a = fx.build(kind);
        repack(&a, kind, |t| {
            let p = t.join(name);
            if p.is_dir() {
                fs::remove_dir_all(p).expect("rm");
            } else {
                fs::remove_file(p).expect("rm");
            }
        });
        let e = err_text(check(&a, None, fx.root()));
        assert!(e.contains(name), "{kind}/{name}: {e}");
    }
}

#[test]
fn check_rejects_foreign_notices() {
    let fx = Fx::new(true);
    let a = fx.build("wrapt");
    repack(&a, "wrapt", |t| {
        fs::write(
            t.join("THIRD_PARTY_NOTICES.md"),
            "notices of wrapt-server\n",
        )
        .expect("w");
    });
    assert!(err_text(check(&a, None, fx.root())).contains("THIRD_PARTY_NOTICES.md"));
}

#[test]
fn check_rejects_a_non_executable_binary() {
    let fx = Fx::new(true);
    let a = fx.build("wrapt");
    repack(&a, "wrapt", |t| {
        fs::set_permissions(t.join("wrapt"), fs::Permissions::from_mode(0o644)).expect("chmod");
    });
    assert!(err_text(check(&a, None, fx.root())).contains("executable"));
}

#[test]
fn check_rejects_checksum_problems() {
    let fx = Fx::new(true);
    let a = fx.build("wrapt");
    let good = fs::read_to_string(sha_path(&a)).expect("sha");

    fs::write(sha_path(&a), good.replacen(&good[..1], "z", 1)).expect("w");
    assert!(err_text(check(&a, None, fx.root())).contains("checksum"));

    let name = a.file_name().expect("n").to_string_lossy().into_owned();
    fs::write(sha_path(&a), format!("{}  other.tar.gz\n", sha_of(&a))).expect("w");
    let e = err_text(check(&a, None, fx.root()));
    assert!(e.contains("name") && e.contains(&name), "{e}");

    fs::remove_file(sha_path(&a)).expect("rm");
    assert!(err_text(check(&a, None, fx.root())).contains(".sha256"));
}

// ---- T3b ----

fn extract_file(archive: &Path, binary: &str, rel: &str) -> String {
    let tmp = TempDir::new().expect("tmp");
    untar(archive, tmp.path());
    fs::read_to_string(tmp.path().join(top(binary)).join(rel)).expect("read")
}

#[test]
fn server_config_is_stamped() {
    let fx = Fx::new(true);
    let a = fx.build("wrapt-server");
    let cfg = extract_file(&a, "wrapt-server", "config/default.toml");
    assert!(cfg.contains("[release]\nversion = \"1.2.3\"\n"), "{cfg}");
    assert!(!cfg.contains("\"dev\""));
    assert!(cfg.contains("[web]\ndir = \"dist\"\n"), "{cfg}");
    // The repository file is untouched.
    let src = fs::read_to_string(fx.root().join("config/default.toml")).expect("r");
    assert!(src.contains("\"dev\"") && !src.contains("[web]"));
}

#[test]
fn worker_is_stamped_without_a_web_table() {
    let fx = Fx::new(true);
    let a = fx.build("wrapt-worker");
    let cfg = extract_file(&a, "wrapt-worker", "config/default.toml");
    assert!(cfg.contains("version = \"1.2.3\""));
    assert!(!cfg.contains("[web]"));
}

#[test]
fn an_existing_web_table_is_an_error_for_server() {
    let fx = Fx::new(true);
    let p = fx.root().join("config/default.toml");
    let mut s = fs::read_to_string(&p).expect("r");
    s.push_str("\n[web]\ndir = \"x\"\n");
    fs::write(&p, s).expect("w");
    assert!(err_text(assemble(&fx.args("wrapt-server"))).contains("[web]"));
}

#[test]
fn collector_carries_the_sdk_bundles_and_check_requires_them() {
    let fx = Fx::new(true);
    let a = fx.build("wrapt-collect");
    let f = files(&a, "wrapt-collect");
    for want in [
        "sdks/analytics-web/dist/a.js",
        "sdks/flags-web/dist/a.js",
        "sdks/analytics-web/THIRD_PARTY_NOTICES.md",
        "sdks/flags-web/THIRD_PARTY_NOTICES.md",
        "config/collect/default.toml",
        "dist/index.html",
    ] {
        assert!(f.contains(&want.to_string()), "{want} in {f:?}");
    }
    check(&a, None, fx.root()).expect("good");
    repack(&a, "wrapt-collect", |t| {
        fs::remove_dir_all(t.join("sdks/flags-web/dist")).expect("rm");
    });
    assert!(err_text(check(&a, None, fx.root())).contains("sdks/flags-web/dist"));
}

#[test]
fn collector_without_the_repo_bundle_is_an_error_naming_the_path() {
    let fx = Fx::new(true);
    fs::remove_dir_all(fx.root().join("sdks/analytics-web/dist")).expect("rm");
    assert!(err_text(assemble(&fx.args("wrapt-collect"))).contains("sdks/analytics-web/dist"));
}

#[test]
fn check_rejects_an_unstamped_server_config() {
    let fx = Fx::new(true);
    let a = fx.build("wrapt-server");
    repack(&a, "wrapt-server", |t| {
        let p = t.join("config/default.toml");
        let s = fs::read_to_string(&p).expect("r").replace("1.2.3", "dev");
        fs::write(p, s).expect("w");
    });
    assert!(err_text(check(&a, None, fx.root())).contains("release"));

    let a = fx.build("wrapt-server");
    repack(&a, "wrapt-server", |t| {
        let p = t.join("config/default.toml");
        let s = fs::read_to_string(&p)
            .expect("r")
            .replace("[web]\ndir = \"dist\"\n", "");
        fs::write(p, s).expect("w");
    });
    assert!(err_text(check(&a, None, fx.root())).contains("[web]"));
}

#[test]
fn non_semver_versions_are_refused() {
    let fx = Fx::new(true);
    for v in ["v1.2.3", "1.2", "latest", ""] {
        let mut args = fx.args("wrapt");
        args.version = v.into();
        assert!(err_text(assemble(&args)).contains("SemVer"), "{v}");
    }
    let mut args = fx.args("wrapt");
    args.version = "1.2.3-rc.1".into();
    assemble(&args).expect("prerelease is SemVer");
}

// ---- T3c ----

#[allow(clippy::too_many_arguments)]
fn gate(
    event: &str,
    ref_type: &str,
    ref_name: &str,
    version_input: Option<&str>,
    publish: Option<&str>,
    images: Option<&str>,
    publish_var: Option<&str>,
    images_var: Option<&str>,
) -> anyhow::Result<xtask::dist::Gate> {
    let o = |s: Option<&str>| s.map(str::to_string);
    release_gate(&GateInput {
        event: event.into(),
        ref_type: ref_type.into(),
        ref_name: ref_name.into(),
        version_input: o(version_input),
        publish_input: o(publish),
        images_input: o(images),
        publish_var: o(publish_var),
        images_var: o(images_var),
        sha: "0123abcdef".into(),
        ..GateInput::default()
    })
}

fn flags(g: &xtask::dist::Gate) -> (bool, bool) {
    (g.publish, g.images)
}

#[test]
fn gate_tag_push_table() {
    let push = |pv: Option<&str>, iv: Option<&str>| {
        gate("push", "tag", "v1.2.3", None, None, None, pv, iv).expect("gate")
    };
    let g = push(None, None);
    assert_eq!(flags(&g), (false, false));
    assert_eq!(g.version, "1.2.3");
    assert_eq!(g.sha, "0123abcdef");
    assert_eq!(flags(&push(Some("true"), None)), (true, false));
    assert_eq!(flags(&push(None, Some("true"))), (false, false));
    assert_eq!(flags(&push(Some("true"), Some("true"))), (true, true));
    assert_eq!(flags(&push(Some("false"), Some("true"))), (false, false));
    assert_eq!(flags(&push(Some("TRUE"), None)), (false, false));
    assert_eq!(flags(&push(Some(""), Some(""))), (false, false));
}

#[test]
fn gate_refuses_build_metadata_versions() {
    let r = gate(
        "push",
        "tag",
        "v1.2.3+build.4",
        None,
        None,
        None,
        Some("true"),
        Some("true"),
    );
    assert!(r.is_err());
    let r = gate(
        "push",
        "tag",
        "v1.2.3-rc.1",
        None,
        None,
        None,
        Some("true"),
        Some("true"),
    );
    assert!(r.is_ok());
}

#[test]
fn harness_image_stamps_the_release_version() {
    let d = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../images/harness/Dockerfile"),
    )
    .expect("dockerfile");
    let harness = d.split("AS harness\n").nth(1).expect("harness stage");
    assert!(
        harness.contains("ARG HARNESS_RELEASE") && harness.contains("/app/config/default.toml")
    );
    // The `wrapt` in the image starts servers of its own version, like the one in the archives.
    let build = d
        .split("AS rust-build\n")
        .nth(1)
        .and_then(|rest| rest.split("\nFROM ").next())
        .expect("rust-build stage");
    assert!(build.contains("ARG HARNESS_RELEASE") && build.contains("WRAPT_RELEASE="));
}

/// The unchanged chart runs `harness-*`; the pre-sweep names stay links to the Wrapt binaries
/// for one release (ADR-0124, removed in WR3).
#[test]
fn harness_image_keeps_the_legacy_binary_names_as_links() {
    let d = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../images/harness/Dockerfile"),
    )
    .expect("dockerfile");
    for prefix in ["harness", "workplace"] {
        // legacy (ADR-0124): removed in WR3
        let line = format!(r#"ln -s "wrapt-$b" "/out/{prefix}-$b""#);
        assert!(d.contains(&line), "missing the {prefix}-* links: {line}");
    }
}

// ---- the local integrations key ----

/// What a development server leaves in `config/`: its integrations key, and a temporary file a
/// stopped start left beside it.
const LOCAL_KEY_FILES: &[&str] = &[
    "integrations-master.key",
    ".integrations-master.key.019b0000-0000-7000-8000-000000000000.tmp",
];

/// A release built from a checkout where the development server ran carries `config/`, but never
/// the key or its temporary files.
#[test]
fn server_side_archives_leave_out_the_local_integrations_key() {
    let fx = Fx::new(false);
    for dir in ["config", "config/collect"] {
        for name in LOCAL_KEY_FILES {
            write(
                &fx.root().join(dir).join(name),
                "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\n",
            );
        }
    }
    for binary in ["wrapt-server", "wrapt-worker", "wrapt-collect"] {
        let f = files(&fx.build(binary), binary);
        assert!(f.contains(&"config/default.toml".to_string()), "{f:?}");
        let leaked: Vec<&String> = f
            .iter()
            .filter(|p| LOCAL_KEY_FILES.iter().any(|n| p.ends_with(n)))
            .collect();
        assert!(leaked.is_empty(), "{binary} carries {leaked:?}");
    }
}

/// Docker's rule for one path of a build context (the moby pattern matcher): the last pattern
/// that matches the path or one of its parent directories decides. `*` and `?` stay within one
/// path segment; `**` spans any number of segments.
fn docker_ignores(ignore: &str, path: &str) -> bool {
    let mut ignored = false;
    for line in ignore.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (negated, pattern) = match line.strip_prefix('!') {
            Some(p) => (true, p),
            None => (false, line),
        };
        let pattern = pattern.trim_matches('/').as_bytes();
        let mut prefix = String::new();
        let matched = path.split('/').any(|segment| {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(segment);
            glob(pattern, prefix.as_bytes())
        });
        if matched {
            ignored = !negated;
        }
    }
    ignored
}

fn glob(p: &[u8], s: &[u8]) -> bool {
    match p {
        [] => s.is_empty(),
        [b'*', b'*', b'/', rest @ ..] => {
            (0..=s.len()).any(|i| (i == 0 || s[i - 1] == b'/') && glob(rest, &s[i..]))
        }
        [b'*', b'*', rest @ ..] => (0..=s.len()).any(|i| glob(rest, &s[i..])),
        [b'*', rest @ ..] => (0..=s.len())
            .take_while(|&i| i == 0 || s[i - 1] != b'/')
            .any(|i| glob(rest, &s[i..])),
        [b'?', rest @ ..] => s.first().is_some_and(|&c| c != b'/') && glob(rest, &s[1..]),
        [c, rest @ ..] => s.first() == Some(c) && glob(rest, &s[1..]),
    }
}

/// Whether a Dockerfile copies `config/` (or the whole context) from its build context.
fn copies_config(dockerfile: &str) -> bool {
    dockerfile.lines().any(|line| {
        let mut words = line.split_whitespace();
        if words.next() != Some("COPY") {
            return false;
        }
        let args: Vec<&str> = words.collect();
        if args.iter().any(|a| a.starts_with("--from")) {
            return false;
        }
        let paths: Vec<&str> = args.into_iter().filter(|a| !a.starts_with("--")).collect();
        paths.split_last().is_some_and(|(_, sources)| {
            sources
                .iter()
                .any(|s| matches!(*s, "config/" | "config" | "." | "./"))
        })
    })
}

/// Every image built from a context that carries `config/` leaves the key and its temporary files
/// out of that context, so no image holds the development server's key.
#[test]
fn docker_contexts_that_carry_config_leave_out_the_local_integrations_key() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut dockerfiles: Vec<PathBuf> = fs::read_dir(root.join("images"))
        .expect("images")
        .map(|e| e.expect("entry").path().join("Dockerfile"))
        .filter(|p| p.is_file())
        .collect();
    dockerfiles.extend(
        fs::read_dir(root.join("dev"))
            .expect("dev")
            .map(|e| e.expect("entry").path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "Dockerfile")),
    );
    let mut checked = Vec::new();
    for dockerfile in dockerfiles {
        let text = fs::read_to_string(&dockerfile).expect("dockerfile");
        if !copies_config(&text) {
            continue;
        }
        let rel = dockerfile
            .strip_prefix(&root)
            .expect("in the repository")
            .to_string_lossy()
            .into_owned();
        // A `<Dockerfile>.dockerignore` beside the Dockerfile wins over the context's own.
        let own = PathBuf::from(format!("{}.dockerignore", dockerfile.display()));
        let ignore_file = if own.is_file() {
            own
        } else {
            root.join(".dockerignore")
        };
        let ignore = fs::read_to_string(&ignore_file).expect("dockerignore");
        assert!(
            !docker_ignores(&ignore, "config/default.toml"),
            "{rel}: its context should carry config/"
        );
        assert!(docker_ignores(&ignore, "docs/00-owner-brief.md"), "{rel}");
        for name in LOCAL_KEY_FILES {
            for path in [format!("config/{name}"), format!("config/collect/{name}")] {
                assert!(
                    docker_ignores(&ignore, &path),
                    "{rel}: {} lets {path} into the image",
                    ignore_file.display()
                );
            }
        }
        checked.push(rel);
    }
    for want in ["dev/app.Dockerfile", "images/harness/Dockerfile"] {
        assert!(
            checked.iter().any(|c| c == want),
            "{want} not checked: {checked:?}"
        );
    }
}

#[test]
fn gate_dispatch_from_a_branch_never_publishes() {
    let g = gate(
        "workflow_dispatch",
        "branch",
        "main",
        Some("1.2.3"),
        Some("true"),
        Some("true"),
        None,
        None,
    )
    .expect("gate");
    assert_eq!(flags(&g), (false, false));
    assert_eq!(g.version, "1.2.3");
    assert!(!g.notes.is_empty());

    let e = err_text(gate(
        "workflow_dispatch",
        "branch",
        "main",
        None,
        None,
        None,
        None,
        None,
    ));
    assert!(e.contains("version"));
    assert!(
        gate(
            "workflow_dispatch",
            "branch",
            "main",
            Some("v1"),
            None,
            None,
            None,
            None
        )
        .is_err()
    );
}

#[test]
fn gate_dispatch_from_a_tag() {
    let ok = |v: Option<&str>, p: Option<&str>, i: Option<&str>| {
        gate("workflow_dispatch", "tag", "v1.2.3", v, p, i, None, None)
    };
    assert_eq!(
        flags(&ok(Some("1.2.3"), Some("true"), Some("true")).expect("g")),
        (true, true)
    );
    assert_eq!(
        flags(&ok(None, Some("true"), Some("false")).expect("g")),
        (true, false)
    );
    assert_eq!(
        flags(&ok(Some("1.2.3"), Some("false"), Some("true")).expect("g")),
        (false, false)
    );
    // Dispatch ignores the repository variables.
    let g = gate(
        "workflow_dispatch",
        "tag",
        "v1.2.3",
        None,
        None,
        None,
        Some("true"),
        Some("true"),
    )
    .expect("g");
    assert_eq!(flags(&g), (false, false));
    let e = err_text(ok(Some("1.2.4"), Some("true"), None));
    assert!(e.contains("1.2.4") && e.contains("1.2.3"), "{e}");
}

/// No desktop app is signed yet, so no run builds one unless the switch asks for it: the files of a
/// run on a public repository can be downloaded by anybody who is signed in.
#[test]
fn gate_leaves_the_desktop_apps_out_unless_their_switch_is_on() {
    let run = |event: &str, input: Option<&str>, var: Option<&str>| {
        release_gate(&GateInput {
            event: event.into(),
            ref_type: "tag".into(),
            ref_name: "v1.2.3".into(),
            // Publishing everything else does not turn the desktop apps on.
            publish_input: Some("true".into()),
            images_input: Some("true".into()),
            publish_var: Some("true".into()),
            images_var: Some("true".into()),
            desktop_input: input.map(str::to_string),
            desktop_var: var.map(str::to_string),
            sha: "0123abcdef".into(),
            ..GateInput::default()
        })
        .expect("gate")
    };
    for off in [
        run("push", None, None),
        run("push", None, Some("")),
        run("push", None, Some("TRUE")),
        // A tag push reads the variable, a dispatch the input.
        run("push", Some("true"), None),
        run("workflow_dispatch", None, None),
        run("workflow_dispatch", Some("false"), None),
        run("workflow_dispatch", None, Some("true")),
    ] {
        assert!(off.publish && off.images && !off.desktop_apps);
        assert!(off.notes.iter().any(|n| n.contains("desktop")), "says so");
    }
    for on in [
        run("push", None, Some("true")),
        run("workflow_dispatch", Some("true"), None),
    ] {
        assert!(on.desktop_apps);
        assert!(on.notes.is_empty());
    }
}

/// The switch works without publishing too: that is how somebody tries the bundles.
#[test]
fn gate_builds_the_desktop_apps_on_a_branch_when_asked() {
    let g = release_gate(&GateInput {
        event: "workflow_dispatch".into(),
        ref_type: "branch".into(),
        ref_name: "main".into(),
        version_input: Some("1.2.3".into()),
        desktop_input: Some("true".into()),
        sha: "0123abcdef".into(),
        ..GateInput::default()
    })
    .expect("gate");
    assert!(g.desktop_apps && !g.publish);
}

#[test]
fn gate_marks_a_version_with_a_suffix_as_a_test_version() {
    let prerelease = |tag: &str| {
        release_gate(&GateInput {
            event: "push".into(),
            ref_type: "tag".into(),
            ref_name: tag.into(),
            sha: "0123abcdef".into(),
            ..GateInput::default()
        })
        .expect("gate")
        .prerelease
    };
    assert!(prerelease("v0.1.0-rc.1"));
    assert!(!prerelease("v0.1.0"));
}

/// What the workflow reads: one `key=value` line each.
#[test]
fn gate_prints_one_line_per_output() {
    let g = release_gate(&GateInput {
        event: "push".into(),
        ref_type: "tag".into(),
        ref_name: "v1.2.3-rc.1".into(),
        publish_var: Some("true".into()),
        sha: "0123abcdef".into(),
        ..GateInput::default()
    })
    .expect("gate");
    assert_eq!(
        xtask::dist::gate_lines(&g),
        [
            "publish=true",
            "images=false",
            "desktop_apps=false",
            "prerelease=true",
            "version=1.2.3-rc.1",
            "sha=0123abcdef",
        ]
    );
}

#[test]
fn gate_rejects_bad_tags_and_shas() {
    for t in ["1.2.3", "v1.2", "vlatest", "release-1", "v"] {
        assert!(
            gate("push", "tag", t, None, None, None, None, None).is_err(),
            "{t}"
        );
    }
    assert!(gate("push", "branch", "main", None, None, None, None, None).is_err());
    let bad = |sha: &str| {
        release_gate(&GateInput {
            event: "push".into(),
            ref_type: "tag".into(),
            ref_name: "v1.0.0".into(),
            sha: sha.into(),
            ..GateInput::default()
        })
    };
    assert!(bad("").is_err());
    assert!(bad("xyz").is_err());
    assert!(bad("0123abcdef").is_ok());
    assert!(
        gate("schedule", "tag", "v1.0.0", None, None, None, None, None).is_err(),
        "unknown event"
    );
}

// ---- T4: the shape of the release workflows (text level, no YAML parser) ----

fn workflow(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../.github/workflows")
        .join(name);
    fs::read_to_string(p).expect("workflow")
}

/// Splits the text under the top-level `jobs:` key into (job name, body).
fn jobs(text: &str) -> Vec<(String, String)> {
    let body = text.split("\njobs:\n").nth(1).expect("jobs");
    let mut out: Vec<(String, String)> = Vec::new();
    for line in body.lines() {
        let is_head = line.starts_with("  ")
            && !line.starts_with("   ")
            && line.trim_end().ends_with(':')
            && !line.trim_start().starts_with('#');
        if is_head {
            out.push((line.trim().trim_end_matches(':').to_string(), String::new()));
        } else if let Some(last) = out.last_mut() {
            last.1.push_str(line);
            last.1.push('\n');
        }
    }
    out
}

fn on_section(text: &str) -> String {
    let after = text.split("\non:\n").nth(1).expect("on");
    after
        .split("\npermissions:")
        .next()
        .expect("section")
        .to_string()
}

#[test]
fn release_runs_only_on_tags_and_dispatch() {
    let on = on_section(&workflow("release.yml"));
    assert!(on.contains("tags:") && on.contains("workflow_dispatch:"));
    assert!(!on.contains("pull_request") && !on.contains("branches"));
    assert!(!on.contains("schedule"));
}

#[test]
fn release_publishing_jobs_are_gated_by_the_plan() {
    let text = workflow("release.yml");
    for (name, body) in jobs(&text) {
        let publishes = body.contains("gh release")
            || body.contains("docker login")
            || body.contains("push: true")
            || body.contains("push=true");
        let writes = body.contains("contents: write") || body.contains("packages: write");
        assert!(
            publishes == writes || !publishes,
            "{name}: publish steps need write permission only here"
        );
        if publishes || writes {
            let cond = condition(&body);
            assert!(
                cond.contains("needs.plan.outputs.publish == 'true'"),
                "{name}: {cond}"
            );
            if name.starts_with("images") {
                assert!(
                    cond.contains("needs.plan.outputs.images == 'true'"),
                    "{name}: {cond}"
                );
            }
        } else if name != "plan" {
            assert!(
                !body.contains("vars.RELEASE_")
                    && !body.contains("inputs.publish")
                    && !body.contains("inputs.images"),
                "{name} reads a switch directly"
            );
        }
    }
    assert!(text.contains("--verify-tag"));
    assert!(
        !text.contains("secrets.") && !text.contains("github.token") || !text.contains("secrets.")
    );
}

/// The names in the `needs:` of a job.
fn needs(body: &str) -> Vec<String> {
    let line = body
        .lines()
        .find_map(|l| l.strip_prefix("    needs: "))
        .unwrap_or_default();
    line.trim_matches(['[', ']'])
        .split(',')
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .collect()
}

/// The `if` of a job (not of its steps) on one line, also when it is folded over several.
fn condition(body: &str) -> String {
    let mut lines = body.lines().skip_while(|l| !l.starts_with("    if:"));
    let first = lines.next().unwrap_or_default();
    let more = lines.take_while(|l| l.starts_with("      "));
    let first = first.trim_start().trim_start_matches("if:").trim();
    let text: Vec<&str> = std::iter::once(first.trim_start_matches(">-"))
        .chain(more.map(str::trim))
        .collect();
    text.join(" ").trim().to_string()
}

/// Every job that comes after `name`, also through other jobs.
fn jobs_after<'a>(jobs: &'a [(String, String)], name: &str) -> Vec<&'a (String, String)> {
    let mut found = vec![name.to_string()];
    loop {
        let next = jobs
            .iter()
            .find(|(n, b)| !found.contains(n) && needs(b).iter().any(|x| found.contains(x)));
        match next {
            Some((n, _)) => found.push(n.clone()),
            None => break,
        }
    }
    jobs.iter()
        .filter(|(n, _)| found[1..].contains(n))
        .collect()
}

const DESKTOP_ON: &str = "needs.plan.outputs.desktop_apps == 'true'";

/// The desktop bundles, and the cask that names the Mac app, exist only when the gate says so: the
/// jobs that make them are skipped, and nobody downloads what was not made.
#[test]
fn release_builds_the_desktop_apps_only_when_the_gate_says_so() {
    let text = workflow("release.yml");
    let jobs = jobs(&text);
    let body = |name: &str| &jobs.iter().find(|(n, _)| n == name).expect(name).1;
    assert!(body("plan").contains("DESKTOP_INPUT: ${{ inputs.desktop_apps }}"));
    assert!(body("plan").contains("DESKTOP_VAR: ${{ vars.RELEASE_DESKTOP_ENABLED }}"));
    assert!(on_section(&text).contains("      desktop_apps:\n"));
    assert!(!text.to_lowercase().contains("mac_app"), "one switch only");

    assert_eq!(condition(body("desktop")), DESKTOP_ON);
    assert!(condition(body("cask")).contains(DESKTOP_ON));
    for (name, body) in &jobs {
        for step in body.split("\n      - ").skip(1) {
            if step.contains("pattern: desktop-*") || step.contains("name: cask\n") {
                let guarded = step.contains(&format!("if: {DESKTOP_ON}")) || name == "cask";
                assert!(guarded, "{name}: {step}");
            }
        }
    }
}

/// The tools for the local runner include Anthropic's Agent SDK, whose terms do not let anybody pass
/// it on. Only the desktop apps use that archive, so without their switch it is not even built: the
/// files of a run on a public repository can be downloaded.
#[test]
fn release_builds_the_tools_of_the_local_runner_only_with_the_desktop_apps() {
    let text = workflow("release.yml");
    let steps: Vec<&str> = text
        .split("\n      - ")
        .filter(|s| s.contains("xtask host-toolchain") || s.contains("dist toolchain"))
        .collect();
    assert_eq!(steps.len(), 1, "one step builds and packs them: {steps:?}");
    assert!(
        steps[0].contains(&format!("if: {DESKTOP_ON}\n")),
        "{}",
        steps[0]
    );
}

/// GitHub's Intel Mac needs about three times as long as its Arm Mac, more than the job may take. So
/// the Arm Mac builds for both, and an Intel Mac works only for the tools of the local runner, which
/// npm installs for the computer it runs on. Every target is named to Cargo and read from its own
/// directory, so an archive never holds programs for the computer that built them.
#[test]
fn release_builds_for_intel_macs_on_the_arm_mac() {
    let text = workflow("release.yml");
    let jobs = jobs(&text);
    let body = &jobs.iter().find(|(n, _)| n == "archives").expect("job").1;
    let intel = body
        .lines()
        .find(|l| l.contains("target: x86_64-apple-darwin"))
        .expect("intel target");
    assert!(intel.contains("runner: macos-15,"), "{intel}");
    assert!(intel.contains("desktop_runner: macos-15-intel"), "{intel}");
    assert!(
        body.contains(&format!(
            "runs-on: ${{{{ {DESKTOP_ON} && matrix.desktop_runner || matrix.runner }}}}\n"
        )),
        "{body}"
    );
    assert!(body.contains("rustup target add \"$TARGET\"\n"), "{body}");
    assert!(body.contains("cargo build --release --locked --target \"$TARGET\" "));
    assert!(body.contains("--bin-path \"target/$TARGET/release/$kind\""));
    assert!(!body.contains(" target/release/") && !body.contains("\"target/release/"));
}

/// GitHub skips every job behind a skipped one, unless its own `if` asks about the run. So a job
/// behind `desktop` asks, or a release without desktop apps would have no checksums, no images and
/// nothing published, with a green run. And because it asks, it also has to name what it needs: a
/// job that ran out of time counts as cancelled, and `failure()` is false for it.
#[test]
fn release_jobs_behind_the_desktop_job_run_without_it_and_stop_after_a_failure() {
    let text = workflow("release.yml");
    let jobs = jobs(&text);
    let after = jobs_after(&jobs, "desktop");
    let names: Vec<&str> = after.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "checksums",
            "cask",
            "publish",
            "images",
            "sources",
            "images-manifest"
        ]
    );
    for (name, body) in after {
        let cond = condition(body);
        let parts: Vec<&str> = cond.split(" && ").collect();
        for part in ["!cancelled()", "!failure()"] {
            assert!(parts.contains(&part), "{name} lacks {part}: {cond}");
        }
        for need in needs(body).iter().filter(|n| *n != "plan") {
            let done = format!("needs.{need}.result == 'success'");
            // The two jobs with the switch: done, or not asked for.
            let or_off = format!("({done} || needs.plan.outputs.desktop_apps != 'true')");
            let wanted = if ["desktop", "cask"].contains(&need.as_str()) {
                or_off
            } else {
                done
            };
            assert!(
                parts.contains(&wanted.as_str()),
                "{name} lacks {wanted}: {cond}"
            );
        }
    }
}

/// The release stays a draft until a maintainer has checked it, and a version such as
/// `0.1.0-rc.1` never becomes the latest one, which the installers download.
#[test]
fn release_is_a_draft_and_a_test_version_is_marked() {
    let text = workflow("release.yml");
    let create = text
        .split("gh release create")
        .nth(1)
        .expect("create")
        .lines()
        .next()
        .expect("line");
    assert!(
        create.contains("--draft") && create.contains("--verify-tag"),
        "{create}"
    );
    assert!(text.contains("PRERELEASE: ${{ needs.plan.outputs.prerelease }}"));
    assert!(text.contains("flags+=(--prerelease)"));
}

/// The web image holds files only, but Docker on an Arm machine refuses an image that names
/// another processor: "no matching manifest for linux/arm64".
#[test]
fn release_publishes_the_web_image_for_both_processors() {
    let text = workflow("release.yml");
    let step = text
        .split("\n      - ")
        .find(|s| s.contains("target: harness-web"))
        .expect("web image step");
    assert!(
        step.contains("platforms: linux/amd64,linux/arm64\n"),
        "{step}"
    );
}

#[test]
fn release_workflows_pin_every_action_by_sha() {
    for f in ["release.yml", "release-dry-run.yml"] {
        for line in workflow(f).lines().filter(|l| l.contains("uses:")) {
            let spec = line.split("uses:").nth(1).expect("spec").trim();
            let sha = spec
                .split('@')
                .nth(1)
                .expect("pinned")
                .split_whitespace()
                .next()
                .expect("sha");
            assert!(
                sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()),
                "{f}: {line}"
            );
        }
    }
}

#[test]
fn dry_run_is_pull_request_safe() {
    let text = workflow("release-dry-run.yml");
    let on = on_section(&text);
    assert!(on.contains("pull_request:") && on.contains("paths:"));
    assert!(!on.contains("workflow_dispatch") && !on.contains("push:"));
    for banned in [
        "gh release",
        "docker login",
        "push: true",
        "secrets.",
        "upload-artifact",
        "write",
    ] {
        assert!(!text.contains(banned), "dry run contains {banned}");
    }
}
