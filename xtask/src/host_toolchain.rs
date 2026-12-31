//! `cargo xtask host-toolchain --out <dir> [--with-deps]` (OV2 item 7, ADR-0123 section 3).
//!
//! Assembles the toolchain bundle the managed local runner needs on the person's own computer,
//! from the same sources `images/thread` installs into the thread image. The layout is what
//! `wrapt_sandbox::host::toolchain::verify` checks:
//!
//! | Path | Source |
//! |---|---|
//! | `VERSION` | the workspace version, plus `+<short git commit>` when git answers |
//! | `hooks/` | `images/thread/files/usr/local/lib/wrapt/git-hooks/` |
//! | `skills/claude/` | the company skills, `images/thread/skills/<name>/SKILL.md` |
//! | `skills/codex/` | the Wrapt skills of `sdks/agent-plugin/skills` plus the company skills |
//! | `plugins/` | `images/thread/plugins/` (the marketplace) with `sdks/agent-plugin` as `wrapt/`, without its folders `plugins`: a plugin of Wrapt brings its own skill |
//! | `bin/wrapt` | a small wrapper that runs the `wrapt` binary found on `PATH` (see [`WP_WRAPPER`]) |
//! | `agent-driver/` | `images/thread/agent-driver/` without `node_modules` and tests |
//! | `node/` | the Node.js runtime of the target, only with `--with-deps` (see [`install_node_tarball`]); version and SHA-256 pinned in `xtask/node-pins.toml` |
//! | `agents/` | `package.json` pinning the Claude Code and Codex CLI npm packages to the versions the image installs; `package-lock.json` made with the bundled npm, only with `--with-deps`. The CLIs themselves are never in the bundle (ADR-0114 D7) |
//! | `agent-sdk/` | the pinned Anthropic agent SDK: `images/thread/layers/anthropic/sdk/` (`package.json`, lockfile); the driver resolves it beside itself (`claude-sdk.ts`) |
//!
//! The assembly ([`assemble`]) only copies files. The dependencies of the agent driver (the Codex
//! SDK) and of `agent-sdk/` (the pinned Claude Agent SDK, installed exactly as the image's
//! Anthropic fragment does) are installed by `npm ci` ([`run_npm_ci`]), only with `--with-deps`;
//! without it the command prints the exact lines to run and exits non-zero once the bundle is
//! assembled.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command as Process;

use anyhow::{Context, Result, anyhow, bail};

/// The `bin/wrapt` wrapper. It runs the real `wrapt` binary: `$WRAPT_WP_BIN` when set, otherwise
/// the first executable `wrapt` on `PATH` that is not this wrapper's own directory (so a bundle on
/// `PATH` does not call itself), and only when there is none the first `wp` (the alias kept for one
/// release). The runner puts the server binary's directory on `PATH`, so a `wrapt` installed beside
/// the server is found there. Credentials come from the agent's environment (threadd sets them);
/// this wrapper adds nothing.
pub const WP_WRAPPER: &str = r#"#!/bin/sh
# Wrapt host toolchain: runs the real `wrapt` CLI.
# Lookup: $WRAPT_WP_BIN, then the first executable `wrapt` on PATH outside this directory, then
# (only when there is none) the first `wp`, the alias kept for one release.
if [ -n "${WRAPT_WP_BIN:-}" ]; then
  exec "$WRAPT_WP_BIN" "$@"
fi
self_dir=$(cd "$(dirname "$0")" && pwd -P)
old_ifs=$IFS
for name in wrapt wp; do
  IFS=:
  for dir in $PATH; do
    [ -n "$dir" ] || continue
    real=$(cd "$dir" 2>/dev/null && pwd -P) || continue
    [ "$real" = "$self_dir" ] && continue
    if [ -x "$dir/$name" ] && [ -f "$dir/$name" ]; then
      IFS=$old_ifs
      exec "$dir/$name" "$@"
    fi
  done
  IFS=$old_ifs
done
echo "wrapt: the wrapt binary was not found; put it on PATH or set WRAPT_WP_BIN" >&2
exit 127
"#;

/// Where the texts for agents are: the Claude Code plugin with the Wrapt skills.
pub(crate) const AGENT_PLUGIN: &str = "sdks/agent-plugin";
/// The folders inside [`AGENT_PLUGIN`] with what the plugins of Wrapt tell an agent. They stay in
/// the repository: a plugin brings its own skill.
pub(crate) const PLUGIN_TEXTS: &str = "plugins";
/// The company skills.
pub(crate) const COMPANY_SKILLS: &str = "images/thread/skills";

/// The Node.js pin table (`xtask/node-pins.toml`).
const NODE_PINS: &str = include_str!("../node-pins.toml");

/// The Node.js version and the SHA-256 of each platform's `.tar.gz`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodePin {
    /// The Node.js version, without `v`.
    pub version: String,
    /// Platform (`darwin-arm64`, `darwin-x64`, `linux-arm64`, `linux-x64`) to lowercase hex digest.
    pub sha256: std::collections::BTreeMap<String, String>,
}

/// Reads the committed pin table.
///
/// # Errors
/// The table is malformed (a build-time mistake, caught by a test).
pub fn node_pin() -> Result<NodePin> {
    let doc: toml::Table = NODE_PINS.parse().context("parse xtask/node-pins.toml")?;
    let version = doc
        .get("version")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| anyhow!("node-pins.toml has no version"))?
        .to_owned();
    let sums = doc
        .get("sha256")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| anyhow!("node-pins.toml has no [sha256] table"))?;
    let sha256 = sums
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
        .collect();
    Ok(NodePin { version, sha256 })
}

/// The Node.js download platform of a Rust target triple.
///
/// # Errors
/// The target is not one of the four release targets.
pub fn node_platform(target: &str) -> Result<&'static str> {
    Ok(match target {
        "aarch64-apple-darwin" => "darwin-arm64",
        "x86_64-apple-darwin" => "darwin-x64",
        "aarch64-unknown-linux-gnu" => "linux-arm64",
        "x86_64-unknown-linux-gnu" => "linux-x64",
        other => bail!(
            "no Node.js build for target `{other}` (expected aarch64-apple-darwin, x86_64-apple-darwin, \
             aarch64-unknown-linux-gnu or x86_64-unknown-linux-gnu)"
        ),
    })
}

/// The target triple of the machine running xtask.
///
/// # Errors
/// An operating system or architecture without a release target.
pub fn host_target() -> Result<String> {
    Ok(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        (os, arch) => bail!("no release target for {os} {arch}; pass --target"),
    }
    .to_owned())
}

fn sha256_hex(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// The marker file that records which pin `node/` was installed from.
const NODE_MARKER: &str = ".wrapt-node-pin";

/// Verifies `tarball` against `expected_sha256` and unpacks it into `<out>/node/` (the archive's
/// single top directory is stripped, so `node/bin/node` and `node/bin/npm` exist). A digest that
/// differs is refused and leaves `node/` as it was.
///
/// # Errors
/// A checksum mismatch, or `tar` fails.
pub fn install_node_tarball(out: &Path, tarball: &Path, expected_sha256: &str) -> Result<()> {
    let actual = sha256_hex(tarball)?;
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        bail!(
            "checksum mismatch for the Node.js archive {}: the pin says {expected_sha256}, the file is {actual}",
            tarball.display()
        );
    }
    let node = out.join("node");
    if node.exists() {
        fs::remove_dir_all(&node)?;
    }
    fs::create_dir_all(&node)?;
    let status = Process::new("tar")
        .arg("-xzf")
        .arg(tarball)
        .arg("-C")
        .arg(&node)
        .arg("--strip-components=1")
        .status()
        .context("run tar (is it installed?)")?;
    if !status.success() {
        bail!("tar could not unpack {}: {status}", tarball.display());
    }
    fs::write(node.join(NODE_MARKER), format!("{expected_sha256}\n"))?;
    Ok(())
}

/// Downloads the pinned Node.js for `target` and installs it into `<out>/node/` (nothing when that
/// pin is already installed). Only `--with-deps` calls this; the request carries no personal data.
fn install_node(out: &Path, target: &str) -> Result<()> {
    let pin = node_pin()?;
    let platform = node_platform(target)?;
    let sha = pin
        .sha256
        .get(platform)
        .ok_or_else(|| anyhow!("node-pins.toml has no digest for {platform}"))?;
    let marker = out.join("node").join(NODE_MARKER);
    let installed = fs::read_to_string(&marker).is_ok_and(|m| m.trim() == sha);
    if installed && out.join("node/bin/node").is_file() {
        return Ok(());
    }
    let url = format!(
        "https://nodejs.org/dist/v{v}/node-v{v}-{platform}.tar.gz",
        v = pin.version
    );
    fs::create_dir_all(out)?;
    let archive = out.join(".node-download.tar.gz");
    let status = Process::new("curl")
        .args(["-fsSL", "--user-agent", "wrapt-build-agent", "-o"])
        .arg(&archive)
        .arg(&url)
        .status()
        .context("run curl")?;
    let result = if status.success() {
        install_node_tarball(out, &archive, sha)
    } else {
        Err(anyhow!("download of {url} failed: {status}"))
    };
    let _ = fs::remove_file(&archive);
    result
}

fn json_string(doc: &serde_json::Value, path: &[&str]) -> Option<String> {
    let mut v = doc;
    for key in path {
        v = v.get(key)?;
    }
    v.as_str().map(str::to_owned)
}

/// The `agents/package.json` text: the Claude Code, Codex and OpenCode CLIs at the exact versions
/// the thread image installs (`layers/anthropic/harness.json`, `versions.toml` `tools.codex`,
/// `layers/upstream/harness.json`). OpenCode's package places its platform binary in its install
/// script, which `npm ci` runs.
///
/// # Errors
/// A pin is missing from the image sources.
pub fn agents_package_json(repo_root: &Path) -> Result<String> {
    let image = repo_root.join("images/thread");
    let layer_tool = |layer: &str, tool: &str| -> Result<String> {
        let harness = image.join("layers").join(layer).join("harness.json");
        let doc: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(&harness).with_context(|| format!("read {}", harness.display()))?,
        )?;
        doc["harness"]["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|t| t["id"] == tool)
            .and_then(|t| json_string(t, &["version"]))
            .ok_or_else(|| anyhow!("{} pins no {tool} version", harness.display()))
    };
    let claude = layer_tool("anthropic", "claude")?;
    let opencode = layer_tool("upstream", "opencode")?;
    let versions = image.join("versions.toml");
    let doc: toml::Table = fs::read_to_string(&versions)
        .with_context(|| format!("read {}", versions.display()))?
        .parse()
        .with_context(|| format!("parse {}", versions.display()))?;
    let codex = doc
        .get("tools")
        .and_then(|t| t.get("codex"))
        .and_then(|c| c.get("version"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| anyhow!("{} pins no tools.codex version", versions.display()))?;
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "name": "wrapt-host-agents",
        "version": "0.0.0",
        "private": true,
        "description": "The agent CLIs the Wrapt CLI installs into the person's home at first start (`wrapt server run --no-docker`). Pinned to the versions of the thread image; never redistributed (ADR-0114 D7).",
        "dependencies": {
            "@anthropic-ai/claude-code": claude,
            "@openai/codex": codex,
            "@opencode/cli": opencode,
        },
    }))?;
    Ok(format!("{text}\n"))
}

/// What [`assemble`] produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assembled {
    /// The bundle directory.
    pub out: PathBuf,
    /// The content of `VERSION`.
    pub version: String,
    /// Whether `agent-driver/node_modules`, `agent-sdk/node_modules`, `node/bin/node` or
    /// `agents/package-lock.json` is missing (the parts only `--with-deps` produces).
    pub deps_missing: bool,
    /// The pinned Claude Agent SDK version staged in `agent-sdk/`.
    pub sdk_version: String,
}

/// The command that installs the agent driver's dependencies.
#[must_use]
pub fn npm_command(out: &Path) -> String {
    format!(
        "cd {} && npm ci --ignore-scripts",
        out.join("agent-driver").display()
    )
}

/// The command that installs the pinned Claude Agent SDK (the flags of the image's Anthropic
/// fragment, `layers/anthropic/post-install.sh`).
#[must_use]
pub fn npm_sdk_command(out: &Path) -> String {
    format!(
        "cd {} && npm ci --omit=dev --omit=optional --ignore-scripts",
        out.join("agent-sdk").display()
    )
}

/// Both install commands, the driver first.
#[must_use]
pub fn npm_commands(out: &Path) -> Vec<String> {
    vec![npm_command(out), npm_sdk_command(out)]
}

/// The Claude Agent SDK version the image pins: `layers/anthropic/sdk/package.json`.
fn sdk_version(sdk_src: &Path) -> Result<String> {
    let text = fs::read_to_string(sdk_src.join("package.json"))
        .with_context(|| format!("read {}/package.json", sdk_src.display()))?;
    let doc: serde_json::Value = serde_json::from_str(&text)?;
    doc["dependencies"]["@anthropic-ai/claude-agent-sdk"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| {
            anyhow!(
                "{}/package.json pins no claude-agent-sdk",
                sdk_src.display()
            )
        })
}

/// The workspace version: `[workspace.package] version` of the root manifest when present,
/// otherwise the version of `crates/apps/server` (the workspace's crates share no common
/// version key today).
fn workspace_version(repo_root: &Path) -> Result<String> {
    let version_of = |path: PathBuf, table: &[&str]| -> Option<String> {
        let text = fs::read_to_string(path).ok()?;
        let doc: toml::Value = toml::from_str(&text).ok()?;
        let mut value = &doc;
        for key in table {
            value = value.get(key)?;
        }
        value.as_str().map(str::to_owned)
    };
    version_of(
        repo_root.join("Cargo.toml"),
        &["workspace", "package", "version"],
    )
    .or_else(|| {
        version_of(
            repo_root.join("crates/apps/server/Cargo.toml"),
            &["package", "version"],
        )
    })
    .ok_or_else(|| anyhow!("no workspace version found under {}", repo_root.display()))
}

fn git_short_commit(repo_root: &Path) -> Option<String> {
    let out = Process::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    (out.status.success() && !text.is_empty()).then(|| text.to_owned())
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("create {}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("read {}", from.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".gitkeep" || name == "node_modules" {
            continue;
        }
        let (src, dst) = (entry.path(), to.join(&name));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&src, &dst)?;
        } else if kind.is_file() {
            fs::copy(&src, &dst).with_context(|| format!("copy {}", src.display()))?;
        } else if kind.is_symlink() {
            // The image's git hooks are symlinks to `dispatch`: keep them (relative targets only).
            let target = fs::read_link(&src)?;
            if target.is_relative() && !target.components().any(|c| c.as_os_str() == "..") {
                std::os::unix::fs::symlink(&target, &dst)
                    .with_context(|| format!("link {}", dst.display()))?;
            }
        }
    }
    Ok(())
}

/// Copies `sdks/agent-plugin` without what the plugins of Wrapt tell an agent: that comes with the
/// plugin.
fn copy_agent_plugin(src: &Path, dst: &Path) -> Result<()> {
    copy_tree(src, dst)?;
    drop_plugin_texts(dst)
}

fn drop_plugin_texts(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry?.path();
        if !path.is_dir() || path.is_symlink() {
            continue;
        }
        if path.file_name().is_some_and(|name| name == PLUGIN_TEXTS) {
            fs::remove_dir_all(&path).with_context(|| format!("remove {}", path.display()))?;
        } else {
            drop_plugin_texts(&path)?;
        }
    }
    Ok(())
}

/// Copies every `<name>/SKILL.md` directory of `src` (when it exists) into `dst`.
fn copy_skills(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    let Ok(entries) = fs::read_dir(src) else {
        return Ok(());
    };
    for entry in entries {
        let path = entry?.path();
        if path.join("SKILL.md").is_file() {
            let name = path
                .file_name()
                .ok_or_else(|| anyhow!("skill without a name"))?;
            copy_tree(&path, &dst.join(name))?;
        }
    }
    Ok(())
}

fn require_dir(path: &Path) -> Result<()> {
    if path.is_dir() {
        Ok(())
    } else {
        bail!(
            "{} is not a directory; run this from a Wrapt checkout",
            path.display()
        )
    }
}

/// Assembles the bundle in `out` from the checkout at `repo_root`. Only copies files; an earlier
/// bundle's managed paths are replaced, `agent-driver/node_modules` is kept.
///
/// # Errors
/// A source is missing or a file cannot be written.
pub fn assemble(repo_root: &Path, out: &Path) -> Result<Assembled> {
    let image = repo_root.join("images/thread");
    let hooks_src = image.join("files/usr/local/lib/wrapt/git-hooks");
    let driver_src = image.join("agent-driver");
    let sdk_src = image.join("layers/anthropic/sdk");
    for dir in [
        &hooks_src,
        &driver_src,
        &sdk_src,
        &repo_root.join(AGENT_PLUGIN),
    ] {
        require_dir(dir)?;
    }

    let version = match git_short_commit(repo_root) {
        Some(commit) => format!("{}+{commit}", workspace_version(repo_root)?),
        None => workspace_version(repo_root)?,
    };

    fs::create_dir_all(out).with_context(|| format!("create {}", out.display()))?;
    for managed in ["hooks", "skills", "plugins", "bin"] {
        let path = out.join(managed);
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
    }
    let driver = out.join("agent-driver");
    for managed in ["src", "package.json", "package-lock.json", "tsconfig.json"] {
        let path = driver.join(managed);
        if path.is_dir() {
            fs::remove_dir_all(&path)?;
        } else if path.exists() {
            fs::remove_file(&path)?;
        }
    }

    let sdk = out.join("agent-sdk");
    for managed in ["package.json", "package-lock.json"] {
        let path = sdk.join(managed);
        if path.exists() {
            fs::remove_file(&path)?;
        }
    }

    fs::write(out.join("VERSION"), format!("{version}\n"))?;
    let agents = out.join("agents");
    fs::create_dir_all(&agents)?;
    fs::write(agents.join("package.json"), agents_package_json(repo_root)?)?;
    copy_tree(&hooks_src, &out.join("hooks"))?;

    let plugins = out.join("plugins");
    if image.join("plugins").is_dir() {
        copy_tree(&image.join("plugins"), &plugins)?;
    } else {
        fs::create_dir_all(&plugins)?;
    }
    copy_agent_plugin(&repo_root.join(AGENT_PLUGIN), &plugins.join("wrapt"))?;

    let company = repo_root.join(COMPANY_SKILLS);
    copy_skills(&company, &out.join("skills/claude"))?;
    copy_skills(&plugins.join("wrapt/skills"), &out.join("skills/codex"))?;
    copy_skills(&company, &out.join("skills/codex"))?;

    let bin = out.join("bin");
    fs::create_dir_all(&bin)?;
    fs::write(bin.join("wrapt"), WP_WRAPPER)?;
    fs::set_permissions(bin.join("wrapt"), fs::Permissions::from_mode(0o755))?;

    fs::create_dir_all(&driver)?;
    copy_tree(&driver_src.join("src"), &driver.join("src"))?;
    for file in ["package.json", "package-lock.json", "tsconfig.json"] {
        let src = driver_src.join(file);
        if src.is_file() {
            fs::copy(&src, driver.join(file))?;
        }
    }

    fs::create_dir_all(&sdk)?;
    for file in ["package.json", "package-lock.json"] {
        fs::copy(sdk_src.join(file), sdk.join(file))
            .with_context(|| format!("copy {}/{file}", sdk_src.display()))?;
    }

    Ok(Assembled {
        out: out.to_path_buf(),
        version,
        deps_missing: !driver.join("node_modules").is_dir()
            || !sdk.join("node_modules").is_dir()
            || !out.join("node/bin/node").is_file()
            || !agents.join("package-lock.json").is_file(),
        sdk_version: sdk_version(&sdk_src)?,
    })
}

/// Runs `npm ci` in the staged agent driver and in `agent-sdk/` (each only when its
/// `node_modules` is missing). Not called by the tests.
///
/// # Errors
/// `npm` cannot run or exits with an error.
pub fn run_npm_ci(out: &Path) -> Result<()> {
    let steps: [(&str, &[&str]); 2] = [
        ("agent-driver", &["ci", "--ignore-scripts"]),
        (
            "agent-sdk",
            &["ci", "--omit=dev", "--omit=optional", "--ignore-scripts"],
        ),
    ];
    for (dir, args) in steps {
        if out.join(dir).join("node_modules").is_dir() {
            continue;
        }
        let status = Process::new("npm")
            .args(args)
            .current_dir(out.join(dir))
            .status()
            .context("run npm")?;
        if !status.success() {
            bail!("npm {} failed in {dir}: {status}", args.join(" "));
        }
    }
    Ok(())
}

/// Makes `agents/package-lock.json` with the bundled npm (`npm install --package-lock-only
/// --ignore-scripts`); nothing is installed. Needs `node/` for the machine running xtask.
///
/// # Errors
/// The bundled npm cannot run or exits with an error.
pub fn run_agents_lock(out: &Path) -> Result<()> {
    // The child runs in `out/agents`, so a relative program path would be resolved there.
    let out = &std::path::absolute(out).with_context(|| format!("resolve {}", out.display()))?;
    let node_bin = out.join("node/bin");
    let npm = node_bin.join("npm");
    if !npm.exists() {
        bail!(
            "{} is missing; the bundled Node.js is not installed",
            npm.display()
        );
    }
    let mut path = std::ffi::OsString::from(&node_bin);
    if let Some(old) = std::env::var_os("PATH") {
        path.push(":");
        path.push(old);
    }
    let status = Process::new(&npm)
        .args(["install", "--package-lock-only", "--ignore-scripts"])
        .env("PATH", path)
        .env("npm_config_update_notifier", "false")
        .current_dir(out.join("agents"))
        .status()
        .context("run the bundled npm")?;
    if !status.success() {
        bail!("npm install --package-lock-only failed in agents: {status}");
    }
    Ok(())
}

/// CLI entry: assembles the bundle for the machine running xtask.
///
/// # Errors
/// As [`run_for`].
pub fn run(repo_root: &Path, out: &Path, with_deps: bool) -> Result<i32> {
    run_for(repo_root, out, with_deps, None)
}

/// CLI entry: assembles the bundle; with `with_deps` downloads the pinned Node.js of `target` (the
/// host when `None`), installs the dependencies and makes the agents lockfile; otherwise prints
/// the commands and returns 1 when something is missing.
///
/// # Errors
/// As [`assemble`], [`install_node`], [`run_npm_ci`] and [`run_agents_lock`].
pub fn run_for(repo_root: &Path, out: &Path, with_deps: bool, target: Option<&str>) -> Result<i32> {
    let out = &std::path::absolute(out).with_context(|| format!("resolve {}", out.display()))?;
    let mut built = assemble(repo_root, out)?;
    println!(
        "assembled {} ({}, Claude Agent SDK {})",
        built.out.display(),
        built.version,
        built.sdk_version
    );
    if with_deps && built.deps_missing {
        let target = match target {
            Some(t) => t.to_owned(),
            None => host_target()?,
        };
        install_node(out, &target)?;
        run_npm_ci(out)?;
        if !out.join("agents/package-lock.json").is_file() {
            run_agents_lock(out)?;
        }
        built = assemble(repo_root, out)?;
    }
    if built.deps_missing {
        println!(
            "Node.js, the agent driver's and the Claude Agent SDK {} dependencies, or the agents lockfile are missing; run with --with-deps, or:",
            built.sdk_version
        );
        for line in npm_commands(out) {
            println!("{line}");
        }
        return Ok(1);
    }
    Ok(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use wrapt_sandbox::host::toolchain::{ToolchainProblem, verify};

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
    }

    /// What `--with-deps` adds: the dependency trees, Node.js and the agents lockfile.
    fn fake_installed(out: &Path) {
        fs::create_dir_all(out.join("agent-driver/node_modules/x")).unwrap();
        fs::create_dir_all(out.join("agent-sdk/node_modules/x")).unwrap();
        fs::create_dir_all(out.join("node/bin")).unwrap();
        fs::write(out.join("node/bin/node"), "").unwrap();
        fs::write(out.join("agents/package-lock.json"), "{}").unwrap();
    }

    #[test]
    fn the_assembled_bundle_passes_the_layout_check_and_reports_missing_dependencies() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("bundle");
        let built = assemble(&repo_root(), &out).unwrap();
        let tc = verify(&out).expect("the layout is accepted");
        assert_eq!(tc.version, built.version);
        assert!(built.version.starts_with("0.1.0"), "{}", built.version);
        assert!(built.deps_missing);
        assert!(!out.join("agent-driver/node_modules").exists());
        assert!(out.join("agent-driver/package-lock.json").is_file());
        assert!(
            out.join("plugins/wrapt/.claude-plugin/plugin.json")
                .is_file()
        );
        assert!(
            out.join("plugins/.claude-plugin/marketplace.json")
                .is_file()
        );
        let mode = fs::metadata(out.join("bin/wrapt"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "bin/wrapt is executable");
        assert!(
            !out.join("skills/codex")
                .read_dir()
                .unwrap()
                .next()
                .is_none()
        );
    }

    /// Every file below `dir`, relative to it.
    fn files_below(dir: &Path) -> Vec<String> {
        fn walk(dir: &Path, at: &str, out: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let rel = format!("{at}{}", entry.file_name().to_string_lossy());
                if entry.path().is_dir() {
                    walk(&entry.path(), &format!("{rel}/"), out);
                } else {
                    out.push(rel);
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, "", &mut out);
        out.sort();
        out
    }

    /// The agents get the skills of the core. What a plugin says is in folders called `plugins` of
    /// `sdks/agent-plugin`, which stay in the repository.
    #[test]
    fn the_bundle_has_the_skills_of_the_core_and_no_text_of_a_plugin() {
        let source = files_below(&repo_root().join("sdks/agent-plugin"));
        for of_a_plugin in [
            "plugins/campaigns/campaigns-plan/SKILL.md",
            "skills/wrapt-writes/plugins/tasks.md",
        ] {
            assert!(source.iter().any(|f| f == of_a_plugin), "{source:?}");
        }
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("bundle");
        assemble(&repo_root(), &out).unwrap();
        let core = ["wrapt-context/SKILL.md", "wrapt-writes/SKILL.md"];
        assert_eq!(files_below(&out.join("skills/codex")), core);
        assert_eq!(files_below(&out.join("plugins/wrapt/skills")), core);
        let plugin = files_below(&out.join("plugins/wrapt"));
        assert!(
            !plugin.iter().any(|f| f.split('/').any(|c| c == "plugins")),
            "{plugin:?}"
        );
        assert!(plugin.contains(&".mcp.json".to_owned()), "{plugin:?}");

        // The check of a release agrees, and sees a text of a plugin that got in after all.
        let check = || {
            let mut report = crate::release_contents::Report::default();
            crate::release_contents::check_agent_texts(&out, &repo_root(), &mut report).unwrap();
            report
        };
        let report = check();
        assert_eq!(report.problems, Vec::<String>::new());
        assert_eq!(report.contents, ["the skills wrapt-context, wrapt-writes"]);
        let late = "plugins/wrapt/plugins/campaigns/campaigns-plan";
        copy_tree(
            &repo_root().join("sdks/agent-plugin/plugins/campaigns/campaigns-plan"),
            &out.join(late),
        )
        .unwrap();
        assert_eq!(
            check().problems,
            [format!(
                "toolchain/{late}/SKILL.md is not a text of the core"
            )]
        );
    }

    #[test]
    fn without_deps_the_command_prints_the_npm_line_and_fails_after_assembling() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("bundle");
        assert_eq!(run(&repo_root(), &out, false).unwrap(), 1);
        assert!(
            verify(&out).is_ok(),
            "the bundle is assembled before the failure"
        );
        assert_eq!(
            npm_command(&out),
            format!(
                "cd {}/agent-driver && npm ci --ignore-scripts",
                out.display()
            )
        );
    }

    #[test]
    fn installed_dependencies_survive_a_second_assembly_and_end_the_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("bundle");
        assemble(&repo_root(), &out).unwrap();
        fake_installed(&out);
        let again = assemble(&repo_root(), &out).unwrap();
        assert!(!again.deps_missing);
        assert!(out.join("agents/package-lock.json").is_file());
        assert_eq!(run(&repo_root(), &out, false).unwrap(), 0);
    }

    #[test]
    fn a_partial_bundle_fails_the_layout_check_with_the_missing_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("bundle");
        assemble(&repo_root(), &out).unwrap();
        fs::remove_file(out.join("bin/wrapt")).unwrap();
        let problems = verify(&out).unwrap_err();
        assert!(
            problems.iter().any(|p| matches!(
                p,
                ToolchainProblem::Missing {
                    what: "wp wrapper",
                    ..
                }
            )),
            "{problems:?}"
        );
    }

    #[test]
    fn every_git_hook_name_of_the_image_reaches_the_bundle() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("bundle");
        assemble(&repo_root(), &out).unwrap();
        let src = repo_root().join("images/thread/files/usr/local/lib/wrapt/git-hooks");
        let mut seen = 0;
        for entry in fs::read_dir(&src).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let staged = out.join("hooks").join(&name);
            assert!(staged.exists(), "{name:?} is missing from hooks/");
            let mode = fs::metadata(&staged).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "{name:?} is executable");
            seen += 1;
        }
        assert!(seen > 2, "the image has several hook names");
        assert!(out.join("hooks/commit-msg").exists());
        assert!(out.join("hooks/pre-push").exists());
    }

    #[test]
    fn the_pinned_anthropic_sdk_is_staged_and_its_install_command_is_printed() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("bundle");
        let built = assemble(&repo_root(), &out).unwrap();
        let pin =
            fs::read_to_string(repo_root().join("images/thread/layers/anthropic/sdk/package.json"))
                .unwrap();
        let doc: serde_json::Value = serde_json::from_str(&pin).unwrap();
        let want = doc["dependencies"]["@anthropic-ai/claude-agent-sdk"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(built.sdk_version, want);
        let staged: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(out.join("agent-sdk/package.json")).unwrap())
                .unwrap();
        assert_eq!(
            staged["dependencies"]["@anthropic-ai/claude-agent-sdk"],
            want.as_str()
        );
        assert!(out.join("agent-sdk/package-lock.json").is_file());
        let commands = npm_commands(&out);
        assert_eq!(commands.len(), 2, "{commands:?}");
        assert!(commands[0].contains("agent-driver"), "{commands:?}");
        assert!(
            commands[1].contains("agent-sdk")
                && commands[1].contains("npm ci --omit=dev --omit=optional --ignore-scripts"),
            "{commands:?}"
        );
        assert!(built.deps_missing);
    }

    #[test]
    fn the_staged_driver_resolves_the_sdk_beside_the_bundle() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("bundle");
        assemble(&repo_root(), &out).unwrap();
        let loader = fs::read_to_string(out.join("agent-driver/src/claude-sdk.ts")).unwrap();
        assert!(loader.contains("WRAPT_AGENT_SDK_DIR"));
        assert!(loader.contains("agent-sdk"));
    }

    #[test]
    fn both_dependency_trees_are_needed_to_end_the_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("bundle");
        assemble(&repo_root(), &out).unwrap();
        fs::create_dir_all(out.join("agent-driver/node_modules/x")).unwrap();
        assert!(assemble(&repo_root(), &out).unwrap().deps_missing);
        fs::create_dir_all(out.join("agent-sdk/node_modules/x")).unwrap();
        assert!(
            assemble(&repo_root(), &out).unwrap().deps_missing,
            "Node.js and the agents lockfile are still missing"
        );
        fake_installed(&out);
        assert!(!assemble(&repo_root(), &out).unwrap().deps_missing);
    }

    #[test]
    fn a_checkout_without_the_image_sources_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(assemble(tmp.path(), &tmp.path().join("out")).is_err());
    }

    // ---- OV3 G5a (T14) ----

    fn fake_exe(dir: &Path, name: &str, label: &str) {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\necho \"{label} $*\"\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Runs the wrapper installed in `self_dir` with `PATH` = `path_dirs` (then the system dirs).
    fn run_wrapper(
        self_dir: &Path,
        path_dirs: &[&Path],
        wp_bin: Option<&Path>,
    ) -> (i32, String, String) {
        fs::create_dir_all(self_dir).unwrap();
        let wrapper = self_dir.join("wrapt");
        fs::write(&wrapper, WP_WRAPPER).unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        let mut path: Vec<String> = path_dirs.iter().map(|d| d.display().to_string()).collect();
        path.push("/usr/bin:/bin".into());
        let mut cmd = Process::new("sh");
        cmd.arg(&wrapper)
            .arg("--flag")
            .env_clear()
            .env("PATH", path.join(":"));
        if let Some(bin) = wp_bin {
            cmd.env("WRAPT_WP_BIN", bin);
        }
        let out = cmd.output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).trim().to_owned(),
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        )
    }

    #[test]
    fn the_wrapper_prefers_wrapt_over_wp_even_when_wp_comes_first_on_path() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        fake_exe(&a, "wp", "wp");
        fake_exe(&b, "wrapt", "wrapt");
        let (code, out, _) = run_wrapper(&tmp.path().join("self"), &[&a, &b], None);
        assert_eq!((code, out.as_str()), (0, "wrapt --flag"));
    }

    #[test]
    fn the_wrapper_falls_back_to_wp_only_when_no_wrapt_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        fake_exe(&a, "wp", "wp");
        let (code, out, _) = run_wrapper(&tmp.path().join("self"), &[&a], None);
        assert_eq!((code, out.as_str()), (0, "wp --flag"));
    }

    #[test]
    fn the_wrapper_skips_its_own_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let (own, a) = (tmp.path().join("self"), tmp.path().join("a"));
        fake_exe(&a, "wp", "wp");
        // `self/wrapt` is the wrapper itself and is on PATH: it must not call itself.
        let (code, out, _) = run_wrapper(&own, &[&own, &a], None);
        assert_eq!((code, out.as_str()), (0, "wp --flag"));
    }

    #[test]
    fn the_wrapper_honours_wrapt_wp_bin_first_and_names_wrapt_when_nothing_is_found() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, bundled) = (tmp.path().join("a"), tmp.path().join("bundled"));
        fake_exe(&a, "wrapt", "path-wrapt");
        fake_exe(&bundled, "wrapt", "bundled");
        let (code, out, _) = run_wrapper(
            &tmp.path().join("self"),
            &[&a],
            Some(&bundled.join("wrapt")),
        );
        assert_eq!((code, out.as_str()), (0, "bundled --flag"));
        let (code, out, err) = run_wrapper(&tmp.path().join("self2"), &[], None);
        assert_eq!((code, out.as_str()), (127, ""));
        assert!(err.contains("wrapt binary was not found"), "{err}");
        assert!(err.contains("WRAPT_WP_BIN"), "{err}");
    }

    #[test]
    fn the_agents_package_json_pins_the_image_versions_exactly() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("bundle");
        assemble(&repo_root(), &out).unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(out.join("agents/package.json")).unwrap())
                .unwrap();
        let deps = doc["dependencies"].as_object().unwrap();
        assert_eq!(deps.len(), 3, "{deps:?}");
        let image = repo_root().join("images/thread");
        let first_tool = |layer: &str| {
            let path = image.join("layers").join(layer).join("harness.json");
            let harness: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            harness["harness"]["tools"][0]["version"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let (claude, opencode) = (first_tool("anthropic"), first_tool("upstream"));
        let versions: toml::Table = fs::read_to_string(image.join("versions.toml"))
            .unwrap()
            .parse()
            .unwrap();
        let codex = versions["tools"]["codex"]["version"].as_str().unwrap();
        assert_eq!(deps["@anthropic-ai/claude-code"], claude);
        assert_eq!(deps["@openai/codex"], codex);
        assert_eq!(deps["@opencode/cli"], opencode);
        for v in deps.values() {
            assert!(
                semver::Version::parse(v.as_str().unwrap()).is_ok(),
                "{v} is not an exact version"
            );
        }
        // The bundle never carries the CLIs themselves (ADR-0114 D7).
        assert!(!out.join("agents/node_modules").exists());
        assert!(
            !out.join("agents/package-lock.json").exists(),
            "the lockfile is --with-deps only"
        );
        assert!(verify(&out).is_ok(), "the layout check still passes");
    }

    #[test]
    fn the_node_pin_is_the_images_version_with_a_digest_for_every_platform() {
        let pin = node_pin().unwrap();
        let versions: toml::Table =
            fs::read_to_string(repo_root().join("images/thread/versions.toml"))
                .unwrap()
                .parse()
                .unwrap();
        assert_eq!(
            pin.version,
            versions["mise"]["node_default"].as_str().unwrap(),
            "xtask/node-pins.toml follows the thread image"
        );
        for platform in ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64"] {
            let sha = &pin.sha256[platform];
            assert!(
                sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()),
                "{platform}"
            );
        }
        assert_eq!(
            node_platform("aarch64-apple-darwin").unwrap(),
            "darwin-arm64"
        );
        assert_eq!(node_platform("x86_64-apple-darwin").unwrap(), "darwin-x64");
        assert_eq!(
            node_platform("aarch64-unknown-linux-gnu").unwrap(),
            "linux-arm64"
        );
        assert_eq!(
            node_platform("x86_64-unknown-linux-gnu").unwrap(),
            "linux-x64"
        );
        assert!(node_platform("x86_64-pc-windows-msvc").is_err());
    }

    /// A tiny fake Node.js archive: `node-v0.0.0-linux-x64/bin/{node,npm}`.
    fn fake_node_tarball(dir: &Path) -> PathBuf {
        let top = dir.join("src/node-v0.0.0-linux-x64");
        fake_exe(&top.join("bin"), "node", "node");
        fake_exe(&top.join("bin"), "npm", "npm");
        let tarball = dir.join("node.tar.gz");
        let status = Process::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(dir.join("src"))
            .arg("node-v0.0.0-linux-x64")
            .status()
            .unwrap();
        assert!(status.success());
        tarball
    }

    #[test]
    fn a_node_tarball_with_a_wrong_checksum_is_refused_and_a_right_one_is_unpacked() {
        let tmp = tempfile::tempdir().unwrap();
        let tarball = fake_node_tarball(tmp.path());
        let out = tmp.path().join("bundle");
        let wrong = "0".repeat(64);
        let err = install_node_tarball(&out, &tarball, &wrong).unwrap_err();
        assert!(format!("{err:#}").contains("checksum mismatch"), "{err:#}");
        assert!(
            !out.join("node").exists(),
            "nothing is unpacked after a refusal"
        );

        let right = sha256_hex(&tarball).unwrap();
        install_node_tarball(&out, &tarball, &right).unwrap();
        let mode = fs::metadata(out.join("node/bin/node"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o111,
            0o111,
            "the top directory is stripped and node is executable"
        );
        assert!(out.join("node/bin/npm").is_file());
    }

    #[test]
    fn without_deps_the_node_download_never_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("bundle");
        assert_eq!(
            run_for(&repo_root(), &out, false, Some("x86_64-unknown-linux-gnu")).unwrap(),
            1
        );
        assert!(!out.join("node").exists());
    }

    #[test]
    fn the_agents_lockfile_is_made_when_the_bundle_dir_is_a_relative_path() {
        // The release workflow passes a relative `--out`; the child's new working directory must
        // not change which npm it runs.
        let tmp = tempfile::tempdir_in(".").unwrap();
        let out = tmp.path().join("bundle");
        fs::create_dir_all(out.join("node/bin")).unwrap();
        fs::create_dir_all(out.join("agents")).unwrap();
        let npm = out.join("node/bin/npm");
        fs::write(&npm, "#!/bin/sh\necho '{}' > package-lock.json\n").unwrap();
        fs::set_permissions(&npm, fs::Permissions::from_mode(0o755)).unwrap();
        let relative = out
            .strip_prefix(std::env::current_dir().unwrap())
            .map_or_else(|_| out.clone(), Path::to_path_buf);
        assert!(relative.is_relative(), "{}", relative.display());
        run_agents_lock(&relative).unwrap();
        assert!(out.join("agents/package-lock.json").is_file());
    }
}
