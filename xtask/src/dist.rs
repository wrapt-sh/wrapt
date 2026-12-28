//! `xtask dist`, `xtask dist-check` and `xtask release-gate` (OS3a).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command as Process;

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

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
    /// Dispatch input for the unsigned Mac app.
    pub mac_app_input: Option<String>,
    /// Repository variable `RELEASE_MAC_APP_ENABLED`.
    pub mac_app_var: Option<String>,
    /// The commit.
    pub sha: String,
}

/// The decision of `release-gate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gate {
    /// Upload the release.
    pub publish: bool,
    /// Build and push images.
    pub images: bool,
    /// Build the Mac app and its cask. They are not signed yet, so this is off by default, for the
    /// files of the run as much as for the release: both can be downloaded from a public repository.
    pub mac_app: bool,
    /// The version has a suffix (`-rc.1`): GitHub marks the release as a test version and never as
    /// the latest one.
    pub prerelease: bool,
    /// The desktop bundles this run builds.
    pub desktop: Vec<DesktopJob>,
    /// The version.
    pub version: String,
    /// The commit.
    pub sha: String,
    /// Reasons a request was refused.
    pub notes: Vec<String>,
}

/// One job of the `desktop` matrix in `release.yml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct DesktopJob {
    /// The GitHub runner.
    pub runner: &'static str,
    /// The target triple.
    pub target: &'static str,
    /// `macos`, `linux` or `windows`; the steps of the job read it.
    pub os: &'static str,
    /// What `cargo tauri build --bundles` makes.
    pub bundles: &'static str,
}

const DESKTOP_JOBS: &[DesktopJob] = &[
    DesktopJob {
        runner: "macos-15",
        target: "aarch64-apple-darwin",
        os: "macos",
        bundles: "dmg",
    },
    DesktopJob {
        runner: "macos-15-intel",
        target: "x86_64-apple-darwin",
        os: "macos",
        bundles: "dmg",
    },
    DesktopJob {
        runner: "ubuntu-24.04",
        target: "x86_64-unknown-linux-gnu",
        os: "linux",
        bundles: "deb,appimage",
    },
    DesktopJob {
        runner: "windows-latest",
        target: "x86_64-pc-windows-msvc",
        os: "windows",
        bundles: "nsis",
    },
];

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
    /// Carries `config/` and the web `dist/`.
    server_side: bool,
    /// Carries the browser SDK bundles.
    collector: bool,
    /// Gets the `[web]` table.
    serves_web: bool,
    /// The input is a directory (the output of `host-toolchain --with-deps`), packed as
    /// `toolchain/` instead of one binary.
    bundle_dir: bool,
}

const KINDS: &[Kind] = &[
    Kind {
        id: "wrapt-server",
        server_side: true,
        collector: false,
        serves_web: true,
        bundle_dir: false,
    },
    Kind {
        id: "wrapt-worker",
        server_side: true,
        collector: false,
        serves_web: false,
        bundle_dir: false,
    },
    Kind {
        id: "wrapt-collect",
        server_side: true,
        collector: true,
        serves_web: false,
        bundle_dir: false,
    },
    Kind {
        id: "wrapt",
        server_side: false,
        collector: false,
        serves_web: false,
        bundle_dir: false,
    },
    Kind {
        id: "wrapt-sandbox",
        server_side: false,
        collector: false,
        serves_web: false,
        bundle_dir: false,
    },
    Kind {
        id: "wrapt-threadd",
        server_side: false,
        collector: false,
        serves_web: false,
        bundle_dir: false,
    },
    // LC1: the console gateway the server runs beside the managed local runner.
    Kind {
        id: "wrapt-gateway",
        server_side: false,
        collector: false,
        serves_web: false,
        bundle_dir: false,
    },
    Kind {
        id: "toolchain",
        server_side: false,
        collector: false,
        serves_web: false,
        bundle_dir: true,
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

/// The SDK bundles the collector serves: (directory under `sdks/`).
const SDKS: &[&str] = &["analytics-web", "flags-web"];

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
    copy_tree_except(from, to, |_| false)
}

/// The integrations key a development server creates in its configuration directory, and the
/// temporary files it writes beside it: a release built
/// from a checkout where that server ran never carries them.
fn is_local_key_file(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    name == "integrations-master.key"
        || (name.starts_with(".integrations-master.key.") && name.ends_with(".tmp"))
}

/// [`copy_tree`] without the entries whose name `skip` matches, at any depth.
fn copy_tree_except(from: &Path, to: &Path, skip: fn(&std::ffi::OsStr) -> bool) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("create {}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("read {}", from.display()))? {
        let entry = entry?;
        if skip(&entry.file_name()) {
            continue;
        }
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_tree_except(&src, &dst, skip)?;
        } else {
            fs::copy(&src, &dst)
                .with_context(|| format!("copy {} to {}", src.display(), dst.display()))?;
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
    for file in [main.clone(), config_dir.join("collect/default.toml")] {
        let text = fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
        let stamped = stamp_release(&text, version);
        match stamped {
            Some(s) => fs::write(&file, s)?,
            None if file == main && kind.serves_web => {
                bail!("{} has no [release] table to stamp", file.display())
            }
            None => {}
        }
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
    if kind.server_side {
        let config = root.join("config");
        require_dir(&config)?;
        copy_tree_except(&config, &top.join("config"), is_local_key_file)?;
        stamp_config(&top.join("config"), kind, &args.version)?;
        if let Some(web) = &args.web_dir {
            copy_tree(web, &top.join("dist"))?;
        }
        let compose = root.join("compose.selfhost.yaml");
        if compose.is_file() {
            copy_file(&compose, &top.join("compose.selfhost.yaml"))?;
        }
    }
    if kind.collector {
        for sdk in SDKS {
            let dist = root.join("sdks").join(sdk).join("dist");
            require_dir(&dist)?;
            copy_tree(&dist, &top.join("sdks").join(sdk).join("dist"))?;
            copy_file(
                &root.join("sdks").join(sdk).join("THIRD_PARTY_NOTICES.md"),
                &top.join("sdks").join(sdk).join("THIRD_PARTY_NOTICES.md"),
            )?;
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

fn scratch_dir() -> Result<PathBuf> {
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
    let mut required_dirs: Vec<String> = Vec::new();
    if kind.server_side {
        required_dirs.push("dist".into());
        required_dirs.push("config".into());
        required_files.push("config/default.toml".into());
    }
    if kind.collector {
        for sdk in SDKS {
            required_dirs.push(format!("sdks/{sdk}/dist"));
            required_files.push(format!("sdks/{sdk}/THIRD_PARTY_NOTICES.md"));
        }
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

    // Contents.
    let scratch = scratch_dir()?;
    let result = check_contents(archive, kind, &version, stem, root, &scratch);
    let _ = fs::remove_dir_all(&scratch);
    result
}

fn check_contents(
    archive: &Path,
    kind: Kind,
    version: &str,
    stem: &str,
    root: &Path,
    scratch: &Path,
) -> Result<()> {
    run_tar(&[
        "-xzf".as_ref(),
        archive.as_os_str(),
        "-C".as_ref(),
        scratch.as_os_str(),
    ])?;
    let top = scratch.join(stem);

    let expected_path = notices_path(root, kind.id)?;
    let expected =
        fs::read(&expected_path).with_context(|| format!("read {}", expected_path.display()))?;
    if fs::read(top.join("THIRD_PARTY_NOTICES.md"))? != expected {
        bail!(
            "THIRD_PARTY_NOTICES.md is not the notices file of {} ({})",
            kind.id,
            expected_path.display()
        );
    }
    if kind.collector {
        for sdk in SDKS {
            let rel = format!("sdks/{sdk}/THIRD_PARTY_NOTICES.md");
            let want = fs::read(root.join(&rel))
                .with_context(|| format!("read {}", root.join(&rel).display()))?;
            if fs::read(top.join(&rel))? != want {
                bail!("{rel} differs from the repository file");
            }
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
    } else {
        let mode = fs::metadata(top.join(kind.id))?.permissions().mode();
        if mode & 0o111 == 0 {
            bail!("binary {} in the archive is not executable", kind.id);
        }
    }

    if kind.server_side {
        for file in ["config/default.toml", "config/collect/default.toml"] {
            let p = top.join(file);
            let Ok(text) = fs::read_to_string(&p) else {
                continue;
            };
            let doc: toml::Table = text
                .parse()
                .with_context(|| format!("parse {file} in the archive"))?;
            let has_release = doc.get("release").is_some();
            let got = doc
                .get("release")
                .and_then(|r| r.get("version"))
                .and_then(|v| v.as_str());
            if (file == "config/default.toml" || has_release) && got != Some(version) {
                bail!(
                    "{file}: [release] version is {}, expected {version} (the archive name)",
                    got.unwrap_or("missing")
                );
            }
            if file == "config/default.toml" && kind.serves_web {
                let dir = doc
                    .get("web")
                    .and_then(|w| w.get("dir"))
                    .and_then(|v| v.as_str());
                if dir != Some("dist") {
                    bail!(
                        "{file}: [web] dir must be \"dist\", found {}",
                        dir.unwrap_or("none")
                    );
                }
            }
        }
    }
    Ok(())
}

fn nonempty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

/// Decide what a release run may do.
///
/// # Errors
/// On an invalid ref, version or sha.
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
    let (want_publish, want_images, mac_app) = if dispatch {
        (
            is_true(&input.publish_input),
            is_true(&input.images_input),
            is_true(&input.mac_app_input),
        )
    } else {
        (
            is_true(&input.publish_var),
            is_true(&input.images_var),
            is_true(&input.mac_app_var),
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
    if !mac_app {
        notes.push("the Mac app is not signed yet, so this run builds none and no cask".into());
    }
    let desktop = DESKTOP_JOBS
        .iter()
        .filter(|job| mac_app || job.os != "macos")
        .copied()
        .collect();
    Ok(Gate {
        publish,
        images,
        mac_app,
        prerelease: version.contains('-'),
        desktop,
        version,
        sha: input.sha.clone(),
        notes,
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
///
/// # Errors
/// When the desktop jobs cannot be written as JSON.
pub fn gate_lines(g: &Gate) -> Result<Vec<String>> {
    Ok(vec![
        format!("publish={}", g.publish),
        format!("images={}", g.images),
        format!("mac_app={}", g.mac_app),
        format!("prerelease={}", g.prerelease),
        format!("version={}", g.version),
        format!("sha={}", g.sha),
        format!("desktop={}", serde_json::to_string(&g.desktop)?),
    ])
}

/// CLI entry of `release-gate`.
///
/// # Errors
/// As [`release_gate`] and [`gate_lines`].
pub fn run_gate(input: &GateInput) -> Result<i32> {
    let g = release_gate(input)?;
    for n in &g.notes {
        eprintln!("note: {n}");
    }
    for line in gate_lines(&g)? {
        println!("{line}");
    }
    Ok(0)
}
