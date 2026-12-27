//! `xtask squawk`, `xtask db migrate` and `xtask sqlx-prepare` (KR2 plan, section 5.5, D13, D14).
//!
//! Each command is split into a pure builder, which returns the [`Invocation`] to run and is
//! tested without squawk, sqlx-cli or a database, and a thin runner. Database URLs come from the
//! environment (`DATABASE_URL`) and are never put on a command line; xtask links neither sqlx
//! nor tokio (D14).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::metadata;
use crate::migrations;

/// The squawk release the repository is checked with (plan D7).
const SQUAWK_VERSION: &str = "2.70.0";
/// The sqlx-cli install command (plan D13).
const SQLX_CLI_INSTALL: &str = "cargo install --locked sqlx-cli@0.9.0 --no-default-features --features postgres,rustls,sqlx-toml";

/// Query macros of sqlx whose offline data `cargo sqlx prepare` collects.
const QUERY_MACROS: &[&str] = &[
    "query",
    "query_as",
    "query_scalar",
    "query_file",
    "query_file_as",
    "query_file_scalar",
    "query_unchecked",
    "query_as_unchecked",
    "query_scalar_unchecked",
    "query_file_unchecked",
    "query_file_as_unchecked",
    "query_file_scalar_unchecked",
];

/// A command to run. The environment is inherited, so `DATABASE_URL` never appears here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    /// The program to start.
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// The working directory.
    pub dir: PathBuf,
}

impl Invocation {
    fn display(&self) -> String {
        format!("{} {}", self.program, self.args.join(" "))
    }
}

fn cargo_program() -> String {
    std::env::var_os("CARGO")
        .unwrap_or_else(|| OsString::from("cargo"))
        .to_string_lossy()
        .into_owned()
}

fn run_invocation(inv: &Invocation) -> Result<i32> {
    run_invocation_with_env(inv, &[])
}

fn run_invocation_with_env(inv: &Invocation, env: &[(&str, &str)]) -> Result<i32> {
    println!("==> {} (in {})", inv.display(), inv.dir.display());
    let status = crate::cargo_env::scrub(&mut Command::new(&inv.program))
        .args(&inv.args)
        .envs(env.iter().copied())
        .current_dir(&inv.dir)
        .status()
        .with_context(|| format!("starting {}", inv.program))?;
    Ok(i32::from(!status.success()))
}

fn works(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Is `squawk` on `PATH`?
#[must_use]
pub fn squawk_installed() -> bool {
    works("squawk", &["--version"])
}

/// Is `cargo sqlx` (sqlx-cli) installed?
#[must_use]
pub fn sqlx_cli_installed() -> bool {
    works(&cargo_program(), &["sqlx", "--version"])
}

fn require_database_url(value: Option<&str>) -> Result<()> {
    if value.is_none_or(|v| v.trim().is_empty()) {
        bail!(
            "DATABASE_URL is not set. Export it in the environment (for example `export \
             DATABASE_URL=postgres://harness:<password>@127.0.0.1:5432/wrapt`); xtask never \
             takes a database URL on the command line, so secrets stay out of shell history"
        );
    }
    Ok(())
}

// ---- squawk ----

/// The message shown when squawk is missing.
#[must_use]
pub fn squawk_install_hint() -> String {
    format!(
        "squawk is not installed. Install squawk {SQUAWK_VERSION}: download the binary for your \
         platform from https://github.com/sbdchd/squawk/releases/tag/v{SQUAWK_VERSION}, make it \
         executable and put it on PATH (or `npm install --global squawk-cli@{SQUAWK_VERSION}`)"
    )
}

fn collect_migrations(dir: &Path, rel: &str, out: &mut Vec<String>) {
    // A ClickHouse schema crate's migrations are not Postgres SQL.
    if dir.join("clickhouse.toml").is_file() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let child = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if kind.is_dir() {
            if name != "target" && name != "node_modules" {
                collect_migrations(&entry.path(), &child, out);
            }
        } else if kind.is_file()
            && name.ends_with(".sql")
            && rel.rsplit('/').next() == Some("migrations")
        {
            out.push(child);
        }
    }
}

/// Every `crates/**/migrations/*.sql` and every `*.sql` in a directory the order file declares
/// (`<path>/<migrations>`, such as `crates/platform/events/migrations-audit`), relative to
/// `root`, sorted and unique.
#[must_use]
pub fn squawk_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    collect_migrations(&root.join("crates"), "crates", &mut files);
    // An unreadable or malformed order file is arch-check's to report; squawk still lints what
    // it can find by name.
    if let Ok(Some(entries)) = migrations::load_entries(root) {
        for e in entries {
            let rel = format!("{}/{}", e.path, e.migrations);
            let Ok(dir) = fs::read_dir(root.join(&rel)) else {
                continue;
            };
            for f in dir.flatten() {
                let name = f.file_name().to_string_lossy().into_owned();
                if name.ends_with(".sql") && f.file_type().is_ok_and(|t| t.is_file()) {
                    files.push(format!("{rel}/{name}"));
                }
            }
        }
    }
    files.sort();
    files.dedup();
    files
}

/// `squawk --config .squawk.toml <files>`.
#[must_use]
pub fn squawk_invocation(root: &Path, files: &[String]) -> Invocation {
    let mut args = vec!["--config".to_string(), ".squawk.toml".to_string()];
    args.extend(files.iter().cloned());
    Invocation {
        program: "squawk".to_string(),
        args,
        dir: root.to_path_buf(),
    }
}

/// The squawk run for the workspace at `root`; `None` when there is no migration to check.
///
/// # Errors
/// When `.squawk.toml` is missing.
pub fn squawk_plan(root: &Path) -> Result<Option<Invocation>> {
    if !root.join(".squawk.toml").is_file() {
        bail!(
            ".squawk.toml not found in {}; squawk needs the repository config (pg_version = \
             \"17.0\", assume_in_transaction = true)",
            root.display()
        );
    }
    let files = squawk_files(root);
    Ok((!files.is_empty()).then(|| squawk_invocation(root, &files)))
}

/// Run squawk over every migration.
///
/// # Errors
/// When squawk is not installed, the config is missing, or squawk cannot start.
pub fn squawk(manifest_path: Option<&Path>) -> Result<i32> {
    let root = metadata::load(manifest_path)?.root;
    squawk_in(&root)
}

/// Run squawk in the workspace at `root`.
///
/// # Errors
/// See [`squawk`].
pub fn squawk_in(root: &Path) -> Result<i32> {
    let Some(inv) = squawk_plan(root)? else {
        println!("squawk: no migrations found, nothing to check");
        return Ok(0);
    };
    if !squawk_installed() {
        bail!("{}", squawk_install_hint());
    }
    run_invocation(&inv)
}

// ---- db migrate ----

/// `cargo run -q --locked -p wrapt-testkit -- migrate [--create-database]` in `root`.
///
/// # Errors
/// When `database_url` (the value of `DATABASE_URL`) is missing or empty.
pub fn db_migrate_invocation(
    root: &Path,
    create_database: bool,
    database_url: Option<&str>,
    cargo: &str,
) -> Result<Invocation> {
    require_database_url(database_url)?;
    let mut args: Vec<String> = [
        "run",
        "-q",
        "--locked",
        "-p",
        "wrapt-testkit",
        "--",
        "migrate",
    ]
    .iter()
    .map(|a| (*a).to_string())
    .collect();
    if create_database {
        args.push("--create-database".to_string());
    }
    Ok(Invocation {
        program: cargo.to_string(),
        args,
        dir: root.to_path_buf(),
    })
}

/// Run the migrators on the database named by `DATABASE_URL`.
///
/// # Errors
/// When `DATABASE_URL` is not set or the testkit binary cannot start.
pub fn db_migrate(manifest_path: Option<&Path>, create_database: bool) -> Result<i32> {
    let url = std::env::var("DATABASE_URL").ok();
    let root = metadata::load(manifest_path)?.root;
    let inv = db_migrate_invocation(&root, create_database, url.as_deref(), &cargo_program())?;
    run_invocation(&inv)
}

// ---- sqlx-prepare ----

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn mentions_query_macro(source: &str) -> bool {
    QUERY_MACROS.iter().any(|name| {
        let needle = format!("{name}!");
        source.match_indices(&needle).any(|(at, _)| {
            !source[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
    })
}

/// Do the sources under `<crate_dir>/{src,tests,benches,examples}` use sqlx query macros?
/// `cargo sqlx prepare -- --all-targets` collects them from all of these.
#[must_use]
pub fn uses_query_macros(crate_dir: &Path) -> bool {
    let mut files = Vec::new();
    for sub in ["src", "tests", "benches", "examples"] {
        rust_files(&crate_dir.join(sub), &mut files);
    }
    files
        .iter()
        .filter_map(|f| fs::read_to_string(f).ok())
        .any(|text| mentions_query_macro(&text))
}

/// Do query macros appear only in the library (`src/`, no `src/main.rs` or `src/bin/`)? Then
/// `cargo sqlx prepare` checks only `--lib`, which does not build dev-dependencies: a
/// dev-dependency that depends back on the crate (a fixture with a feature using the crate,
/// say) would otherwise be rebuilt by `prepare` and leave its own queries in this crate's
/// `.sqlx`, where arch-check attributes them to this crate.
#[must_use]
pub fn query_macros_only_in_lib(crate_dir: &Path) -> bool {
    let uses = |subs: &[&str]| {
        let mut files = Vec::new();
        for sub in subs {
            rust_files(&crate_dir.join(sub), &mut files);
        }
        files
            .iter()
            .filter_map(|f| fs::read_to_string(f).ok())
            .any(|text| mentions_query_macro(&text))
    };
    let has_binaries = crate_dir.join("src/main.rs").exists() || crate_dir.join("src/bin").exists();
    !has_binaries && uses(&["src"]) && !uses(&["tests", "benches", "examples"])
}

/// Members ordered so that each comes after the workspace members it depends on (normal,
/// build and dev dependencies, transitively), ties broken by crate name. Cargo compiles a
/// crate's dependencies in the same run, so their query macros would otherwise land in the
/// shared temporary directory of a crate prepared before them. Dependency cycles (dev
/// dependencies may form them) are tolerated: the edge back to a member still being visited
/// is ignored, which keeps the order deterministic.
fn dependency_order(members: &[metadata::Member]) -> Vec<&metadata::Member> {
    let mut sorted: Vec<&metadata::Member> = members.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let index: std::collections::BTreeMap<&str, usize> = sorted
        .iter()
        .enumerate()
        .map(|(i, m)| (m.name.as_str(), i))
        .collect();
    // 0 = unvisited, 1 = in progress, 2 = done.
    let mut state = vec![0u8; sorted.len()];
    let mut out = Vec::with_capacity(sorted.len());
    // Iterative DFS: (member, next dependency index to look at).
    for start in 0..sorted.len() {
        if state[start] != 0 {
            continue;
        }
        state[start] = 1;
        let mut stack = vec![(start, dep_indices(sorted[start], &index))];
        while let Some((node, deps)) = stack.last_mut() {
            if let Some(next) = deps.pop() {
                if state[next] == 0 {
                    state[next] = 1;
                    let next_deps = dep_indices(sorted[next], &index);
                    stack.push((next, next_deps));
                }
            } else {
                state[*node] = 2;
                out.push(sorted[*node]);
                stack.pop();
            }
        }
    }
    out
}

/// Indices of a member's workspace dependencies, in reverse name order (so popping yields
/// them alphabetically).
fn dep_indices(
    member: &metadata::Member,
    index: &std::collections::BTreeMap<&str, usize>,
) -> Vec<usize> {
    let mut deps: Vec<usize> = member
        .deps
        .iter()
        .filter_map(|d| index.get(d.name.as_str()).copied())
        .collect();
    deps.sort_unstable_by(|a, b| b.cmp(a));
    deps.dedup();
    deps
}

/// `<cargo> sqlx prepare [--check] -- --all-targets` (or `-- --lib`, see
/// [`query_macros_only_in_lib`]) in each workspace member directory that declares `sqlx` and
/// uses query macros, in dependency order (a member after the workspace members it depends on,
/// see [`dependency_order`]), ties by crate name.
///
/// # Errors
/// When `database_url` is missing, the workspace cannot be loaded, or some crate needs
/// `cargo sqlx` and it is not installed.
pub fn sqlx_prepare_plan(
    root: &Path,
    check: bool,
    database_url: Option<&str>,
    sqlx_cli: bool,
    cargo: &str,
) -> Result<Vec<Invocation>> {
    require_database_url(database_url)?;
    let ws = metadata::load(Some(&root.join("Cargo.toml")))?;
    let mut plan = Vec::new();
    for member in dependency_order(&ws.members) {
        let dir = ws.root.join(&member.dir);
        // Only members that depend on the package `sqlx` (any kind, whatever the alias) can
        // expand the macros; xtask declares none, so its sources only mention them as text.
        if !member.deps.iter().any(|d| d.name == "sqlx") || !uses_query_macros(&dir) {
            continue;
        }
        let mut args = vec!["sqlx".to_string(), "prepare".to_string()];
        if check {
            args.push("--check".to_string());
        }
        // Query macros in tests, benches and examples need an entry too; a crate whose macros
        // are all in its library is checked as a library only.
        let targets = if query_macros_only_in_lib(&dir) {
            "--lib"
        } else {
            "--all-targets"
        };
        args.extend(["--".to_string(), targets.to_string()]);
        plan.push(Invocation {
            program: cargo.to_string(),
            args,
            dir,
        });
    }
    if !plan.is_empty() && !sqlx_cli {
        bail!(
            "cargo sqlx is not installed. Install sqlx-cli (no OpenSSL, no other drivers): \
             {SQLX_CLI_INSTALL}"
        );
    }
    Ok(plan)
}

/// The warm-up build that runs before `prepare` in the same directory: the `cargo check` that
/// `cargo sqlx prepare` itself runs (the arguments after `--`), so every dependency is already
/// built with the same features and `prepare` recompiles only the crate. The runner sets
/// `SQLX_OFFLINE=false` for it, so a crate whose own `.sqlx` is stale still compiles.
#[must_use]
pub fn warm_up_invocation(prepare: &Invocation) -> Invocation {
    let cargo_args = prepare
        .args
        .iter()
        .skip_while(|a| a.as_str() != "--")
        .skip(1)
        .cloned();
    Invocation {
        program: prepare.program.clone(),
        args: std::iter::once("check".to_string())
            .chain(cargo_args)
            .collect(),
        dir: prepare.dir.clone(),
    }
}

/// Refresh (or with `check`, verify) the committed `.sqlx` data of every crate that uses query
/// macros.
///
/// # Errors
/// See [`sqlx_prepare_plan`].
pub fn sqlx_prepare(manifest_path: Option<&Path>, check: bool) -> Result<i32> {
    let url = std::env::var("DATABASE_URL").ok();
    let root = metadata::load(manifest_path)?.root;
    let plan = sqlx_prepare_plan(
        &root,
        check,
        url.as_deref(),
        sqlx_cli_installed(),
        &cargo_program(),
    )?;
    if plan.is_empty() {
        println!("sqlx-prepare: no workspace crate uses sqlx query macros");
        return Ok(0);
    }
    for inv in &plan {
        // Build the crate's dependencies first, with the same command and features `cargo sqlx
        // prepare` uses: prepare then recompiles only this crate, so the query data of a
        // dependency it would otherwise rebuild (a fixture with another feature set, say) never
        // lands in this crate's `.sqlx`, where arch-check would attribute it to this crate.
        let code = run_invocation_with_env(&warm_up_invocation(inv), &[("SQLX_OFFLINE", "false")])?;
        if code != 0 {
            println!(
                "sqlx-prepare: the warm-up build failed in {}",
                inv.dir.display()
            );
            return Ok(1);
        }
        let code = run_invocation(inv)?;
        if code != 0 {
            println!(
                "sqlx-prepare: failed in {}{}",
                inv.dir.display(),
                if check {
                    "; run `cargo xtask sqlx-prepare` and commit the updated .sqlx directory"
                } else {
                    ""
                }
            );
            return Ok(1);
        }
    }
    Ok(0)
}
