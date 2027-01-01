//! `xtask dist`, `xtask dist-check` and `xtask release-gate` (OS3a).

use std::fs;
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};
use wrapt_plugin_sdk::official::OfficialMarketplace;
use wrapt_plugin_sdk::signing::fingerprint;

use crate::release_contents;

/// Inputs of `dist`.
#[derive(Debug, Clone)]
pub struct DistArgs {
    /// The binary kind (for example `wrapt-server`).
    pub binary: String,
    /// The built binary file.
    pub bin_path: PathBuf,
    /// The target triple.
    pub target: String,
    /// The SemVer version, without a leading `v`.
    pub version: String,
    /// The output directory.
    pub out: PathBuf,
    /// The built web app, required for the server-side kinds.
    pub web_dir: Option<PathBuf>,
    /// The repository root.
    pub root: PathBuf,
}

/// Inputs of `release-gate`.
#[derive(Debug, Clone, Default)]
pub struct GateInput {
    /// `push` or `workflow_dispatch`.
    pub event: String,
    /// `branch` or `tag`.
    pub ref_type: String,
    /// The branch or tag name.
    pub ref_name: String,
    /// Dispatch version input.
    pub version_input: Option<String>,
    /// Dispatch publish input.
    pub publish_input: Option<String>,
    /// Dispatch images input.
    pub images_input: Option<String>,
    /// Repository variable `RELEASE_PUBLISH_ENABLED`.
    pub publish_var: Option<String>,
    /// Repository variable `RELEASE_IMAGES_ENABLED`.
    pub images_var: Option<String>,
    /// Dispatch input for the unsigned desktop apps.
    pub desktop_input: Option<String>,
    /// Repository variable `RELEASE_DESKTOP_ENABLED`.
    pub desktop_var: Option<String>,
    /// The commit.
    pub sha: String,
    /// The text of [`OFFICIAL_FILE`] at that commit.
    pub official: String,
}

/// The official marketplace that the server is built with.
pub const OFFICIAL_FILE: &str = "crates/services/plugins/impl/official-marketplace.json";
const OFFICIAL_ID: &str = "wrapt-official";
const OFFICIAL_URL: &str = "https://github.com/wrapt-sh/marketplace";

/// The decision of `release-gate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gate {
    /// Upload the release.
    pub publish: bool,
    /// Build and push images.
    pub images: bool,
    /// Build the desktop apps (Mac, Linux, Windows) and the cask. They are not signed yet, so this is
    /// off by default, for the files of the run as much as for the release: both can be downloaded
    /// from a public repository.
    pub desktop_apps: bool,
    /// The version has a suffix (`-rc.1`): GitHub marks the release as a test version and never as
    /// the latest one.
    pub prerelease: bool,
    /// The version.
    pub version: String,
    /// The commit.
    pub sha: String,
    /// Reasons a request was refused.
    pub notes: Vec<String>,
    /// What people have to know about this release. Shown on the page of the run.
    pub warnings: Vec<String>,
}

const TARGETS: &[&str] = &[
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
];

/// What a binary kind carries beyond the binary and the common files.
#[derive(Debug, Clone, Copy)]
struct Kind {
    /// The archive and notices id.
    id: &'static str,
    /// Carries `config/` and the web `dist/`, and contains the modules of the core.
    server_side: bool,
    /// Gets the `[web]` table.
    serves_web: bool,
    /// The input is a directory (the output of `host-toolchain --with-deps`), packed as
    /// `toolchain/` instead of one binary.
    bundle_dir: bool,
    /// A second program, which this one starts and looks for beside itself. It is built into the
    /// same folder, and the archive carries it with its notices ([`notices_beside`]).
    beside: Option<&'static str>,
}

/// The name of the notices file of a second program in an archive.
fn notices_beside(program: &str) -> String {
    format!("THIRD_PARTY_NOTICES-{program}.md")
}

const KINDS: &[Kind] = &[
    Kind {
        id: "wrapt-server",
        server_side: true,
        serves_web: true,
        bundle_dir: false,
        // The terminal of threads.
        beside: Some("wrapt-gateway"),
    },
    Kind {
        id: "wrapt-worker",
        server_side: true,
        serves_web: false,
        bundle_dir: false,
        beside: None,
    },
    Kind {
        id: "wrapt",
        server_side: false,
        serves_web: false,
        bundle_dir: false,
        beside: None,
    },
    Kind {
        id: "wrapt-sandbox",
        server_side: false,
        serves_web: false,
        bundle_dir: false,
        beside: None,
    },
    Kind {
        id: "wrapt-threadd",
        server_side: false,
        serves_web: false,
        bundle_dir: false,
        beside: None,
    },
    // LC1: the console gateway the server runs beside the managed local runner.
    Kind {
        id: "wrapt-gateway",
        server_side: false,
        serves_web: false,
        bundle_dir: false,
        beside: None,
    },
    Kind {
        id: "toolchain",
        server_side: false,
        serves_web: false,
        bundle_dir: true,
        beside: None,
    },
];

/// What `dist toolchain` requires of the bundle directory, and `dist-check` of the archive
/// (relative to the bundle). `bool`: must be executable.
pub(crate) const TOOLCHAIN_FILES: &[(&str, bool)] = &[
    ("VERSION", false),
    ("bin/wrapt", true),
    ("node/bin/node", true),
    ("node/bin/npm", true),
    ("agents/package.json", false),
    ("agents/package-lock.json", false),
];

fn kind_of(id: &str) -> Result<Kind> {
    KINDS.iter().find(|k| k.id == id).copied().ok_or_else(|| {
        anyhow!(
            "unknown binary kind `{id}` (expected one of {})",
            KINDS.iter().map(|k| k.id).collect::<Vec<_>>().join(", ")
        )
    })
}

pub(crate) fn check_version(version: &str) -> Result<()> {
    let v = semver::Version::parse(version)
        .map_err(|e| anyhow!("version `{version}` is not SemVer (no leading v): {e}"))?;
    // Image tags cannot contain `+`, so build metadata is not a release version.
    if !v.build.is_empty() {
        bail!("version `{version}` has build metadata (`+`), which image tags cannot carry");
    }
    Ok(())
}

/// The repository path of a kind's notices file, from `dev/licences/notices.json`.
pub(crate) fn notices_path(root: &Path, id: &str) -> Result<PathBuf> {
    let table = root.join("dev/licences/notices.json");
    let text = fs::read_to_string(&table).with_context(|| format!("read {}", table.display()))?;
    let doc: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("parse {}", table.display()))?;
    let out = doc["artifacts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["id"] == id)
        .and_then(|a| a["output"].as_str())
        .ok_or_else(|| anyhow!("{} has no artifact `{id}` with an output", table.display()))?;
    Ok(root.join(out))
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("create {}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("read {}", from.display()))? {
        let entry = entry?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_tree(&src, &dst)?;
        } else {
            fs::copy(&src, &dst)
                .with_context(|| format!("copy {} to {}", src.display(), dst.display()))?;
        }
    }
    Ok(())
}

/// The settings of the server: the `.toml` files of `config/`. Its folders belong to other programs
/// (`config/collect`), which are not part of a release.
fn copy_settings(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("create {}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("read {}", from.display()))? {
        let entry = entry?;
        if release_contents::is_settings_file(&entry.file_name().to_string_lossy()) {
            copy_file(&entry.path(), &to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

/// Copies a tree keeping its modes and its relative symbolic links (Node's `bin/npm` is one: a
/// copy of the file would break its relative requires).
pub(crate) fn copy_tree_keep_links(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("create {}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("read {}", from.display()))? {
        let entry = entry?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            let target = fs::read_link(&src)?;
            if target.is_absolute() {
                bail!(
                    "{} is a link to the absolute path {}; a bundle holds relative links only",
                    src.display(),
                    target.display()
                );
            }
            std::os::unix::fs::symlink(&target, &dst)
                .with_context(|| format!("link {}", dst.display()))?;
        } else if kind.is_dir() {
            copy_tree_keep_links(&src, &dst)?;
        } else {
            fs::copy(&src, &dst)
                .with_context(|| format!("copy {} to {}", src.display(), dst.display()))?;
        }
    }
    Ok(())
}

pub(crate) fn copy_file(from: &Path, to: &Path) -> Result<()> {
    if !from.is_file() {
        bail!("missing file {}", from.display());
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(from, to).with_context(|| format!("copy {}", from.display()))?;
    Ok(())
}

fn require_dir(p: &Path) -> Result<()> {
    if !p.is_dir() {
        bail!("missing directory {}", p.display());
    }
    Ok(())
}

/// Set `[release] version` in a config text; `None` when the file has no `[release]` table.
fn stamp_release(text: &str, version: &str) -> Option<String> {
    let mut in_release = false;
    let mut done = false;
    let mut found = false;
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_release = t == "[release]";
            found |= in_release;
        } else if in_release && !done && t.split('=').next().map(str::trim) == Some("version") {
            out.push_str(&format!("version = \"{version}\"\n"));
            done = true;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !found {
        return None;
    }
    if !done {
        // `[release]` without a version line: add it right after the header.
        return Some(out.replacen(
            "[release]\n",
            &format!("[release]\nversion = \"{version}\"\n"),
            1,
        ));
    }
    Some(out)
}

fn has_table(text: &str, name: &str) -> bool {
    text.lines().any(|l| l.trim() == format!("[{name}]"))
}

fn stamp_config(config_dir: &Path, kind: Kind, version: &str) -> Result<()> {
    let main = config_dir.join("default.toml");
    let text = fs::read_to_string(&main).with_context(|| format!("read {}", main.display()))?;
    match stamp_release(&text, version) {
        Some(stamped) => fs::write(&main, stamped)?,
        None => bail!("{} has no [release] table to stamp", main.display()),
    }
    if kind.serves_web {
        let mut text = fs::read_to_string(&main)?;
        if has_table(&text, "web") {
            bail!("{} already has a [web] table", main.display());
        }
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("\n[web]\ndir = \"dist\"\n");
        fs::write(&main, text)?;
    }
    Ok(())
}

pub(crate) fn sha256_hex(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub(crate) fn sha_file(archive: &Path) -> PathBuf {
    let mut s = archive.as_os_str().to_os_string();
    s.push(".sha256");
    PathBuf::from(s)
}

pub(crate) fn run_tar(args: &[&std::ffi::OsStr]) -> Result<std::process::Output> {
    let out = Process::new("tar")
        .args(args)
        .output()
        .context("run tar (is it installed?)")?;
    if !out.status.success() {
        bail!(
            "tar failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out)
}

/// Assemble one archive and its checksum; returns the archive path.
///
/// # Errors
/// On any invalid input or I/O failure.
pub fn assemble(args: &DistArgs) -> Result<PathBuf> {
    let kind = kind_of(&args.binary)?;
    check_version(&args.version)?;
    if !TARGETS.contains(&args.target.as_str()) {
        bail!(
            "unsupported target `{}` (expected one of {})",
            args.target,
            TARGETS.join(", ")
        );
    }
    let root = &args.root;
    if kind.bundle_dir {
        if !args.bin_path.is_dir() {
            bail!(
                "{} needs --bin-path to be the toolchain directory (a directory), not {}",
                kind.id,
                args.bin_path.display()
            );
        }
        for (rel, _) in TOOLCHAIN_FILES {
            if !args.bin_path.join(rel).exists() {
                bail!(
                    "the toolchain directory {} is missing {rel} (run `cargo xtask host-toolchain --with-deps`)",
                    args.bin_path.display()
                );
            }
        }
    } else if !args.bin_path.is_file() {
        bail!("missing binary file {}", args.bin_path.display());
    }
    let notices = notices_path(root, kind.id)?;
    if !notices.is_file() {
        bail!("missing notices file {}", notices.display());
    }
    if let Some(program) = kind.beside {
        for file in [
            args.bin_path.with_file_name(program),
            notices_path(root, program)?,
        ] {
            if !file.is_file() {
                bail!("{} needs {}", kind.id, file.display());
            }
        }
    }
    if kind.server_side {
        match &args.web_dir {
            Some(d) => require_dir(d).with_context(|| format!("{} needs --web-dir", kind.id))?,
            None => bail!("{} needs --web-dir (the built web app)", kind.id),
        }
    }

    let name = format!("{}-{}-{}", kind.id, args.version, args.target);
    fs::create_dir_all(&args.out).with_context(|| format!("create {}", args.out.display()))?;
    let stage_root = args.out.join(format!(".stage-{}", std::process::id()));
    if stage_root.exists() {
        fs::remove_dir_all(&stage_root)?;
    }
    let result = stage_and_pack(args, kind, &name, &notices, &stage_root);
    let _ = fs::remove_dir_all(&stage_root);
    result
}

fn stage_and_pack(
    args: &DistArgs,
    kind: Kind,
    name: &str,
    notices: &Path,
    stage_root: &Path,
) -> Result<PathBuf> {
    let root = &args.root;
    let top = stage_root.join(name);
    fs::create_dir_all(&top)?;
    if kind.bundle_dir {
        copy_tree_keep_links(&args.bin_path, &top.join("toolchain"))?;
    } else {
        let bin = top.join(kind.id);
        copy_file(&args.bin_path, &bin)?;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
    }
    copy_file(&root.join("LICENSE"), &top.join("LICENSE"))?;
    copy_file(&root.join("NOTICE"), &top.join("NOTICE"))?;
    copy_file(notices, &top.join("THIRD_PARTY_NOTICES.md"))?;
    if let Some(program) = kind.beside {
        let to = top.join(program);
        copy_file(&args.bin_path.with_file_name(program), &to)?;
        fs::set_permissions(&to, fs::Permissions::from_mode(0o755))?;
        copy_file(
            &notices_path(root, program)?,
            &top.join(notices_beside(program)),
        )?;
    }
    if kind.server_side {
        let config = root.join("config");
        require_dir(&config)?;
        copy_settings(&config, &top.join("config"))?;
        stamp_config(&top.join("config"), kind, &args.version)?;
        if let Some(web) = &args.web_dir {
            copy_tree(web, &top.join("dist"))?;
        }
        let compose = root.join("compose.selfhost.yaml");
        if compose.is_file() {
            copy_file(&compose, &top.join("compose.selfhost.yaml"))?;
        }
    }
    let archive = args.out.join(format!("{name}.tar.gz"));
    run_tar(&[
        "-czf".as_ref(),
        archive.as_os_str(),
        "-C".as_ref(),
        stage_root.as_os_str(),
        name.as_ref(),
    ])?;
    fs::write(
        sha_file(&archive),
        format!("{}  {name}.tar.gz\n", sha256_hex(&archive)?),
    )?;
    Ok(archive)
}

/// Split `<kind>-<version>-<target>` (the archive name without `.tar.gz`).
fn parse_name(stem: &str, kind: Option<&str>) -> Result<(Kind, String)> {
    let k = match kind {
        Some(k) => kind_of(k)?,
        None => KINDS
            .iter()
            .filter(|k| stem.starts_with(&format!("{}-", k.id)))
            // The CLI id `wrapt` is a prefix of the other ids: the longest match wins.
            .max_by_key(|k| k.id.len())
            .copied()
            .ok_or_else(|| anyhow!("cannot tell the binary kind from the archive name `{stem}`"))?,
    };
    let rest = stem
        .strip_prefix(&format!("{}-", k.id))
        .ok_or_else(|| anyhow!("archive name `{stem}` does not start with `{}-`", k.id))?;
    let version = TARGETS
        .iter()
        .find_map(|t| rest.strip_suffix(&format!("-{t}")))
        .ok_or_else(|| anyhow!("archive name `{stem}` does not end with a known target"))?;
    check_version(version)?;
    Ok((k, version.to_string()))
}

pub(crate) fn scratch_dir() -> Result<PathBuf> {
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("xtask-dist-{}-{n}", std::process::id()));
    if d.exists() {
        fs::remove_dir_all(&d)?;
    }
    fs::create_dir_all(&d)?;
    Ok(d)
}

/// Verify an archive.
///
/// # Errors
/// With a distinct message per failure.
pub fn check(archive: &Path, kind: Option<&str>, root: &Path) -> Result<()> {
    let file_name = archive
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| anyhow!("{} is not a file path", archive.display()))?;
    if !archive.is_file() {
        bail!("missing archive {}", archive.display());
    }
    let stem = file_name
        .strip_suffix(".tar.gz")
        .ok_or_else(|| anyhow!("archive {file_name} does not end with .tar.gz"))?;

    // Checksum file.
    let sums = sha_file(archive);
    let text = fs::read_to_string(&sums)
        .with_context(|| format!("missing or unreadable checksum file {}", sums.display()))?;
    let (hash, sum_name) = text
        .trim_end_matches('\n')
        .split_once("  ")
        .ok_or_else(|| anyhow!("checksum file {} is not `<sha256>  <name>`", sums.display()))?;
    if sum_name != file_name {
        bail!("checksum file names `{sum_name}`, not the archive name `{file_name}`");
    }
    let actual = sha256_hex(archive)?;
    if hash != actual {
        bail!("checksum mismatch for {file_name}: file says {hash}, archive is {actual}");
    }

    let (kind, version) = parse_name(stem, kind)?;
    let tops = format!("{stem}/");

    // Layout.
    let listing = run_tar(&["-tzf".as_ref(), archive.as_os_str()])?;
    let entries: Vec<String> = String::from_utf8_lossy(&listing.stdout)
        .lines()
        .map(|l| l.trim_start_matches("./").trim_end_matches('/').to_string())
        .filter(|l| !l.is_empty())
        .collect();
    for e in &entries {
        if (e != stem && !e.starts_with(&tops)) || e.split('/').any(|c| c == "..") {
            bail!("archive entry `{e}` is outside the top directory `{stem}`");
        }
    }
    let has = |rel: &str| {
        let p = format!("{tops}{rel}");
        entries.contains(&p)
    };
    let has_under = |rel: &str| {
        let p = format!("{tops}{rel}/");
        entries.iter().any(|e| e.starts_with(&p))
    };
    let mut required_files: Vec<String> = vec![
        "LICENSE".into(),
        "NOTICE".into(),
        "THIRD_PARTY_NOTICES.md".into(),
    ];
    if kind.bundle_dir {
        required_files.extend(
            TOOLCHAIN_FILES
                .iter()
                .map(|(f, _)| format!("toolchain/{f}")),
        );
    } else {
        required_files.push(kind.id.to_string());
    }
    if let Some(program) = kind.beside {
        required_files.extend([program.to_owned(), notices_beside(program)]);
    }
    let mut required_dirs: Vec<String> = Vec::new();
    if kind.server_side {
        required_dirs.push("dist".into());
        required_dirs.push("config".into());
        required_files.push("config/default.toml".into());
    }
    for f in &required_files {
        if !has(f) {
            bail!("archive is missing {tops}{f}");
        }
    }
    for d in &required_dirs {
        if !has_under(d) {
            bail!("archive is missing a non-empty {tops}{d}/");
        }
    }

    let mut report = release_contents::Report::default();
    for e in &entries {
        let rel = e.strip_prefix(&tops).unwrap_or_default();
        if !belongs(kind, rel) {
            report
                .problems
                .push(format!("{rel} is not a file of the archive"));
        }
    }

    // Contents.
    let scratch = scratch_dir()?;
    let result = check_contents(archive, kind, &version, stem, root, &scratch, &mut report);
    let _ = fs::remove_dir_all(&scratch);
    result?;
    report.conclude(&file_name)
}

/// Whether an archive of `kind` may hold `rel`, a file or a folder.
fn belongs(kind: Kind, rel: &str) -> bool {
    let (top, rest) = rel.split_once('/').unwrap_or((rel, ""));
    match top {
        "" | "LICENSE" | "NOTICE" | "THIRD_PARTY_NOTICES.md" => rest.is_empty(),
        "toolchain" => kind.bundle_dir,
        "dist" => kind.server_side,
        "compose.selfhost.yaml" => kind.server_side && rest.is_empty(),
        "config" => {
            kind.server_side && (rest.is_empty() || release_contents::is_settings_file(rest))
        }
        name => {
            let beside = kind
                .beside
                .is_some_and(|program| name == program || name == notices_beside(program));
            rest.is_empty() && !kind.bundle_dir && (name == kind.id || beside)
        }
    }
}

fn check_contents(
    archive: &Path,
    kind: Kind,
    version: &str,
    stem: &str,
    root: &Path,
    scratch: &Path,
    report: &mut release_contents::Report,
) -> Result<()> {
    run_tar(&[
        "-xzf".as_ref(),
        archive.as_os_str(),
        "-C".as_ref(),
        scratch.as_os_str(),
    ])?;
    let top = scratch.join(stem);

    let mut notices = vec![(kind.id, "THIRD_PARTY_NOTICES.md".to_owned())];
    notices.extend(
        kind.beside
            .map(|program| (program, notices_beside(program))),
    );
    for (id, name) in notices {
        let expected_path = notices_path(root, id)?;
        let expected = fs::read(&expected_path)
            .with_context(|| format!("read {}", expected_path.display()))?;
        if fs::read(top.join(&name))? != expected {
            bail!(
                "{name} is not the notices file of {id} ({})",
                expected_path.display()
            );
        }
    }
    if kind.bundle_dir {
        for (rel, exe) in TOOLCHAIN_FILES {
            if *exe
                && fs::metadata(top.join("toolchain").join(rel))?
                    .permissions()
                    .mode()
                    & 0o111
                    == 0
            {
                bail!("toolchain/{rel} in the archive is not executable");
            }
        }
        release_contents::check_agent_texts(&top.join("toolchain"), root, report)?;
    } else {
        let plugins = release_contents::optional_plugins(root)?;
        for program in [Some(kind.id), kind.beside].into_iter().flatten() {
            let mode = fs::metadata(top.join(program))?.permissions().mode();
            if mode & 0o111 == 0 {
                bail!("binary {program} in the archive is not executable");
            }
            let bytes = fs::read(top.join(program))?;
            release_contents::check_program(program, &bytes, &plugins, report)?;
        }
        if kind.server_side {
            let dist = top.join("dist");
            let files = release_contents::files_below(&dist, "")?;
            release_contents::check_web(&dist, &files, &plugins, report)?;
        }
    }

    if kind.server_side {
        let file = "config/default.toml";
        let text = fs::read_to_string(top.join(file))?;
        let doc: toml::Table = text
            .parse()
            .with_context(|| format!("parse {file} in the archive"))?;
        let text_at = |table: &str, key: &str| {
            doc.get(table)
                .and_then(|t| t.get(key))
                .and_then(|v| v.as_str())
        };
        let got = text_at("release", "version");
        if got != Some(version) {
            bail!(
                "{file}: [release] version is {}, expected {version} (the archive name)",
                got.unwrap_or("missing")
            );
        }
        let dir = text_at("web", "dir");
        if kind.serves_web && dir != Some("dist") {
            bail!(
                "{file}: [web] dir must be \"dist\", found {}",
                dir.unwrap_or("none")
            );
        }
    }
    Ok(())
}

fn nonempty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

/// The first release that installs plugins from the official marketplace. One before it has none to
/// offer, so it goes out without the keys.
const FIRST_WITH_KEYS: &str = "0.2.0";

fn needs_keys(version: &str) -> Result<bool> {
    let version = semver::Version::parse(version)?;
    Ok(version.pre.is_empty() && version >= semver::Version::parse(FIRST_WITH_KEYS)?)
}

/// Lets `ssh-keygen` read a public key, because every installation checks signatures with it. Says
/// nothing where it is not installed.
///
/// # Errors
/// When it does not read the key, or sees another one than we do.
pub fn read_by_ssh_keygen(key: &str) -> Result<()> {
    let started = Process::new("ssh-keygen")
        .args(["-l", "-E", "sha256", "-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match started {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        started => started.context("ssh-keygen does not start")?,
    };
    let mut input = child.stdin.take().context("no way to ssh-keygen")?;
    writeln!(input, "{key}")?;
    drop(input);
    let out = child.wait_with_output()?;
    let listed = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || listed.split_whitespace().nth(1) != Some(&fingerprint(key)?) {
        bail!("ssh-keygen does not read the key `{key}`");
    }
    Ok(())
}

/// Whether the official marketplace of the build may go out with this run. A released server can
/// never be given other keys, so a release without them could not install a plugin, ever.
fn check_official(file: &str, version: &str, publish: bool) -> Result<Option<String>> {
    let official = OfficialMarketplace::parse(file).map_err(|e| anyhow!("{OFFICIAL_FILE}: {e}"))?;
    if official.id != OFFICIAL_ID || official.url != OFFICIAL_URL {
        bail!(
            "{OFFICIAL_FILE} names {} at {}, not {OFFICIAL_ID} at {OFFICIAL_URL}",
            official.id,
            official.url
        );
    }
    for key in &official.keys {
        read_by_ssh_keygen(key).with_context(|| OFFICIAL_FILE)?;
    }
    if !official.keys.is_empty() {
        return Ok(None);
    }
    if publish && needs_keys(version)? {
        bail!(
            "{OFFICIAL_FILE} has no keys: this release could never install a plugin from the \
             official marketplace. Only a version before {FIRST_WITH_KEYS} and a test version go \
             out without them"
        );
    }
    Ok(Some(format!(
        "{version} has no keys for the official marketplace, so nobody can install plugins from it"
    )))
}

/// Decide what a release run may do.
///
/// # Errors
/// On an invalid ref, version or sha, and on an official marketplace that must not go out.
pub fn release_gate(input: &GateInput) -> Result<Gate> {
    let dispatch = match input.event.as_str() {
        "push" => false,
        "workflow_dispatch" => true,
        other => bail!("unsupported event `{other}` (expected push or workflow_dispatch)"),
    };
    if input.sha.is_empty() || !input.sha.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("sha `{}` is not a hex commit id", input.sha);
    }
    let is_tag = match input.ref_type.as_str() {
        "tag" => true,
        "branch" => false,
        other => bail!("unsupported ref type `{other}` (expected branch or tag)"),
    };
    let mut notes = Vec::new();
    let version_input = nonempty(input.version_input.as_deref());
    let version = if is_tag {
        let v = input
            .ref_name
            .strip_prefix('v')
            .ok_or_else(|| anyhow!("tag `{}` is not v<semver>", input.ref_name))?;
        check_version(v).with_context(|| format!("tag `{}` is not v<semver>", input.ref_name))?;
        if dispatch
            && let Some(given) = version_input
            && given != v
        {
            bail!("version input `{given}` differs from the tag version `{v}`");
        }
        v.to_string()
    } else {
        if !dispatch {
            bail!(
                "a push run must be a version tag, not branch `{}`",
                input.ref_name
            );
        }
        let v = version_input
            .ok_or_else(|| anyhow!("a dispatch from a branch needs a version input"))?;
        check_version(v)?;
        v.to_string()
    };

    let is_true = |v: &Option<String>| v.as_deref().map(str::trim) == Some("true");
    let (want_publish, want_images, desktop_apps) = if dispatch {
        (
            is_true(&input.publish_input),
            is_true(&input.images_input),
            is_true(&input.desktop_input),
        )
    } else {
        (
            is_true(&input.publish_var),
            is_true(&input.images_var),
            is_true(&input.desktop_var),
        )
    };
    let publish = want_publish && is_tag;
    if want_publish && !is_tag {
        notes.push(format!(
            "publish was requested from branch `{}`; only a v<version> tag publishes, so it is off",
            input.ref_name
        ));
    }
    let images = publish && want_images;
    if want_images && !publish {
        notes.push("images need publish to be on, so they are off".into());
    }
    if !desktop_apps {
        notes.push(
            "the desktop apps are not signed yet, so this run builds none of them and no cask"
                .into(),
        );
    }
    let warnings = check_official(&input.official, &version, publish)?
        .into_iter()
        .collect();
    Ok(Gate {
        publish,
        images,
        desktop_apps,
        prerelease: version.contains('-'),
        version,
        sha: input.sha.clone(),
        notes,
        warnings,
    })
}

/// CLI entry of `dist`.
///
/// # Errors
/// As [`assemble`].
pub fn run_dist(args: &DistArgs) -> Result<i32> {
    let archive = assemble(args)?;
    println!("{}", archive.display());
    Ok(0)
}

/// CLI entry of `dist-check`.
///
/// # Errors
/// As [`check`].
pub fn run_check(archive: &Path, kind: Option<&str>, root: &Path) -> Result<i32> {
    check(archive, kind, root)?;
    println!("ok: {}", archive.display());
    Ok(0)
}

/// The outputs of the `plan` job of `release.yml`, one `key=value` line each.
#[must_use]
pub fn gate_lines(g: &Gate) -> Vec<String> {
    vec![
        format!("publish={}", g.publish),
        format!("images={}", g.images),
        format!("desktop_apps={}", g.desktop_apps),
        format!("prerelease={}", g.prerelease),
        format!("version={}", g.version),
        format!("sha={}", g.sha),
    ]
}

/// The warnings as GitHub shows them on the page of a run.
#[must_use]
pub fn gate_warnings(g: &Gate) -> Vec<String> {
    let line = |w: &String| format!("::warning title=Release::{w}");
    g.warnings.iter().map(line).collect()
}

/// CLI entry of `release-gate`.
///
/// # Errors
/// As [`release_gate`].
pub fn run_gate(input: &GateInput) -> Result<i32> {
    let g = release_gate(input)?;
    for n in &g.notes {
        eprintln!("note: {n}");
    }
    // Not on the standard output: the workflow reads that as `key=value` lines.
    for w in gate_warnings(&g) {
        eprintln!("{w}");
    }
    for line in gate_lines(&g) {
        println!("{line}");
    }
    Ok(0)
}
