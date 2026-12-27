//! `xtask openapi [--check]` (KR7 plan D13, KR10a D17): export the OpenAPI documents, or verify
//! the committed copies are current.
//!
//! There are two documents: the widgets fixture API's (printed by
//! `crates/platform/http/examples/openapi.rs`, which links the fixture through a dev-dependency;
//! KR7's tests validate against it) and the server's (printed by `wrapt-server openapi`, which
//! builds it from code alone). xtask itself stays free of axum and sqlx: it runs each as a child
//! process (like `db migrate` does with the testkit binary), captures stdout and writes or
//! compares it. The builds need no database and no configuration; the committed `.sqlx` data is
//! used.

use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::db::Invocation;
use crate::metadata;

/// The widgets fixture's document, relative to the workspace root.
pub const PATH: &str = "crates/fixtures/widgets/openapi.json";

/// The server's document, relative to the workspace root.
pub const SERVER_PATH: &str = "crates/apps/server/openapi.json";

/// Environment of the child build: the committed query data, never a database.
pub const CHILD_ENV: [(&str, &str); 1] = [("SQLX_OFFLINE", "true")];

/// One of the exported documents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The widgets fixture API's document.
    Fixture,
    /// The server's document.
    Server,
}

impl Target {
    /// Every document, in the order they are written and checked.
    pub const ALL: [Self; 2] = [Self::Fixture, Self::Server];

    /// Where the document is committed, relative to the workspace root.
    #[must_use]
    pub const fn path(self) -> &'static str {
        match self {
            Self::Fixture => PATH,
            Self::Server => SERVER_PATH,
        }
    }
}

/// `cargo run --quiet --locked -p wrapt-http --example openapi` in `root`.
#[must_use]
pub fn invocation(root: &Path, cargo: &str) -> Invocation {
    Invocation {
        program: cargo.to_string(),
        args: [
            "run",
            "--quiet",
            "--locked",
            "-p",
            "wrapt-http",
            "--example",
            "openapi",
        ]
        .map(str::to_string)
        .to_vec(),
        dir: root.to_path_buf(),
    }
}

/// `cargo run --quiet --locked -p wrapt-server -- openapi` in `root`.
#[must_use]
pub fn server_invocation(root: &Path, cargo: &str) -> Invocation {
    Invocation {
        program: cargo.to_string(),
        args: [
            "run",
            "--quiet",
            "--locked",
            "-p",
            "wrapt-server",
            "--",
            "openapi",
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

/// Compares the committed text of the document at `path` (`None` when the file is missing) with
/// a fresh render.
///
/// # Errors
/// The message to show: the file is missing or stale, and what to run.
pub fn check_text(
    path: &str,
    committed: Option<&str>,
    fresh: &str,
) -> std::result::Result<(), String> {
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
                "{path} is out of date (first difference at line {line}); run `cargo xtask openapi` and commit the result"
            ))
        }
        None => Err(format!(
            "{path} does not exist; run `cargo xtask openapi` and commit the result"
        )),
    }
}

/// Writes (or with `check`, verifies) every document under `root`; `generate` produces the text
/// of one. Every document is generated before anything is written, and `check` reports every
/// stale document, not only the first.
///
/// # Errors
/// When `generate` fails or a file cannot be written; a stale file under `check` is exit code 1,
/// not an error.
pub fn run_with(
    root: &Path,
    check: bool,
    mut generate: impl FnMut(Target) -> Result<String>,
) -> Result<i32> {
    let mut fresh = Vec::new();
    for target in Target::ALL {
        fresh.push((target, normalized(&generate(target)?)));
    }
    if check {
        let mut stale = false;
        for (target, text) in &fresh {
            let committed = fs::read_to_string(root.join(target.path())).ok();
            match check_text(target.path(), committed.as_deref(), text) {
                Ok(()) => println!("openapi: {} is up to date", target.path()),
                Err(message) => {
                    eprintln!("error: {message}");
                    stale = true;
                }
            }
        }
        return Ok(i32::from(stale));
    }
    for (target, text) in &fresh {
        let path = root.join(target.path());
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
        println!("wrote {}", target.path());
    }
    Ok(0)
}

/// Runs the child and returns what it printed.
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
        bail!("the openapi export failed ({})", output.status);
    }
    String::from_utf8(output.stdout).context("the openapi export printed non-UTF-8 text")
}

/// `cargo xtask openapi [--check]`.
///
/// # Errors
/// When the workspace cannot be read, a document cannot be built or printed, or a file cannot be
/// written.
pub fn run(manifest_path: Option<&Path>, check: bool) -> Result<i32> {
    let root = metadata::load(manifest_path)?.root;
    let cargo: OsString = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let fixture = invocation(&root, &cargo.to_string_lossy());
    let server = server_invocation(&root, &cargo.to_string_lossy());
    run_with(&root, check, |target| match target {
        Target::Fixture => print_document(&fixture),
        Target::Server => print_document(&server),
    })
}
