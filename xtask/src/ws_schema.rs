//! `xtask ws-schema [--check]` (KR8 plan D4): export the realtime protocol's JSON Schema, or
//! verify the committed copy is current.
//!
//! The document is printed by `crates/platform/realtime/examples/ws_schema.rs`, so xtask itself
//! stays free of the realtime crate's dependencies: it runs the example as a child process (as
//! `xtask openapi` does), captures stdout and writes or compares it. The build needs no
//! database; the committed `.sqlx` data is used by dependencies that have query macros.
//! `@wrapt/api-client`'s drift test reads the committed file.

use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::db::Invocation;
use crate::metadata;

/// The exported document, relative to the workspace root.
pub const PATH: &str = "crates/platform/realtime/ws-schema.json";

/// Environment of the child build: the committed query data, never a database.
pub const CHILD_ENV: [(&str, &str); 1] = [("SQLX_OFFLINE", "true")];

/// `cargo run --quiet --locked -p wrapt-realtime --example ws_schema` in `root`.
#[must_use]
pub fn invocation(root: &Path, cargo: &str) -> Invocation {
    Invocation {
        program: cargo.to_string(),
        args: [
            "run",
            "--quiet",
            "--locked",
            "-p",
            "wrapt-realtime",
            "--example",
            "ws_schema",
        ]
        .map(str::to_string)
        .to_vec(),
        dir: root.to_path_buf(),
    }
}

/// The text with exactly one final newline.
fn normalized(text: &str) -> String {
    if text.ends_with('\n') {
        text.to_string()
    } else {
        format!("{text}\n")
    }
}

/// Compares the committed text (`None` when the file is missing) with a fresh render.
///
/// # Errors
/// The message to show: the file is missing or stale, and what to run.
pub fn check_text(committed: Option<&str>, fresh: &str) -> std::result::Result<(), String> {
    let fresh = normalized(fresh);
    match committed {
        Some(current) if current == fresh => Ok(()),
        Some(current) => {
            let line = current
                .lines()
                .zip(fresh.lines())
                .position(|(a, b)| a != b)
                .map_or_else(
                    || current.lines().count().min(fresh.lines().count()) + 1,
                    |n| n + 1,
                );
            Err(format!(
                "{PATH} is out of date (first difference at line {line}); run `cargo xtask ws-schema` and commit the result"
            ))
        }
        None => Err(format!(
            "{PATH} does not exist; run `cargo xtask ws-schema` and commit the result"
        )),
    }
}

/// Writes (or with `check`, verifies) the document under `root`; `generate` produces its text.
///
/// # Errors
/// When `generate` fails or the file cannot be written; a stale file under `check` is exit
/// code 1, not an error.
pub fn run_with(
    root: &Path,
    check: bool,
    generate: impl FnOnce() -> Result<String>,
) -> Result<i32> {
    let fresh = normalized(&generate()?);
    let path = root.join(PATH);
    if check {
        let committed = fs::read_to_string(&path).ok();
        return Ok(match check_text(committed.as_deref(), &fresh) {
            Ok(()) => {
                println!("ws-schema: {PATH} is up to date");
                0
            }
            Err(message) => {
                eprintln!("error: {message}");
                1
            }
        });
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    fs::write(&path, &fresh).with_context(|| format!("writing {}", path.display()))?;
    println!("wrote {PATH}");
    Ok(0)
}

/// Runs the example and returns what it printed.
fn print_document(inv: &Invocation) -> Result<String> {
    println!(
        "==> {} {} (in {})",
        inv.program,
        inv.args.join(" "),
        inv.dir.display()
    );
    let output = crate::cargo_env::scrub(&mut Command::new(&inv.program))
        .args(&inv.args)
        .envs(CHILD_ENV)
        .current_dir(&inv.dir)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("starting {}", inv.program))?;
    if !output.status.success() {
        bail!("the ws_schema example failed ({})", output.status);
    }
    String::from_utf8(output.stdout).context("the ws_schema example printed non-UTF-8 text")
}

/// `cargo xtask ws-schema [--check]`.
///
/// # Errors
/// When the workspace cannot be read, the example cannot be built or run, or the file cannot be
/// written.
pub fn run(manifest_path: Option<&Path>, check: bool) -> Result<i32> {
    let root = metadata::load(manifest_path)?.root;
    let cargo: OsString = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let inv = invocation(&root, &cargo.to_string_lossy());
    run_with(&root, check, || print_document(&inv))
}
