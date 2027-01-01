//! OS3a: `xtask dist`, `dist-check` and `release-gate` over a fixture repository.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};
use tempfile::TempDir;
use xtask::dist::{DistArgs, GateInput, assemble, check, release_gate};
use xtask::release_contents::{optional_plugins, run_image_check};

const TARGET: &str = "x86_64-unknown-linux-gnu";
const VERSION: &str = "1.2.3";

const KINDS: &[(&str, &str)] = &[
    ("wrapt-server", "crates/apps/server"),
    ("wrapt-worker", "crates/apps/worker"),
    ("wrapt", "crates/apps/cli"),
    ("wrapt-sandbox", "crates/sandbox/sandbox"),
    ("wrapt-threadd", "crates/sandbox/threadd"),
    ("wrapt-gateway", "crates/sandbox/gateway"),
];

/// What the check reads in a program of the core: the paths of its source files, one after the other.
const CORE_PROGRAM: &str =
    "#!/bin/sh\n# crates/modules/threads/impl/src/lib.rscrates/modules/tasks/api/src/lib.rs\n";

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
        write(&r.join("fake-web/index.html"), "<html></html>\n");
        write(
            &r.join("fake-web/.vite/manifest.json"),
            r#"{"index.html":{"src":"index.html"},"src/modules/threads/Page.tsx":{"src":"src/modules/threads/Page.tsx"}}"#,
        );
        write(&r.join("fake-bin"), CORE_PROGRAM);
        // The release builds every program into one folder; the server's archive takes the gateway.
        write(&r.join("wrapt-gateway"), "#!/bin/sh\n# the gateway\n");
        // One plugin of the core and two that are not, with their real manifests.
        for path in ["threads", "tasks", "analytics"] {
            let file = format!("crates/modules/{path}/wrapt-plugin.json");
            let real = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(&file);
            write(&r.join(&file), &fs::read_to_string(real).expect("manifest"));
        }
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
    // The server starts this program for the terminal of threads, so they come together.
    assert!(f.contains(&"wrapt-gateway".to_string()), "{f:?}");
    assert!(f.contains(&"THIRD_PARTY_NOTICES-wrapt-gateway.md".to_string()));
    assert!(!f.iter().any(|f| f.starts_with("config/collect")), "{f:?}");
    assert!(!f.contains(&"compose.selfhost.yaml".to_string()));

    let fx = Fx::new(true);
    let a = fx.build("wrapt-server");
    assert!(files(&a, "wrapt-server").contains(&"compose.selfhost.yaml".to_string()));
}

#[test]
fn a_server_archive_needs_the_gateway_beside_the_server() {
    let fx = Fx::new(true);
    fs::remove_file(fx.root().join("wrapt-gateway")).expect("rm");
    let e = err_text(assemble(&fx.args("wrapt-server")));
    assert!(e.contains("wrapt-gateway"), "{e}");
    // The worker starts no gateway.
    assemble(&fx.args("wrapt-worker")).expect("worker");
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

/// The toolchain is the one archive with texts for agents: the skills of the core belong there, and
/// what the repository keeps in a folder called `plugins` does not, under whatever name it arrives.
#[test]
fn toolchain_check_refuses_the_skills_of_plugins() {
    let fx = Fx::new(true);
    let target = "x86_64-unknown-linux-gnu";
    let source = fx.root().join("sdks/agent-plugin");
    for file in [
        ".mcp.json",
        "skills/wrapt-writes/SKILL.md",
        "skills/wrapt-writes/plugins/tasks.md",
        "plugins/campaigns/campaigns-plan/SKILL.md",
    ] {
        write(&source.join(file), "x\n");
    }
    write(
        &fx.root()
            .join("images/thread/skills/release-notes/SKILL.md"),
        "x\n",
    );
    let bundle = fx.root().join("fake-toolchain");
    for file in [
        "plugins/.claude-plugin/marketplace.json",
        "plugins/wrapt/.mcp.json",
        "plugins/wrapt/skills/wrapt-writes/SKILL.md",
        "skills/codex/wrapt-writes/SKILL.md",
        "skills/codex/release-notes/SKILL.md",
        "skills/claude/release-notes/SKILL.md",
    ] {
        write(&bundle.join(file), "x\n");
    }
    let a = assemble(&toolchain_args(&fx, target)).expect("assemble");
    check(&a, None, fx.root()).expect("the skills of the core");

    for file in [
        "plugins/wrapt/skills/wrapt-writes/plugins/tasks.md",
        "plugins/wrapt/skills/campaigns-plan/SKILL.md",
        "plugins/wrapt/plugins/campaigns/campaigns-plan/SKILL.md",
        "plugins/campaigns/SKILL.md",
        "skills/codex/campaigns-plan/SKILL.md",
        "skills/claude/wrapt-writes/plugins/tasks.md",
    ] {
        write(&bundle.join(file), "x\n");
        let a = assemble(&toolchain_args(&fx, target)).expect("assemble");
        let e = err_text(check(&a, None, fx.root()));
        assert!(
            e.contains(&format!("toolchain/{file} is not a text of the core")),
            "{file}: {e}"
        );
        fs::remove_file(bundle.join(file)).expect("rm");
    }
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
        ("wrapt-server", "wrapt-gateway"),
        ("wrapt-server", "THIRD_PARTY_NOTICES-wrapt-gateway.md"),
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
    let a = fx.build("wrapt-server");
    repack(&a, "wrapt-server", |t| {
        fs::write(t.join("THIRD_PARTY_NOTICES-wrapt-gateway.md"), "others\n").expect("w");
    });
    let e = err_text(check(&a, None, fx.root()));
    assert!(e.contains("THIRD_PARTY_NOTICES-wrapt-gateway.md"), "{e}");
}

#[test]
fn check_rejects_a_non_executable_binary() {
    let fx = Fx::new(true);
    let a = fx.build("wrapt");
    repack(&a, "wrapt", |t| {
        fs::set_permissions(t.join("wrapt"), fs::Permissions::from_mode(0o644)).expect("chmod");
    });
    assert!(err_text(check(&a, None, fx.root())).contains("executable"));
    let a = fx.build("wrapt-server");
    repack(&a, "wrapt-server", |t| {
        let mode = fs::Permissions::from_mode(0o644);
        fs::set_permissions(t.join("wrapt-gateway"), mode).expect("chmod");
    });
    let e = err_text(check(&a, None, fx.root()));
    assert!(
        e.contains("wrapt-gateway") && e.contains("executable"),
        "{e}"
    );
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

const OFFICIAL_URL: &str = "https://github.com/wrapt-sh/marketplace";
// Public keys made for this test; nobody has the private ones.
const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAG/9X++GjPQENh4rw3ijw+Zvar0p2dkeihTnO3SKPIG signing";
const SPARE: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILrK8cCtRyfaVzbDyb129FI1qOlYtlk5QQSzNdNoJsGr spare";

// Of a kind that our index is not signed with.
const ECDSA: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBDG3cOoC/ghQJO9Hy9/xU5fvK0pp0Uil+/Jxi8LeGEQjszb+POZv2njXg8mmtelGza3UASr83tPXSQMBqbjxVGk= other";

/// The file with the official marketplace, as the build takes it in.
fn official(url: &str, keys: &[&str]) -> String {
    serde_json::json!({"id": "wrapt-official", "name": "Wrapt", "url": url, "keys": keys})
        .to_string()
}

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
        official: official(OFFICIAL_URL, &[KEY, SPARE]),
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

/// Publishes `version` with `official` as the official marketplace of the build.
fn publish_with(version: &str, official: String) -> anyhow::Result<xtask::dist::Gate> {
    release_gate(&GateInput {
        event: "push".into(),
        ref_type: "tag".into(),
        ref_name: format!("v{version}"),
        publish_var: Some("true".into()),
        sha: "0123abcdef".into(),
        official,
        ..GateInput::default()
    })
}

/// A Wrapt without the keys can never check what its official marketplace offers.
#[test]
fn gate_publishes_no_release_without_the_keys_of_the_official_marketplace() {
    for version in ["0.2.0", "0.2.1", "0.10.0", "1.0.0"] {
        let e = err_text(publish_with(version, official(OFFICIAL_URL, &[])));
        assert!(
            e.contains("keys") && e.contains("official-marketplace.json"),
            "{version}: {e}"
        );
        let g = publish_with(version, official(OFFICIAL_URL, &[KEY, SPARE])).expect("gate");
        assert!(g.publish);
        assert_eq!(g.warnings, Vec::<String>::new());
    }
}

/// Before 0.2.0 there is no plugin to install, and a test version is for trying things.
#[test]
fn gate_lets_earlier_and_test_versions_out_without_the_keys_and_says_so() {
    for (version, test) in [
        ("0.1.0-rc.1", true),
        ("0.1.0", false),
        ("0.1.9", false),
        ("0.2.0-rc.1", true),
        ("1.0.0-beta.2", true),
    ] {
        let g = publish_with(version, official(OFFICIAL_URL, &[])).expect("gate");
        assert!(g.publish, "{version}");
        assert_eq!(g.prerelease, test, "{version}");
        assert_eq!(g.warnings.len(), 1, "{version}: {:?}", g.warnings);
        let warning = &g.warnings[0];
        assert!(
            warning.contains(version) && warning.contains("official marketplace"),
            "{warning}"
        );
        let g = publish_with(version, official(OFFICIAL_URL, &[KEY, SPARE])).expect("gate");
        assert_eq!(g.warnings, Vec::<String>::new());
    }
}

/// A trial of the workflow publishes nothing, so it only says what is missing.
#[test]
fn gate_runs_a_trial_without_the_keys() {
    let g = release_gate(&GateInput {
        event: "workflow_dispatch".into(),
        ref_type: "branch".into(),
        ref_name: "main".into(),
        version_input: Some("0.2.0".into()),
        sha: "0123abcdef".into(),
        official: official(OFFICIAL_URL, &[]),
        ..GateInput::default()
    })
    .expect("gate");
    assert!(!g.publish);
    assert_eq!(g.warnings.len(), 1, "{:?}", g.warnings);
}

/// A file made for a trial does not get into a release, not even into a test version.
#[test]
fn gate_refuses_another_official_marketplace() {
    let keys = [KEY, SPARE];
    let other_id = official(OFFICIAL_URL, &keys).replace("wrapt-official", "rehearsal");
    for (file, why) in [
        (
            official("https://marketplace.example/wrapt", &keys),
            "address",
        ),
        (other_id, "id"),
        (official(OFFICIAL_URL, &[KEY]), "one key"),
        (
            official(OFFICIAL_URL, &[KEY, &KEY.replace("signing", "spare")]),
            "the same key twice",
        ),
        (String::new(), "no file"),
    ] {
        for version in ["0.1.0-rc.1", "0.1.0"] {
            assert!(
                publish_with(version, file.clone()).is_err(),
                "{version}: {why}"
            );
        }
    }
}

/// A release whose keys check nothing would be as bad as one without them.
#[test]
fn gate_refuses_keys_that_check_nothing() {
    let (kind, blob) = (KEY.split(' ').next(), KEY.split(' ').nth(1));
    let (kind, blob) = (kind.expect("a kind"), blob.expect("a key"));
    let short = format!("{kind} {} signing", &blob[..blob.len() - 4]);
    let long = format!("{kind} {blob}AAAA signing");
    for (key, why) in [(short, "cut off"), (long, "too long")] {
        let e = err_text(publish_with(
            "0.2.0",
            official(OFFICIAL_URL, &[&key, SPARE]),
        ));
        assert!(e.contains("official-marketplace.json"), "{why}: {e}");
        // The program that checks the signatures says the same.
        assert!(xtask::dist::read_by_ssh_keygen(&key).is_err(), "{why}");
    }
    let e = err_text(publish_with(
        "0.2.0",
        official(OFFICIAL_URL, &[ECDSA, SPARE]),
    ));
    assert!(e.contains("ssh-ed25519"), "{e}");
    for key in [KEY, SPARE] {
        xtask::dist::read_by_ssh_keygen(key).expect("a key");
    }
}

/// A warning is shown on the page of the run, and the other lines stay as they are.
#[test]
fn a_warning_of_the_gate_is_one_line_for_github() {
    let g = publish_with("0.1.0-rc.1", official(OFFICIAL_URL, &[])).expect("gate");
    let shown = xtask::dist::gate_warnings(&g);
    assert_eq!(shown.len(), 1);
    assert!(shown[0].starts_with("::warning"), "{shown:?}");
    assert!(!shown[0].contains('\n'), "{shown:?}");
}

/// The servers of a release have the official marketplace of the commit that is released.
#[test]
fn only_a_trial_build_names_another_official_marketplace() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut workflows = 0;
    for entry in fs::read_dir(root.join(".github/workflows")).expect("workflows") {
        let path = entry.expect("entry").path();
        let text = fs::read_to_string(&path).expect("workflow");
        assert!(
            !text.contains("WRAPT_OFFICIAL_MARKETPLACE"),
            "{} builds with another official marketplace",
            path.display()
        );
        workflows += 1;
    }
    assert!(workflows > 3);
    let release = fs::read_to_string(root.join(".github/workflows/release.yml")).expect("release");
    let build = release
        .split("- name: Build the binaries")
        .nth(1)
        .and_then(|rest| rest.split("- name:").next())
        .expect("the step that builds");
    assert!(
        build.contains(" official-marketplace")
            && build.contains("crates/services/plugins/impl/official-marketplace.json"),
        "the step compares what the server prints with the file:\n{build}"
    );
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

// ---- what a release contains (ADR-0135) ----

/// A program of the core with `extra` in it.
fn program_with(extra: &str) -> String {
    format!("{CORE_PROGRAM}{extra}\n")
}

#[test]
fn check_refuses_a_program_with_a_plugin_and_names_it() {
    let fx = Fx::new(true);
    for kind in ["wrapt-server", "wrapt-worker"] {
        let a = fx.build(kind);
        repack(&a, kind, |t| {
            let text = program_with(
                "crates/modules/tasks/impl/src/service.rscrates/modules/tasks/impl/src/store.rs",
            );
            fs::write(t.join(kind), text).expect("w");
        });
        let e = err_text(check(&a, None, fx.root()));
        assert!(
            e.contains(&format!(
                "the program {kind} contains the plugin `tasks`: 2 source files"
            )) && e.contains("crates/modules/tasks/impl/src/service.rs")
                && !e.contains("`analytics`")
                && !e.contains("threads"),
            "{e}"
        );
    }
}

#[test]
fn a_crate_of_a_plugin_beside_its_contract_is_the_plugin_too() {
    // The collector of visits is `crates/modules/analytics/ingest`, neither `api` nor `impl`.
    let fx = Fx::new(true);
    let a = fx.build("wrapt-gateway");
    check(&a, None, fx.root()).expect("a program without modules");
    repack(&a, "wrapt-gateway", |t| {
        let text = "crates/modules/analytics/ingest/src/lib.rs\n";
        fs::write(t.join("wrapt-gateway"), text).expect("w");
    });
    let e = err_text(check(&a, None, fx.root()));
    assert!(e.contains("the plugin `analytics`"), "{e}");
}

#[test]
fn check_refuses_the_embedded_manifest_of_a_plugin_but_not_one_of_the_core() {
    let fx = Fx::new(true);
    for (path, refused) in [("threads", false), ("tasks", true)] {
        let manifest = fs::read_to_string(
            fx.root()
                .join(format!("crates/modules/{path}/wrapt-plugin.json")),
        )
        .expect("manifest");
        let a = fx.build("wrapt-server");
        repack(&a, "wrapt-server", |t| {
            fs::write(t.join("wrapt-server"), program_with(&manifest)).expect("w");
        });
        let result = check(&a, None, fx.root());
        if refused {
            let e = err_text(result);
            assert!(e.contains("the manifest of the plugin `tasks`"), "{e}");
        } else {
            result.expect("the core");
        }
    }
}

#[test]
fn check_refuses_a_server_whose_modules_it_cannot_see() {
    let fx = Fx::new(true);
    let a = fx.build("wrapt-server");
    repack(&a, "wrapt-server", |t| {
        fs::write(t.join("wrapt-server"), "#!/bin/sh\n").expect("w");
    });
    let e = err_text(check(&a, None, fx.root()));
    assert!(e.contains("cannot be checked"), "{e}");
}

#[test]
fn check_refuses_the_screens_of_a_plugin_and_a_web_app_without_its_list() {
    let fx = Fx::new(true);
    let list = |t: &Path| t.join("dist/.vite/manifest.json");
    let a = fx.build("wrapt-server");
    repack(&a, "wrapt-server", |t| {
        fs::write(
            list(t),
            r#"{"src/modules/threads/Page.tsx":{},"src/modules/tasks/Board.tsx":{"src":"src/modules/tasks/Board.tsx"}}"#,
        )
        .expect("w");
    });
    let e = err_text(check(&a, None, fx.root()));
    assert!(
        e.contains("the web app contains the plugin `tasks`")
            && e.contains("apps/web/src/modules/tasks/Board.tsx"),
        "{e}"
    );
    let a = fx.build("wrapt-server");
    repack(&a, "wrapt-server", |t| {
        fs::remove_file(list(t)).expect("rm");
    });
    let e = err_text(check(&a, None, fx.root()));
    assert!(e.contains("cannot be checked"), "{e}");
}

/// The page of a web app whose import map names one shared library.
const PAGE_WITH_A_LIBRARY: &str = r#"<html><script type="importmap">{"imports":{"react":"/assets/shared-react-0a1b.js"}}</script></html>"#;
/// The list of a web app with one page, its style and a font.
const LIST_WITH_FILES: &str = r#"{"src/modules/threads/Page.tsx":{"file":"assets/Page-1.js","css":["assets/Page-1.css"],"assets":["assets/font-1.woff2"]}}"#;

/// The list alone does not say what is there: every file has to be an output of the build.
#[test]
fn check_refuses_a_web_file_that_the_build_did_not_make() {
    let fx = Fx::new(true);
    let with = |page: &str, extra: &[&str]| {
        let a = fx.build("wrapt-server");
        repack(&a, "wrapt-server", |t| {
            let dist = t.join("dist");
            write(&dist.join("index.html"), page);
            write(&dist.join(".vite/manifest.json"), LIST_WITH_FILES);
            for file in [
                "assets/Page-1.js",
                "assets/Page-1.css",
                "assets/font-1.woff2",
                "sw.js",
            ] {
                write(&dist.join(file), "x");
            }
            for file in extra {
                write(&dist.join(file), "x");
            }
        });
        check(&a, None, fx.root())
    };
    let library = "assets/shared-react-0a1b.js";
    with(PAGE_WITH_A_LIBRARY, &[library]).expect("the build and a library its page names");
    for (page, file) in [
        (PAGE_WITH_A_LIBRARY, "analytics.js"),
        (PAGE_WITH_A_LIBRARY, "_hx/flags.js"),
        (PAGE_WITH_A_LIBRARY, "assets/tracker-1.js"),
        ("<html></html>", library),
    ] {
        let e = err_text(with(page, &[file]));
        assert!(
            e.contains(&format!("the web app has {file}")),
            "{file}: {e}"
        );
    }
}

#[test]
fn check_refuses_every_file_that_is_not_part_of_a_release() {
    let fx = Fx::new(true);
    for (kind, extra) in [
        ("wrapt-server", "sdks/analytics-web/dist/a.js"),
        ("wrapt-server", "geo/country.mmdb"),
        ("wrapt-server", "config/collect/default.toml"),
        ("wrapt-server", "wrapt-collect"),
        ("wrapt", "dist/index.html"),
        ("wrapt", "config/default.toml"),
    ] {
        let a = fx.build(kind);
        repack(&a, kind, |t| write(&t.join(extra), "x\n"));
        let e = err_text(check(&a, None, fx.root()));
        assert!(
            e.contains(&format!("{extra} is not a file")),
            "{extra}: {e}"
        );
    }
}

/// The files of an image as `docker export` writes them.
fn image_tar(fx: &Fx, files: &[(&str, &str)]) -> PathBuf {
    let from = TempDir::new().expect("tmp");
    for (path, text) in files {
        write(&from.path().join(path), text);
    }
    let tar = fx.root().join("image.tar");
    let s = Command::new("tar")
        .arg("-cf")
        .arg(&tar)
        .arg("-C")
        .arg(from.path())
        .args(
            fs::read_dir(from.path())
                .expect("dir")
                .map(|e| e.expect("entry").file_name()),
        )
        .status()
        .expect("tar");
    assert!(s.success());
    tar
}

const SERVER_IMAGE: &[(&str, &str)] = &[
    ("usr/local/bin/wrapt-server", CORE_PROGRAM),
    ("usr/local/bin/wrapt-worker", CORE_PROGRAM),
    ("usr/local/bin/wrapt-sandbox", "x"),
    ("usr/local/bin/wrapt", "x"),
    ("usr/local/bin/wrapt-gateway", "x"),
    ("usr/local/bin/harness-server", "x"),
    ("usr/local/bin/workplace-worker", "x"),
    ("app/config/default.toml", "x"),
    ("app/config/selfhost.toml", "x"),
    ("usr/share/doc/workplace/notices/server.md", "x"),
    ("usr/share/doc/workplace/notices/gateway.md", "x"),
    ("usr/local/man", "a link of Debian"),
    ("usr/share/doc/ffmpeg/copyright", "x"),
    ("etc/passwd", "x"),
];

#[test]
fn image_check_accepts_the_core_and_refuses_every_part_of_a_plugin() {
    let fx = Fx::new(true);
    let run = |files: &[(&str, &str)]| run_image_check("wrapt", &image_tar(&fx, files), fx.root());
    run(SERVER_IMAGE).expect("the core");
    for (path, says) in [
        (
            "usr/local/bin/wrapt-collect",
            "/usr/local/bin/wrapt-collect",
        ),
        (
            "usr/local/bin/harness-collect",
            "/usr/local/bin/harness-collect",
        ),
        ("app/sdks/analytics-web/dist/a.js", "/app/sdks/"),
        ("app/geo/country.mmdb", "/app/geo/country.mmdb"),
        ("app/config/collect/default.toml", "/app/config/collect/"),
        (
            "usr/share/doc/workplace/notices/collect.md",
            "notices/collect.md",
        ),
        ("opt/wrapt-dbt/service.py", "/opt/wrapt-dbt/service.py"),
        ("data/table.bin", "/data/table.bin"),
        (
            "app/skills/campaigns-plan/SKILL.md",
            "/app/skills/campaigns-plan/SKILL.md",
        ),
    ] {
        let mut files = SERVER_IMAGE.to_vec();
        files.push((path, "x"));
        let e = err_text(run(&files));
        assert!(e.contains(says), "{path}: {e}");
    }
    let with_a_plugin = program_with("crates/modules/tasks/impl/src/service.rs");
    let mut files = SERVER_IMAGE.to_vec();
    files[1].1 = &with_a_plugin;
    let e = err_text(run(&files));
    assert!(
        e.contains("wrapt-worker contains the plugin `tasks`"),
        "{e}"
    );
    let e = err_text(run(&SERVER_IMAGE[1..]));
    assert!(e.contains("/usr/local/bin/wrapt-server is missing"), "{e}");
    let mut files = SERVER_IMAGE.to_vec();
    files.retain(|(path, _)| *path != "usr/local/bin/wrapt-gateway");
    let e = err_text(run(&files));
    assert!(e.contains("/usr/local/bin/wrapt-gateway is missing"), "{e}");
    let tar = image_tar(&fx, SERVER_IMAGE);
    let e = err_text(run_image_check("wrapt-dbt", &tar, fx.root()));
    assert!(e.contains("wrapt, wrapt-web"), "{e}");
}

const THREAD_IMAGE: &[(&str, &str)] = &[
    ("usr/local/bin/wrapt", "a script"),
    ("usr/local/bin/wp", "x"),
    ("usr/local/bin/codex", "a program of somebody else"),
    ("usr/local/bin/wrapt-threadd", "x"),
    ("usr/local/lib/wrapt/bin/wrapt", "x"),
    ("opt/wrapt/plugins/wrapt/skills/wrapt-writes/SKILL.md", "x"),
    ("etc/codex/skills/wrapt-context/SKILL.md", "x"),
    // The same words outside the folders of the agents mean nothing.
    ("usr/share/doc/tasks/copyright", "x"),
];

#[test]
fn image_check_finds_a_part_of_a_plugin_in_the_thread_image() {
    let fx = Fx::new(true);
    let run =
        |files: &[(&str, &str)]| run_image_check("wrapt-thread", &image_tar(&fx, files), fx.root());
    run(THREAD_IMAGE).expect("the core");
    for path in [
        "usr/local/bin/wrapt-collect",
        "usr/local/lib/wrapt/bin/wrapt-dbt",
        "etc/codex/skills/tasks-plan/SKILL.md",
        "etc/claude-code/.claude/skills/tasks/SKILL.md",
        "opt/wrapt/plugins/wrapt/skills/wrapt-writes/plugins/tasks.md",
        "usr/local/lib/wrapt/sdks/agent-plugin/plugins/tasks/SKILL.md",
    ] {
        let mut files = THREAD_IMAGE.to_vec();
        files.push((path, "x"));
        let e = err_text(run(&files));
        assert!(e.contains(&format!("/{path}")), "{path}: {e}");
    }
    let with_a_plugin = program_with("crates/modules/tasks/impl/src/service.rs");
    for index in [3, 4] {
        let mut files = THREAD_IMAGE.to_vec();
        files[index].1 = &with_a_plugin;
        let e = err_text(run(&files));
        assert!(e.contains("contains the plugin `tasks`"), "{e}");
        files.remove(index);
        let e = err_text(run(&files));
        assert!(
            e.contains(&format!("/{} is missing", THREAD_IMAGE[index].0)),
            "{e}"
        );
    }
}

#[test]
fn image_check_reads_the_list_of_the_web_app() {
    let fx = Fx::new(true);
    let web = |list| {
        [
            ("index.html", "x"),
            (".vite/manifest.json", list),
            ("licenses/LICENSE", "x"),
            ("licenses/NOTICE", "x"),
        ]
    };
    let run = |list| run_image_check("wrapt-web", &image_tar(&fx, &web(list)), fx.root());
    run(r#"{"src/modules/threads/Page.tsx":{}}"#).expect("the core");
    let e = err_text(run(
        r#"{"src/modules/threads/Page.tsx":{},"src/modules/tasks/Board.tsx":{}}"#,
    ));
    assert!(e.contains("the web app contains the plugin `tasks`"), "{e}");
    let with = |file| {
        let mut files = web(r#"{"src/modules/threads/Page.tsx":{}}"#).to_vec();
        files.push((file, "x"));
        run_image_check("wrapt-web", &image_tar(&fx, &files), fx.root())
    };
    with("etc/hosts").expect("Docker adds it to every container");
    let e = err_text(with("analytics.js"));
    assert!(e.contains("the web app has analytics.js"), "{e}");
}

/// The list comes from the manifests of this repository: a plugin is on it as soon as it has one.
#[test]
fn the_plugins_that_are_not_wrapt_come_from_their_manifests() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let plugins = optional_plugins(&root).expect("plugins");
    let ids: Vec<&str> = plugins.iter().map(|p| p.id.as_str()).collect();
    for core in ["threads", "loops", "shell"] {
        assert!(!ids.contains(&core), "{core} is Wrapt itself: {ids:?}");
    }
    let all = xtask::plugin_check::discover(&root)
        .expect("manifests")
        .len();
    assert_eq!(ids.len(), all - 3, "{ids:?}");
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
    for binary in ["wrapt-server", "wrapt-worker"] {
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
                .any(|s| s.starts_with("config/") || matches!(*s, "config" | "." | "./"))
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
            official: official(OFFICIAL_URL, &[KEY, SPARE]),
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
        official: official(OFFICIAL_URL, &[KEY, SPARE]),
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
            official: official(OFFICIAL_URL, &[KEY, SPARE]),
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
        official: official(OFFICIAL_URL, &[KEY, SPARE]),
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
            official: official(OFFICIAL_URL, &[KEY, SPARE]),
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
        // `images-check` signs in too, and may only read.
        let publishes = body.contains("gh release")
            || (body.contains("docker login") && !body.contains("packages: read"))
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
    assert!(
        body.contains("cargo build --release --locked --no-default-features --target \"$TARGET\" ")
    );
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
            "images-check",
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

/// A release is Wrapt itself (ADR-0135): it builds the server and the web app without the plugins,
/// looks into every archive and image, and gives an image its version only after that.
#[test]
fn release_builds_no_plugin_and_looks_into_what_it_built() {
    let text = workflow("release.yml");
    let jobs = jobs(&text);
    let body = |name: &str| &jobs.iter().find(|(n, _)| n == name).expect(name).1;
    assert!(body("web").contains("run: pnpm --filter web build:core\n"));
    assert!(body("web").contains("path: apps/web/dist-core\n"));
    assert!(body("desktop").contains("WRAPT_WEB_CORE=1 pnpm --filter web build:app\n"));
    assert!(body("web").contains("include-hidden-files: true\n"));
    assert!(
        body("archives")
            .contains("cargo xtask dist-check \"release-out/$kind-$VERSION-$TARGET.tar.gz\"")
    );
    for line in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
        if line.contains("cargo build") && line.contains("wrapt-server") {
            assert!(line.contains(" --no-default-features "), "{line}");
        }
        for part in [
            "wrapt-collect",
            "dbt",
            "COUNTRY_TABLE",
            "analytics-web",
            "flags-web",
        ] {
            assert!(!line.contains(part), "{line}");
        }
    }
    let dockerfile = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../images/harness/Dockerfile"),
    )
    .expect("Dockerfile");
    let steps = dockerfile.replace("\\\n", " ");
    let builds: Vec<&str> = steps
        .lines()
        .filter(|l| l.contains("cargo chef cook") || l.contains("cargo build"))
        .collect();
    assert_eq!(builds.len(), 2, "{builds:?}");
    assert!(
        builds.iter().all(|l| l.contains(" --no-default-features ")),
        "{builds:?}"
    );
    assert!(steps.contains("pnpm --filter web build:core\n"));

    assert!(!body("images").contains("tags:"), "pushed by digest only");
    let check = body("images-check");
    assert!(check.contains("dev/image-check.sh \"$image\" "), "{check}");
    assert!(needs(body("images-manifest")).contains(&"images-check".to_string()));
    let tagged: Vec<&str> = jobs
        .iter()
        .filter(|(_, b)| b.contains("imagetools create"))
        .map(|(n, _)| n.as_str())
        .collect();
    assert_eq!(tagged, ["images-manifest"]);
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
