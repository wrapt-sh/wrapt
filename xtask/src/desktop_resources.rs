//! `cargo xtask desktop-resources` (OV3 D7, G5a): the `resources/` directory the desktop shell
//! bundles, built from the release archives of one target.
//!
//! ```text
//! <out>/server/wrapt, wrapt-server, wrapt-sandbox, wrapt-threadd,
//!              wrapt-gateway                                       the binaries (executable)
//! <out>/server/dist/  config/                                       from the wrapt-server archive
//! <out>/server/toolchain/                                           the toolchain archive's bundle,
//!                                                                   with THIRD_PARTY_NOTICES.md
//! <out>/server/notices/LICENSE, NOTICE                              from the wrapt-server archive
//! <out>/server/notices/<kind>/THIRD_PARTY_NOTICES.md                each archive's notices, for
//!                                                                   kind in wrapt, wrapt-server,
//!                                                                   wrapt-sandbox, wrapt-threadd, toolchain
//! <out>/runner/wrapt-sandbox, wrapt-install.sh, THIRD_PARTY_NOTICES.md
//!                                                                   the Linux sandbox of the target's
//!                                                                   architecture and the OV4b installer
//! <out>/notices/desktop/THIRD_PARTY_NOTICES.md                      the shell's own notices
//! <out>/notices/web/THIRD_PARTY_NOTICES.md                          the web app's: its setup
//!                                                                   screens are in the shell
//! ```
//!
//! `--check` verifies that layout (every file present, executables executable, every notices file
//! present, nothing extra; `server/dist`, `server/config` and `server/toolchain` are opaque
//! trees checked by their marker files) and that it holds no symbolic link and no empty directory
//! anywhere: the app bundler loses both (see [`bundle_safe`]). `--placeholder` writes the same shape with empty
//! executables and stub notices, so CI can bundle the shell without building the server. Windows
//! bundles carry no server resources and use no xtask (ADR-0116 D6).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};

use crate::dist;

/// The binaries in `server/` (`wrapt-gateway`: the console beside the managed runner, LC1).
const SERVER_BINS: [&str; 5] = [
    "wrapt",
    "wrapt-server",
    "wrapt-sandbox",
    "wrapt-threadd",
    "wrapt-gateway",
];
/// The archives whose notices are kept under `server/notices/`.
const NOTICE_KINDS: [&str; 6] = [
    "wrapt",
    "wrapt-server",
    "wrapt-sandbox",
    "wrapt-threadd",
    "wrapt-gateway",
    "toolchain",
];
const NOTICES: &str = "THIRD_PARTY_NOTICES.md";
/// The notices of what is compiled into the shell itself: its crates, and the web app's code and
/// fonts in the bundled setup screens.
const SHELL_NOTICES: [&str; 2] = ["desktop", "web"];
/// The OV4b runner installer, copied into `runner/`.
const INSTALLER: &str = "crates/modules/threads/impl/assets/runner/wrapt-install.sh";

/// Inputs of the build.
#[derive(Debug, Clone)]
pub struct BuildArgs {
    /// The target triple of the bundle.
    pub target: String,
    /// The directory with the release archives (`<kind>-<version>-<target>.tar.gz`).
    pub archives: PathBuf,
    /// The release version.
    pub version: String,
    /// The resources directory to write.
    pub out: PathBuf,
    /// The repository root (the shell's notices and the runner installer).
    pub root: PathBuf,
}

/// What `--check` expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode<'a> {
    /// A real bundle for this target.
    Target(&'a str),
    /// The placeholder layout.
    Placeholder,
}

/// The Linux target of the same architecture, for the runner's `wrapt-sandbox`.
fn linux_of(target: &str) -> &'static str {
    if target.starts_with("aarch64") {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    }
}

/// Refuses Windows and unknown targets.
fn check_target(target: &str) -> Result<()> {
    if target.contains("-windows-") {
        bail!(
            "{target}: the Windows bundle carries no server resources and uses no xtask \
             (ADR-0116 D6): bundle the shell alone with tauri.release.windows.conf.json"
        );
    }
    if ![
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
    ]
    .contains(&target)
    {
        bail!("unsupported target `{target}`");
    }
    Ok(())
}

/// Every file the layout holds, relative to the resources directory, and whether it is executable.
fn expected_files() -> Vec<(String, bool)> {
    let mut files: Vec<(String, bool)> = Vec::new();
    for bin in SERVER_BINS {
        files.push((format!("server/{bin}"), true));
    }
    files.push(("server/dist/index.html".into(), false));
    files.push(("server/config/default.toml".into(), false));
    for (rel, exe) in dist::TOOLCHAIN_FILES {
        files.push((format!("server/toolchain/{rel}"), *exe));
    }
    files.push((format!("server/toolchain/{NOTICES}"), false));
    files.push(("server/notices/LICENSE".into(), false));
    files.push(("server/notices/NOTICE".into(), false));
    for kind in NOTICE_KINDS {
        files.push((format!("server/notices/{kind}/{NOTICES}"), false));
    }
    files.push(("runner/wrapt-sandbox".into(), true));
    files.push(("runner/wrapt-install.sh".into(), true));
    files.push((format!("runner/{NOTICES}"), false));
    for artifact in SHELL_NOTICES {
        files.push((format!("notices/{artifact}/{NOTICES}"), false));
    }
    files
}

/// Trees whose content is the archive's own; only their marker files are checked.
const OPAQUE: [&str; 3] = ["server/dist", "server/config", "server/toolchain"];

/// The file that keeps an otherwise empty directory in the app bundle.
const KEEP: &str = ".keep";

fn make_exe(path: &Path) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("chmod {}", path.display()))
}

fn clear(out: &Path) -> Result<()> {
    for part in ["server", "runner", "notices"] {
        let p = out.join(part);
        if p.exists() {
            fs::remove_dir_all(&p).with_context(|| format!("remove {}", p.display()))?;
        }
    }
    fs::create_dir_all(out).with_context(|| format!("create {}", out.display()))
}

/// Unpacks `<kind>-<version>-<target>.tar.gz` into `scratch` and returns its top directory.
fn unpack(args: &BuildArgs, kind: &str, target: &str, scratch: &Path) -> Result<PathBuf> {
    let name = format!("{kind}-{}-{target}", args.version);
    let archive = args.archives.join(format!("{name}.tar.gz"));
    if !archive.is_file() {
        bail!(
            "missing archive {name}.tar.gz in {} (build it with `cargo xtask dist`)",
            args.archives.display()
        );
    }
    let sums = dist::sha_file(&archive);
    if let Ok(text) = fs::read_to_string(&sums) {
        let want = text.split_whitespace().next().unwrap_or_default();
        let got = dist::sha256_hex(&archive)?;
        if want != got {
            bail!(
                "checksum mismatch for {name}.tar.gz: {} says {want}, the archive is {got}",
                sums.display()
            );
        }
    }
    let dest = scratch.join(format!("{kind}-{target}"));
    fs::create_dir_all(&dest)?;
    dist::run_tar(&[
        "-xzf".as_ref(),
        archive.as_os_str(),
        "-C".as_ref(),
        dest.as_os_str(),
    ])?;
    let top = dest.join(&name);
    if !top.is_dir() {
        bail!("{name}.tar.gz has no top directory `{name}`");
    }
    Ok(top)
}

/// A staging folder of its own for one build: the process id and a per-process counter, so
/// builds running at the same time in one process (the tests) never share one.
fn scratch_dir() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "xtask-desktop-resources-{}-{n}",
        std::process::id()
    ))
}

/// Writes the resources directory.
///
/// # Errors
/// A Windows or unknown target, a missing archive, or any I/O failure.
pub fn build(args: &BuildArgs) -> Result<()> {
    check_target(&args.target)?;
    dist::check_version(&args.version)?;
    let scratch = scratch_dir();
    if scratch.exists() {
        fs::remove_dir_all(&scratch)?;
    }
    fs::create_dir_all(&scratch)?;
    let result = build_in(args, &scratch);
    let _ = fs::remove_dir_all(&scratch);
    result?;
    check(&args.out, Mode::Target(&args.target))
}

fn build_in(args: &BuildArgs, scratch: &Path) -> Result<()> {
    let out = &args.out;
    clear(out)?;
    let server = out.join("server");
    fs::create_dir_all(&server)?;
    for kind in [
        "wrapt",
        "wrapt-server",
        "wrapt-sandbox",
        "wrapt-threadd",
        "wrapt-gateway",
        "toolchain",
    ] {
        let top = unpack(args, kind, &args.target, scratch)?;
        let kept = server.join("notices").join(kind);
        dist::copy_file(&top.join(NOTICES), &kept.join(NOTICES))?;
        match kind {
            "toolchain" => {
                dist::copy_tree_keep_links(&top.join("toolchain"), &server.join("toolchain"))?;
                dist::copy_file(&top.join(NOTICES), &server.join("toolchain").join(NOTICES))?;
            }
            _ => {
                dist::copy_file(&top.join(kind), &server.join(kind))?;
                make_exe(&server.join(kind))?;
            }
        }
        if kind == "wrapt-server" {
            dist::copy_tree_keep_links(&top.join("dist"), &server.join("dist"))?;
            dist::copy_tree_keep_links(&top.join("config"), &server.join("config"))?;
            for file in ["LICENSE", "NOTICE"] {
                dist::copy_file(&top.join(file), &server.join("notices").join(file))?;
            }
        }
    }

    let linux = linux_of(&args.target);
    let top = unpack(args, "wrapt-sandbox", linux, scratch)?;
    dist::copy_file(
        &top.join("wrapt-sandbox"),
        &out.join("runner/wrapt-sandbox"),
    )?;
    make_exe(&out.join("runner/wrapt-sandbox"))?;
    dist::copy_file(&top.join(NOTICES), &out.join("runner").join(NOTICES))?;
    dist::copy_file(
        &args.root.join(INSTALLER),
        &out.join("runner/wrapt-install.sh"),
    )?;
    make_exe(&out.join("runner/wrapt-install.sh"))?;

    for artifact in SHELL_NOTICES {
        let notices = dist::notices_path(&args.root, artifact)?;
        dist::copy_file(&notices, &out.join("notices").join(artifact).join(NOTICES)).with_context(
            || "the shell's notices (generate them: node dev/licences/notices.mjs generate)",
        )?;
    }
    bundle_safe(out)
}

/// Makes the layout safe for the app bundler. Tauri's resource copier follows symbolic links, so a
/// link arrives as a copy of its target: Node's `bin/npm`, copied into `bin/`, no longer finds
/// npm's `lib`, and the local server's `npm ci` fails. It also drops empty directories, such as the
/// toolchain's `skills/claude` while there are no company skills, which the runner's toolchain
/// check requires. So:
/// - a link to a file in its own directory becomes a copy of that file. The git hooks are links
///   to `dispatch`, which reads its own name;
/// - any other link to a file becomes a `sh` script that runs the file it pointed to;
/// - an empty directory gets a [`KEEP`] file.
///
/// # Errors
/// A link that is broken, points to a directory, leaves the layout or has a target that cannot be
/// written into a script; any I/O failure.
fn bundle_safe(root: &Path) -> Result<()> {
    let base = fs::canonicalize(root).with_context(|| format!("resolve {}", root.display()))?;
    bundle_safe_in(&base, root)
}

fn bundle_safe_in(base: &Path, dir: &Path) -> Result<()> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("read {}", dir.display()))?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<_>>()?;
    entries.sort();
    for path in &entries {
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            replace_link(base, path)?;
        } else if meta.is_dir() {
            bundle_safe_in(base, path)?;
        }
    }
    if entries.is_empty() {
        let keep = dir.join(KEEP);
        fs::write(
            &keep,
            "Keeps this directory in the app bundle, which drops empty directories.\n",
        )
        .with_context(|| format!("write {}", keep.display()))?;
    }
    Ok(())
}

fn replace_link(base: &Path, link: &Path) -> Result<()> {
    let target = fs::read_link(link)?;
    let real =
        fs::canonicalize(link).with_context(|| format!("{} is a broken link", link.display()))?;
    if !real.starts_with(base) {
        bail!("{} points outside the resources", link.display());
    }
    if !real.is_file() {
        bail!(
            "{} links to a directory, which the app bundler cannot carry",
            link.display()
        );
    }
    fs::remove_file(link).with_context(|| format!("remove {}", link.display()))?;
    if target.components().count() == 1 {
        // `fs::copy` keeps the mode, so an executable stays executable.
        fs::copy(&real, link).with_context(|| format!("copy {}", real.display()))?;
        return Ok(());
    }
    let text = target
        .to_str()
        .filter(|t| !t.contains(['"', '$', '`', '\\', '\n']))
        .ok_or_else(|| anyhow!("{} has a target a script cannot name", link.display()))?;
    fs::write(
        link,
        format!(
            "#!/bin/sh\n# Was a link to {text}: the app bundler copies links as plain files.\nexec \"$(dirname \"$0\")/{text}\" \"$@\"\n"
        ),
    )
    .with_context(|| format!("write {}", link.display()))?;
    make_exe(link)
}

/// Verifies a resources directory.
///
/// # Errors
/// The first problem found, with the path.
pub fn check(dir: &Path, mode: Mode<'_>) -> Result<()> {
    if let Mode::Target(target) = mode {
        check_target(target)?;
    }
    if !dir.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    let files = expected_files();
    for (rel, exe) in &files {
        let path = dir.join(rel);
        let meta = fs::metadata(&path).map_err(|_| anyhow!("missing {rel}"))?;
        if !meta.is_file() {
            bail!("{rel} is not a file");
        }
        if *exe && meta.permissions().mode() & 0o111 == 0 {
            bail!("{rel} is not executable");
        }
    }
    let mut allowed: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (rel, _) in &files {
        let mut cur = String::new();
        for part in rel.split('/') {
            if !cur.is_empty() {
                cur.push('/');
            }
            cur.push_str(part);
            allowed.insert(cur.clone());
        }
    }
    find_extra(dir, "", &allowed)?;
    no_links_or_empty_dirs(dir, "")
}

/// Refuses a symbolic link or an empty directory anywhere, the opaque trees included: the app
/// bundler would copy the link as a plain file and drop the directory (see [`bundle_safe`]).
fn no_links_or_empty_dirs(base: &Path, rel: &str) -> Result<()> {
    let dir = base.join(rel);
    let mut names: Vec<String> = fs::read_dir(&dir)
        .with_context(|| format!("read {}", dir.display()))?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>()?;
    if names.is_empty() && !rel.is_empty() {
        bail!("{rel} is an empty directory; the app bundler drops it");
    }
    names.sort();
    for name in names {
        let child = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        let meta = fs::symlink_metadata(base.join(&child))?;
        if meta.file_type().is_symlink() {
            bail!("{child} is a symbolic link; the app bundler copies it as a plain file");
        }
        if meta.is_dir() {
            no_links_or_empty_dirs(base, &child)?;
        }
    }
    Ok(())
}

fn find_extra(base: &Path, rel: &str, allowed: &std::collections::BTreeSet<String>) -> Result<()> {
    let dir = if rel.is_empty() {
        base.to_path_buf()
    } else {
        base.join(rel)
    };
    let mut names: Vec<_> = fs::read_dir(&dir)
        .with_context(|| format!("read {}", dir.display()))?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>()?;
    names.sort();
    for name in names {
        let child = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        if OPAQUE
            .iter()
            .any(|o| child == *o || child.starts_with(&format!("{o}/")))
        {
            continue;
        }
        if !allowed.contains(&child) {
            bail!("extra file {child} is not part of the resources layout");
        }
        if fs::symlink_metadata(base.join(&child))?.is_dir() {
            find_extra(base, &child, allowed)?;
        }
    }
    Ok(())
}

/// Writes the placeholder layout: the real shape with empty executables and stub notices.
///
/// # Errors
/// On any I/O failure.
pub fn placeholder(out: &Path) -> Result<()> {
    clear(out)?;
    for (rel, exe) in expected_files() {
        let path = out.join(&rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        if exe {
            fs::write(&path, "")?;
            make_exe(&path)?;
        } else if rel.ends_with(NOTICES) || rel.ends_with("LICENSE") || rel.ends_with("NOTICE") {
            fs::write(
                &path,
                "Placeholder notices: a release build writes the real file here.\n",
            )?;
        } else {
            fs::write(&path, "placeholder\n")?;
        }
    }
    Ok(())
}

/// The command line of `desktop-resources`.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// `--target`.
    pub target: Option<String>,
    /// `--archives`.
    pub archives: Option<PathBuf>,
    /// `--version`.
    pub version: Option<String>,
    /// `--out`.
    pub out: Option<PathBuf>,
    /// `--check`.
    pub check: Option<PathBuf>,
    /// `--placeholder`.
    pub placeholder: bool,
}

/// CLI entry.
///
/// # Errors
/// An invalid combination of options, or any failure of [`build`], [`check`] or [`placeholder`].
pub fn run(root: &Path, req: &Request) -> Result<i32> {
    match (&req.check, req.placeholder) {
        (Some(dir), true) => {
            check(dir, Mode::Placeholder)?;
            println!("ok: {} (placeholder)", dir.display());
        }
        (Some(dir), false) => {
            let target = req
                .target
                .as_deref()
                .ok_or_else(|| anyhow!("--check needs --target (or --placeholder)"))?;
            check(dir, Mode::Target(target))?;
            println!("ok: {}", dir.display());
        }
        (None, true) => {
            let out = req
                .out
                .as_ref()
                .ok_or_else(|| anyhow!("--placeholder needs --out"))?;
            placeholder(out)?;
            println!("{}", out.display());
        }
        (None, false) => {
            let need = |v: Option<&String>, flag: &str| {
                v.cloned()
                    .ok_or_else(|| anyhow!("building resources needs {flag}"))
            };
            let args = BuildArgs {
                target: need(req.target.as_ref(), "--target")?,
                archives: req
                    .archives
                    .clone()
                    .ok_or_else(|| anyhow!("building resources needs --archives"))?,
                version: need(req.version.as_ref(), "--version")?,
                out: req
                    .out
                    .clone()
                    .ok_or_else(|| anyhow!("building resources needs --out"))?,
                root: root.to_path_buf(),
            };
            build(&args)?;
            println!("{}", args.out.display());
        }
    }
    Ok(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::process::Command;

    const VERSION: &str = "1.2.3";
    const MAC: &str = "aarch64-apple-darwin";

    fn write(path: &Path, text: &str, exec: bool) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        let mode = if exec { 0o755 } else { 0o644 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A hand-made release archive: `<kind>-<v>-<target>/` with the given files.
    fn archive(dir: &Path, kind: &str, target: &str, files: &[(&str, bool)]) {
        let name = format!("{kind}-{VERSION}-{target}");
        let stage = dir.join(".stage");
        let top = stage.join(&name);
        for (rel, exec) in files {
            write(&top.join(rel), &format!("{kind}:{rel}\n"), *exec);
        }
        write(
            &top.join(NOTICES),
            &format!("notices of {kind} for {target}\n"),
            false,
        );
        write(&top.join("LICENSE"), "licence\n", false);
        write(&top.join("NOTICE"), "notice\n", false);
        let tarball = dir.join(format!("{name}.tar.gz"));
        let ok = Command::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(&stage)
            .arg(&name)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        fs::remove_dir_all(stage).unwrap();
    }

    /// A fixture repository root and the archives of `target` (plus the Linux sandbox for a Mac).
    fn fixture(root: &Path, archives: &Path, target: &str) -> BuildArgs {
        write(&root.join(INSTALLER), "#!/bin/sh\necho install\n", true);
        write(
            &root.join("dev/licences/notices.json"),
            r#"{"artifacts":[{"id":"desktop","output":"apps/desktop/THIRD_PARTY_NOTICES.md"},{"id":"web","output":"apps/web/THIRD_PARTY_NOTICES.md"}]}"#,
            false,
        );
        write(
            &root.join("apps/web/THIRD_PARTY_NOTICES.md"),
            "notices of the setup screens\n",
            false,
        );
        write(
            &root.join("apps/desktop/THIRD_PARTY_NOTICES.md"),
            "notices of the shell\n",
            false,
        );
        archive(archives, "wrapt", target, &[("wrapt", true)]);
        archive(
            archives,
            "wrapt-server",
            target,
            &[
                ("wrapt-server", true),
                ("dist/index.html", false),
                ("config/default.toml", false),
                ("compose.selfhost.yaml", false),
            ],
        );
        archive(
            archives,
            "wrapt-sandbox",
            target,
            &[("wrapt-sandbox", true)],
        );
        archive(
            archives,
            "wrapt-threadd",
            target,
            &[("wrapt-threadd", true)],
        );
        archive(
            archives,
            "wrapt-gateway",
            target,
            &[("wrapt-gateway", true)],
        );
        let tc: Vec<(String, bool)> = dist::TOOLCHAIN_FILES
            .iter()
            .map(|(f, e)| (format!("toolchain/{f}"), *e))
            .collect();
        let tc_refs: Vec<(&str, bool)> = tc.iter().map(|(f, e)| (f.as_str(), *e)).collect();
        archive(archives, "toolchain", target, &tc_refs);
        let linux = if target.contains("-linux-") {
            target
        } else if target.starts_with("aarch64") {
            "aarch64-unknown-linux-gnu"
        } else {
            "x86_64-unknown-linux-gnu"
        };
        if linux != target {
            archive(archives, "wrapt-sandbox", linux, &[("wrapt-sandbox", true)]);
        }
        BuildArgs {
            target: target.into(),
            archives: archives.to_path_buf(),
            version: VERSION.into(),
            out: root.join("resources"),
            root: root.to_path_buf(),
        }
    }

    fn built(target: &str) -> (tempfile::TempDir, BuildArgs) {
        let tmp = tempfile::tempdir().unwrap();
        let archives = tmp.path().join("archives");
        fs::create_dir_all(&archives).unwrap();
        let args = fixture(&tmp.path().join("repo"), &archives, target);
        build(&args).unwrap_or_else(|e| panic!("{target}: {e:#}"));
        (tmp, args)
    }

    fn err(r: Result<()>) -> String {
        format!("{:#}", r.expect_err("expected a refusal"))
    }

    #[test]
    fn a_correct_layout_is_built_and_passes_the_check_for_every_unix_target() {
        for target in [
            MAC,
            "x86_64-apple-darwin",
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
        ] {
            let (_tmp, args) = built(target);
            check(&args.out, Mode::Target(target)).unwrap_or_else(|e| panic!("{target}: {e:#}"));
        }
    }

    #[test]
    fn the_layout_holds_the_binaries_the_tree_the_runner_and_every_notices_file() {
        let (_tmp, args) = built(MAC);
        let out = &args.out;
        for bin in SERVER_BINS {
            assert!(out.join("server").join(bin).is_file(), "{bin}");
        }
        assert!(out.join("server/dist/index.html").is_file());
        assert!(out.join("server/config/default.toml").is_file());
        assert!(
            !out.join("server/compose.selfhost.yaml").exists(),
            "the desktop does not carry the compose file"
        );
        assert!(out.join("server/toolchain/VERSION").is_file());
        for kind in NOTICE_KINDS {
            let p = out.join("server/notices").join(kind).join(NOTICES);
            assert!(p.is_file(), "{kind}");
        }
        assert_eq!(
            fs::read_to_string(out.join("server/toolchain").join(NOTICES)).unwrap(),
            fs::read_to_string(out.join("server/notices/toolchain").join(NOTICES)).unwrap()
        );
        assert_eq!(
            fs::read_to_string(out.join("notices/desktop").join(NOTICES)).unwrap(),
            "notices of the shell\n"
        );
        assert_eq!(
            fs::read_to_string(out.join("notices/web").join(NOTICES)).unwrap(),
            "notices of the setup screens\n"
        );
        // The runner carries the Linux sandbox of the Mac's architecture, not the Mac one.
        assert_eq!(
            fs::read_to_string(out.join("runner/wrapt-sandbox")).unwrap(),
            "wrapt-sandbox:wrapt-sandbox\n"
        );
        assert!(
            fs::read_to_string(out.join("runner").join(NOTICES))
                .unwrap()
                .contains("aarch64-unknown-linux-gnu")
        );
        assert!(
            fs::read_to_string(out.join("server/notices/wrapt-sandbox").join(NOTICES))
                .unwrap()
                .contains(MAC)
        );
        assert!(out.join("runner/wrapt-install.sh").is_file());
    }

    /// LC1: the console gateway the server runs beside the managed local runner ships in the
    /// server folder, executable, with its notices.
    #[test]
    fn the_server_folder_carries_the_console_gateway() {
        let (_tmp, args) = built(MAC);
        let bin = args.out.join("server/wrapt-gateway");
        assert!(bin.is_file());
        assert_eq!(
            fs::metadata(&bin).unwrap().permissions().mode() & 0o111,
            0o111
        );
        assert!(
            args.out
                .join("server/notices/wrapt-gateway")
                .join(NOTICES)
                .is_file()
        );
    }

    /// The toolchain archive as the real one is: Node's `bin/npm` a link into its `lib`, the git
    /// hooks links to `dispatch` (which reads its own name), and `skills/claude` an empty
    /// directory while there are no company skills. Replaces the plain fixture's archive.
    fn real_toolchain(archives: &Path, target: &str) {
        let name = format!("toolchain-{VERSION}-{target}");
        let stage = archives.join(".stage-real");
        let top = stage.join(&name);
        let tc = top.join("toolchain");
        for (rel, exec) in dist::TOOLCHAIN_FILES {
            if *rel != "node/bin/npm" {
                write(&tc.join(rel), &format!("toolchain:{rel}\n"), *exec);
            }
        }
        write(
            &tc.join("node/lib/node_modules/npm/bin/npm-cli.js"),
            "#!/bin/sh\necho \"npm-cli $*\"\n",
            true,
        );
        std::os::unix::fs::symlink(
            "../lib/node_modules/npm/bin/npm-cli.js",
            tc.join("node/bin/npm"),
        )
        .unwrap();
        write(
            &tc.join("hooks/dispatch"),
            "#!/bin/sh\necho \"hook ${0##*/} $*\"\n",
            true,
        );
        std::os::unix::fs::symlink("dispatch", tc.join("hooks/pre-commit")).unwrap();
        fs::create_dir_all(tc.join("skills/claude")).unwrap();
        for file in [NOTICES, "LICENSE", "NOTICE"] {
            write(&top.join(file), "notices of the toolchain\n", false);
        }
        let ok = Command::new("tar")
            .arg("-czf")
            .arg(archives.join(format!("{name}.tar.gz")))
            .arg("-C")
            .arg(&stage)
            .arg(&name)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        fs::remove_dir_all(stage).unwrap();
    }

    /// Every symbolic link under `dir`, relative to it.
    fn links_under(dir: &Path) -> Vec<String> {
        let mut found = Vec::new();
        let mut todo = vec![dir.to_path_buf()];
        while let Some(at) = todo.pop() {
            for entry in fs::read_dir(&at).unwrap() {
                let path = entry.unwrap().path();
                let meta = fs::symlink_metadata(&path).unwrap();
                if meta.file_type().is_symlink() {
                    found.push(path.strip_prefix(dir).unwrap().display().to_string());
                } else if meta.is_dir() {
                    todo.push(path);
                }
            }
        }
        found.sort();
        found
    }

    /// Tauri's resource copier follows links (a link arrives as a copy of its target, and the
    /// copy of `npm-cli.js` in `bin/` no longer finds npm's `lib`: `npm ci` fails) and drops empty
    /// directories (the runner's toolchain check then misses `skills/claude`). Found in the
    /// owner's run of the bundled app, 2026-12-09.
    #[test]
    fn links_and_empty_directories_reach_the_bundle_as_files_that_work() {
        let tmp = tempfile::tempdir().unwrap();
        let archives = tmp.path().join("archives");
        fs::create_dir_all(&archives).unwrap();
        let args = fixture(&tmp.path().join("repo"), &archives, MAC);
        real_toolchain(&archives, MAC);
        build(&args).unwrap_or_else(|e| panic!("{e:#}"));
        assert_eq!(links_under(&args.out), Vec::<String>::new());
        let tc = args.out.join("server/toolchain");
        let npm = Command::new(tc.join("node/bin/npm"))
            .args(["ci", "--no-audit"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&npm.stdout),
            "npm-cli ci --no-audit\n"
        );
        let hook = Command::new(tc.join("hooks/pre-commit"))
            .arg("msg")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&hook.stdout),
            "hook pre-commit msg\n"
        );
        let skills = tc.join("skills/claude");
        assert!(skills.is_dir());
        assert!(fs::read_dir(&skills).unwrap().next().is_some(), "not empty");
    }

    #[test]
    fn check_refuses_a_link_or_an_empty_directory_even_inside_an_opaque_tree() {
        let (_tmp, args) = built(MAC);
        let link = args.out.join("server/toolchain/node/bin/npx");
        std::os::unix::fs::symlink("npm", &link).unwrap();
        let e = err(check(&args.out, Mode::Target(MAC)));
        assert!(
            e.contains("server/toolchain/node/bin/npx is a symbolic link"),
            "{e}"
        );
        fs::remove_file(&link).unwrap();
        fs::create_dir_all(args.out.join("server/toolchain/skills/claude")).unwrap();
        let e = err(check(&args.out, Mode::Target(MAC)));
        assert!(
            e.contains("server/toolchain/skills/claude is an empty directory"),
            "{e}"
        );
    }

    #[test]
    fn check_refuses_a_missing_file() {
        for rel in [
            "server/wrapt-gateway",
            "server/wrapt-threadd",
            "server/dist/index.html",
            "server/config/default.toml",
            "server/toolchain/node/bin/node",
            "runner/wrapt-sandbox",
            "runner/wrapt-install.sh",
        ] {
            let (_tmp, args) = built(MAC);
            fs::remove_file(args.out.join(rel)).unwrap();
            let e = err(check(&args.out, Mode::Target(MAC)));
            assert!(e.contains(rel), "{rel}: {e}");
        }
    }

    #[test]
    fn check_refuses_a_non_executable_binary() {
        for rel in [
            "server/wrapt",
            "server/wrapt-server",
            "runner/wrapt-sandbox",
            "runner/wrapt-install.sh",
            "server/toolchain/bin/wrapt",
        ] {
            let (_tmp, args) = built(MAC);
            fs::set_permissions(args.out.join(rel), fs::Permissions::from_mode(0o644)).unwrap();
            let e = err(check(&args.out, Mode::Target(MAC)));
            assert!(e.contains(rel) && e.contains("executable"), "{rel}: {e}");
        }
    }

    #[test]
    fn check_refuses_a_missing_notices_file_including_the_shells_and_the_toolchains() {
        for rel in [
            "notices/desktop/THIRD_PARTY_NOTICES.md",
            "notices/web/THIRD_PARTY_NOTICES.md",
            "server/toolchain/THIRD_PARTY_NOTICES.md",
            "server/notices/toolchain/THIRD_PARTY_NOTICES.md",
            "server/notices/wrapt-server/THIRD_PARTY_NOTICES.md",
            "server/notices/wrapt-sandbox/THIRD_PARTY_NOTICES.md",
            "runner/THIRD_PARTY_NOTICES.md",
            "server/notices/LICENSE",
        ] {
            let (_tmp, args) = built(MAC);
            fs::remove_file(args.out.join(rel)).unwrap();
            let e = err(check(&args.out, Mode::Target(MAC)));
            assert!(e.contains(rel), "{rel}: {e}");
        }
    }

    #[test]
    fn check_refuses_an_extra_file() {
        for rel in [
            "stray.txt",
            "server/stray.txt",
            "server/notices/stray.txt",
            "server/notices/wrapt/stray.txt",
            "runner/stray.txt",
            "notices/stray.txt",
            "notices/desktop/stray.txt",
        ] {
            let (_tmp, args) = built(MAC);
            write(&args.out.join(rel), "x\n", false);
            let e = err(check(&args.out, Mode::Target(MAC)));
            assert!(e.contains(rel) && e.contains("extra"), "{rel}: {e}");
        }
    }

    #[test]
    fn the_placeholder_round_trips_and_is_checked_like_a_real_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("resources");
        placeholder(&out).unwrap();
        check(&out, Mode::Placeholder).unwrap();
        assert_eq!(fs::metadata(out.join("server/wrapt")).unwrap().len(), 0);
        let mode = fs::metadata(out.join("server/wrapt"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
        assert!(out.join("notices/desktop/THIRD_PARTY_NOTICES.md").is_file());
        assert!(
            out.join("server/toolchain/THIRD_PARTY_NOTICES.md")
                .is_file()
        );

        fs::remove_file(out.join("server/wrapt-server")).unwrap();
        assert!(err(check(&out, Mode::Placeholder)).contains("server/wrapt-server"));
        placeholder(&out).unwrap();
        write(&out.join("extra"), "x", false);
        assert!(err(check(&out, Mode::Placeholder)).contains("extra"));
    }

    #[test]
    fn windows_targets_are_refused_with_a_clear_message() {
        let tmp = tempfile::tempdir().unwrap();
        let archives = tmp.path().join("archives");
        fs::create_dir_all(&archives).unwrap();
        let mut args = fixture(&tmp.path().join("repo"), &archives, MAC);
        args.target = "x86_64-pc-windows-msvc".into();
        let e = err(build(&args));
        assert!(e.contains("Windows") && e.contains("no server"), "{e}");
        assert!(err(check(&args.out, Mode::Target("x86_64-pc-windows-msvc"))).contains("Windows"));
    }

    #[test]
    fn a_missing_archive_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let archives = tmp.path().join("archives");
        fs::create_dir_all(&archives).unwrap();
        let args = fixture(&tmp.path().join("repo"), &archives, MAC);
        fs::remove_file(archives.join(format!("toolchain-{VERSION}-{MAC}.tar.gz"))).unwrap();
        let e = err(build(&args));
        assert!(
            e.contains(&format!("toolchain-{VERSION}-{MAC}.tar.gz")),
            "{e}"
        );
    }

    #[test]
    fn every_build_stages_in_a_folder_of_its_own() {
        let (a, b) = (scratch_dir(), scratch_dir());
        assert_ne!(a, b);
        let prefix = format!("xtask-desktop-resources-{}-", std::process::id());
        for dir in [&a, &b] {
            assert_eq!(dir.parent(), Some(std::env::temp_dir().as_path()));
            let name = dir.file_name().unwrap().to_string_lossy();
            assert!(name.starts_with(&prefix), "{name}");
        }
    }
}
