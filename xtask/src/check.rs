//! `xtask check`: the local lint and test sequence (ADR-0010 implementation notes).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};

use crate::{arch_check, conformance, db};

/// What is installed and configured; decides which steps run.
#[derive(Debug, Clone, Copy)]
pub struct ToolEnv {
    /// `cargo nextest` is installed.
    pub nextest: bool,
    /// `cargo deny` is installed.
    pub deny: bool,
    /// `cargo hakari` is installed.
    pub hakari: bool,
    /// `squawk` is installed.
    pub squawk: bool,
    /// `deny.toml` exists in the workspace root.
    pub deny_toml: bool,
    /// `.config/hakari.toml` exists in the workspace root.
    pub hakari_toml: bool,
    /// `.squawk.toml` exists in the workspace root.
    pub squawk_toml: bool,
}

/// What a step does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Run `cargo <args>`.
    Cargo(Vec<String>),
    /// Run arch-check in-process on the workspace at the step's directory.
    ArchCheck,
    /// Run module-conformance in-process on the workspace at the step's directory.
    ModuleConformance,
    /// Verify the committed `refs-grammar.json` in-process on the workspace at the step's directory.
    RefsGrammar,
    /// Verify the committed OpenAPI document by building and running the export example.
    Openapi,
    /// Verify the committed realtime protocol schema by building and running the export example.
    WsSchema,
    /// Run squawk over every migration in the step's directory.
    Squawk,
    /// Not run; the reason is printed.
    Skip(String),
}

/// One step of the sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Short name shown in the output.
    pub name: String,
    /// What to do.
    pub action: Action,
    /// Working directory: the workspace root.
    pub dir: PathBuf,
    /// Extra message printed before the step (for example a fallback notice).
    pub note: Option<String>,
}

fn cargo(root: &Path, name: &str, args: &[&str]) -> Step {
    Step {
        dir: root.to_path_buf(),
        name: name.to_string(),
        action: Action::Cargo(args.iter().map(|a| (*a).to_string()).collect()),
        note: None,
    }
}

fn skip(root: &Path, name: &str, reason: String) -> Step {
    Step {
        dir: root.to_path_buf(),
        name: name.to_string(),
        action: Action::Skip(reason),
        note: None,
    }
}

/// An external tool step, skipped with a clear message when it cannot run yet.
fn external(
    root: &Path,
    name: &str,
    tool: &str,
    installed: bool,
    config: &str,
    config_exists: bool,
    args: &[&str],
) -> Step {
    if !installed {
        skip(
            root,
            name,
            format!("cargo {tool} is not installed (cargo install --locked cargo-{tool})"),
        )
    } else if !config_exists {
        skip(
            root,
            name,
            format!("{config} not found in {}", root.display()),
        )
    } else {
        cargo(root, name, args)
    }
}

/// The squawk step, skipped with a message when squawk or its config is missing.
fn squawk_step(root: &Path, env: &ToolEnv) -> Step {
    if !env.squawk {
        skip(
            root,
            "squawk",
            "squawk is not installed (`cargo xtask squawk` prints how to install it)".to_string(),
        )
    } else if !env.squawk_toml {
        skip(
            root,
            "squawk",
            format!(".squawk.toml not found in {}", root.display()),
        )
    } else {
        Step {
            dir: root.to_path_buf(),
            name: "squawk".to_string(),
            action: Action::Squawk,
            note: None,
        }
    }
}

/// The ordered sequence for the given tool environment.
#[must_use]
pub fn plan(env: &ToolEnv, root: &Path) -> Vec<Step> {
    let tests = if env.nextest {
        cargo(
            root,
            "tests",
            &["nextest", "run", "--workspace", "--locked"],
        )
    } else {
        Step {
            note: Some(
                "cargo-nextest is not installed; falling back to `cargo test` \
                 (install it: cargo install --locked cargo-nextest)"
                    .to_string(),
            ),
            ..cargo(root, "tests", &["test", "--workspace", "--locked"])
        }
    };
    vec![
        cargo(root, "fmt", &["fmt", "--all", "--check"]),
        cargo(
            root,
            "clippy",
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--locked",
                "--",
                "-D",
                "warnings",
            ],
        ),
        // The build without our plugins.
        cargo(
            root,
            "clippy (core build)",
            &[
                "clippy",
                "-p",
                "wrapt-app",
                "-p",
                "wrapt-server",
                "-p",
                "wrapt-worker",
                "--no-default-features",
                "--all-targets",
                "--locked",
                "--",
                "-D",
                "warnings",
            ],
        ),
        tests,
        cargo(
            root,
            "doctests",
            &["test", "--doc", "--workspace", "--locked"],
        ),
        Step {
            dir: root.to_path_buf(),
            name: "arch-check".to_string(),
            action: Action::ArchCheck,
            note: None,
        },
        Step {
            dir: root.to_path_buf(),
            name: "module-conformance".to_string(),
            action: Action::ModuleConformance,
            note: None,
        },
        Step {
            dir: root.to_path_buf(),
            name: "refs-grammar".to_string(),
            action: Action::RefsGrammar,
            note: None,
        },
        Step {
            dir: root.to_path_buf(),
            name: "openapi".to_string(),
            action: Action::Openapi,
            note: None,
        },
        Step {
            dir: root.to_path_buf(),
            name: "ws-schema".to_string(),
            action: Action::WsSchema,
            note: None,
        },
        squawk_step(root, env),
        external(
            root,
            "deny",
            "deny",
            env.deny,
            "deny.toml",
            env.deny_toml,
            &["deny", "check"],
        ),
        external(
            root,
            "hakari generate",
            "hakari",
            env.hakari,
            ".config/hakari.toml",
            env.hakari_toml,
            &["hakari", "generate", "--diff"],
        ),
        external(
            root,
            "hakari manage-deps",
            "hakari",
            env.hakari,
            ".config/hakari.toml",
            env.hakari_toml,
            &["hakari", "manage-deps", "--dry-run"],
        ),
        external(
            root,
            "hakari verify",
            "hakari",
            env.hakari,
            ".config/hakari.toml",
            env.hakari_toml,
            &["hakari", "verify"],
        ),
    ]
}

fn cargo_bin() -> OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into())
}

fn tool_installed(subcommand: &str) -> bool {
    crate::cargo_env::scrub(&mut Command::new(cargo_bin()))
        .args([subcommand, "--version"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Inspect the machine and the workspace root.
#[must_use]
pub fn detect(root: &Path) -> ToolEnv {
    ToolEnv {
        nextest: tool_installed("nextest"),
        deny: tool_installed("deny"),
        hakari: tool_installed("hakari"),
        squawk: db::squawk_installed(),
        deny_toml: root.join("deny.toml").is_file(),
        hakari_toml: root.join(".config/hakari.toml").is_file(),
        squawk_toml: root.join(".squawk.toml").is_file(),
    }
}

/// The workspace root, from `cargo metadata` of the current directory.
fn workspace_root() -> Result<PathBuf> {
    let metadata = cargo_metadata::MetadataCommand::new()
        .no_deps()
        .exec()
        .context("cargo metadata failed")?;
    Ok(PathBuf::from(metadata.workspace_root.as_std_path()))
}

/// Run the whole sequence in the workspace root, stopping at the first failure.
///
/// # Errors
/// Fails when a command cannot be started; a failing step returns exit code 1.
pub fn run() -> Result<i32> {
    let root = workspace_root()?;
    for step in plan(&detect(&root), &root) {
        if let Some(note) = &step.note {
            println!("note: {note}");
        }
        let manifest = step.dir.join("Cargo.toml");
        let code = match &step.action {
            Action::Skip(reason) => {
                println!("==> {}: skipped ({reason})", step.name);
                continue;
            }
            Action::Cargo(args) => {
                println!("==> {}: cargo {}", step.name, args.join(" "));
                let status = crate::cargo_env::scrub(&mut Command::new(cargo_bin()))
                    .args(args)
                    .current_dir(&step.dir)
                    .status()
                    .with_context(|| format!("starting cargo for step {}", step.name))?;
                i32::from(!status.success())
            }
            Action::ArchCheck => {
                println!("==> {}", step.name);
                arch_check::run(Some(&manifest))?
            }
            Action::ModuleConformance => {
                println!("==> {}", step.name);
                conformance::run(Some(&manifest))?
            }
            Action::RefsGrammar => {
                println!("==> {}", step.name);
                crate::refs_grammar::run(Some(&manifest), true)?
            }
            Action::Openapi => {
                println!("==> {}", step.name);
                crate::openapi::run(Some(&manifest), true)?
            }
            Action::WsSchema => {
                println!("==> {}", step.name);
                crate::ws_schema::run(Some(&manifest), true)?
            }
            Action::Squawk => {
                println!("==> {}", step.name);
                db::squawk_in(&step.dir)?
            }
        };
        if code != 0 {
            println!("check: failed at step `{}`", step.name);
            return Ok(1);
        }
    }
    println!("check: ok");
    Ok(0)
}
