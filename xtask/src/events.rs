//! `xtask events [--check | --breaking <rev>]` (KR10b D23, ADR-0006 "Payload versioning"): export
//! every registered event payload's JSON Schema to `docs/events/<type>.v<n>.json`, verify the
//! files are current, or compare them with a base revision's and fail on a change that needs a
//! new version.
//!
//! The catalog comes from `wrapt-server events`, which builds it from code alone (no
//! configuration, no database), like `wrapt-server openapi`. xtask runs it as a child process
//! and stays free of the server's dependencies.
//!
//! **Breaking** is conservative, because the runtime upcasts only across versions: within one
//! version a stored event or an older producer's event must still decode. Every base schema is
//! compared with its head recursively over every keyword (`additionalProperties`, `items`,
//! `oneOf`/`anyOf`/`allOf`, `$ref`, `enum`, `const`, `format`, constraints, nested definitions
//! and properties). Allowed: documentation annotations (`title`, `description`, `examples`,
//! `$comment`), a new property in any `properties` map that is not newly `required`, a new
//! `$defs` entry and a new file. A removed file, property or definition, a changed keyword, a new
//! keyword and a changed `required` set are breaking. `default` is not an annotation.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::db::Invocation;
use crate::metadata;

/// The exported schemas, relative to the workspace root.
pub const DIR: &str = "docs/events";

/// An event type whose producer was removed. Its schema file stays as the record for reading the
/// stored events (`events.outbox`, the append-only `audit.entry`); `xtask events` neither writes
/// nor deletes it, `--check` requires it and `--breaking` protects it like any other file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetiredEvent {
    /// The event type, such as `samples.sample.created`.
    pub event_type: &'static str,
    /// The payload version.
    pub version: u16,
    /// Why the type is retired.
    pub reason: &'static str,
    /// The ADR that governs the exception.
    pub adr: &'static str,
}

impl RetiredEvent {
    /// The schema file name of this retired type and version.
    #[must_use]
    pub fn file_name(&self) -> String {
        file_name(self.event_type, self.version)
    }
}

/// Retired event types (exceptions to "a file with no registered type is stale").
pub const RETIRED: &[RetiredEvent] = &[
    RetiredEvent {
        event_type: "samples.sample.created",
        version: 1,
        reason: "the Samples module was removed; stored events keep their schema",
        adr: "ADR-0006",
    },
    RetiredEvent {
        event_type: "samples.sample.updated",
        version: 1,
        reason: "the Samples module was removed; stored events keep their schema",
        adr: "ADR-0006",
    },
    RetiredEvent {
        event_type: "samples.sample.deleted",
        version: 1,
        reason: "the Samples module was removed; stored events keep their schema",
        adr: "ADR-0006",
    },
    RetiredEvent {
        event_type: "threads.project.created",
        version: 1,
        reason: "Threads projects moved to the platform project registry (ADR-0112, PJ8f); stored events keep their schema",
        adr: "ADR-0006",
    },
    RetiredEvent {
        event_type: "threads.project.updated",
        version: 1,
        reason: "Threads projects moved to the platform project registry (ADR-0112, PJ8f); stored events keep their schema",
        adr: "ADR-0006",
    },
    RetiredEvent {
        event_type: "threads.project.archived",
        version: 1,
        reason: "Threads projects moved to the platform project registry (ADR-0112, PJ8f); stored events keep their schema",
        adr: "ADR-0006",
    },
];

/// Environment of the child build: the committed query data, never a database.
pub const CHILD_ENV: [(&str, &str); 1] = [("SQLX_OFFLINE", "true")];

/// What `xtask events` does with the exported files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Write the files and delete stale ones.
    Write,
    /// Verify them and write nothing.
    Check,
}

/// One version of one event type with its schema.
#[derive(Debug, Clone, PartialEq)]
pub struct Exported {
    /// The event type, such as `tasks.task.created`.
    pub event_type: String,
    /// The payload version.
    pub version: u16,
    /// The payload's JSON Schema.
    pub schema: Value,
}

/// `<type>.v<version>.json`.
#[must_use]
pub fn file_name(event_type: &str, version: u16) -> String {
    format!("{event_type}.v{version}.json")
}

/// The file text of a schema: pretty-printed, one final newline.
#[must_use]
pub fn render(schema: &Value) -> String {
    // `{:#}` on a `Value` is serde_json's pretty printer.
    format!("{schema:#}\n")
}

/// Parses the text `wrapt-server events` prints: a JSON array of
/// `{"event_type", "version", "schema"}`.
///
/// # Errors
/// When the text is not that array.
pub fn parse_catalog(text: &str) -> Result<Vec<Exported>> {
    let value: Value = serde_json::from_str(text).context("the event catalog is not JSON")?;
    let items = value
        .as_array()
        .context("the event catalog is not a JSON array")?;
    items
        .iter()
        .map(|item| {
            let event_type = item
                .get("event_type")
                .and_then(Value::as_str)
                .context("a catalog entry has no `event_type`")?;
            let version = item
                .get("version")
                .and_then(Value::as_u64)
                .and_then(|v| u16::try_from(v).ok())
                .context("a catalog entry has no valid `version`")?;
            let schema = item
                .get("schema")
                .cloned()
                .context("a catalog entry has no `schema`")?;
            Ok(Exported {
                event_type: event_type.to_owned(),
                version,
                schema,
            })
        })
        .collect()
}

/// The `*.json` file names in `root/docs/events` (none when the directory is missing).
fn existing(root: &Path) -> Result<BTreeSet<String>> {
    let dir = root.join(DIR);
    if !dir.is_dir() {
        return Ok(BTreeSet::new());
    }
    let mut out = BTreeSet::new();
    for entry in fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.ends_with(".json") {
            out.insert(name);
        }
    }
    Ok(out)
}

/// Compares the files under `root` with `items`: one message per missing, differing or extra
/// file, empty when current.
///
/// # Errors
/// When a file cannot be read.
pub fn check_files(root: &Path, items: &[Exported]) -> Result<Vec<String>> {
    check_files_with(root, items, RETIRED)
}

/// [`check_files`] with an explicit retirement table.
///
/// # Errors
/// When a file cannot be read.
pub fn check_files_with(
    root: &Path,
    items: &[Exported],
    retired: &[RetiredEvent],
) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    let mut wanted = BTreeSet::new();
    for item in items {
        let name = file_name(&item.event_type, item.version);
        let path = root.join(DIR).join(&name);
        match fs::read_to_string(&path) {
            Ok(text) if text == render(&item.schema) => {}
            Ok(_) => problems.push(format!(
                "{DIR}/{name} is out of date; run `cargo xtask events` and commit the result"
            )),
            Err(_) => problems.push(format!(
                "{DIR}/{name} does not exist; run `cargo xtask events` and commit the result"
            )),
        }
        if retired
            .iter()
            .any(|r| r.event_type == item.event_type && r.version == item.version)
        {
            problems.push(format!(
                "{DIR}/{name} is registered again; remove it from RETIRED in xtask/src/events.rs"
            ));
        }
        wanted.insert(name);
    }
    let present = existing(root)?;
    for r in retired {
        let name = r.file_name();
        if !present.contains(&name) {
            problems.push(format!(
                "{DIR}/{name} is a retired event type and must exist (stored events keep its schema); restore it from git history"
            ));
        }
        wanted.insert(name);
    }
    for name in present.difference(&wanted) {
        problems.push(format!(
            "{DIR}/{name} is not a registered event type and version; run `cargo xtask events` and commit the deletion"
        ));
    }
    Ok(problems)
}

/// Writes one file per entry of `items` and deletes `*.json` files of types or versions no longer
/// registered.
fn write_files(root: &Path, items: &[Exported], retired: &[RetiredEvent]) -> Result<()> {
    let dir = root.join(DIR);
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut wanted = BTreeSet::new();
    for item in items {
        let name = file_name(&item.event_type, item.version);
        fs::write(dir.join(&name), render(&item.schema))
            .with_context(|| format!("writing {DIR}/{name}"))?;
        println!("wrote {DIR}/{name}");
        wanted.insert(name);
    }
    wanted.extend(retired.iter().map(RetiredEvent::file_name));
    for name in existing(root)?.difference(&wanted) {
        fs::remove_file(dir.join(name)).with_context(|| format!("deleting {DIR}/{name}"))?;
        println!("deleted {DIR}/{name}");
    }
    Ok(())
}

/// Writes or verifies the files under `root`; `generate` produces the catalog text. A stale file
/// under [`Mode::Check`] is exit code 1, not an error.
///
/// # Errors
/// When `generate` fails, the catalog is malformed or a file cannot be read or written.
pub fn run_with(root: &Path, mode: Mode, generate: impl FnMut() -> Result<String>) -> Result<i32> {
    run_with_retired(root, mode, RETIRED, generate)
}

/// [`run_with`] with an explicit retirement table.
///
/// # Errors
/// As [`run_with`].
pub fn run_with_retired(
    root: &Path,
    mode: Mode,
    retired: &[RetiredEvent],
    mut generate: impl FnMut() -> Result<String>,
) -> Result<i32> {
    let items = parse_catalog(&generate()?)?;
    match mode {
        Mode::Write => {
            write_files(root, &items, retired)?;
            Ok(0)
        }
        Mode::Check => {
            let problems = check_files_with(root, &items, retired)?;
            for problem in &problems {
                eprintln!("error: {problem}");
            }
            if problems.is_empty() {
                println!("events: {DIR} is up to date ({} schemas)", items.len());
            }
            Ok(i32::from(!problems.is_empty()))
        }
    }
}

// ---------------------------------------------------------------- breaking changes

/// Keywords whose value is a map from names to schemas. A name that is new in the head is a
/// permitted addition (a new optional property, a new definition); one that is gone or changed is
/// breaking.
const ADDITIVE_MAPS: [&str; 3] = ["properties", "$defs", "definitions"];

/// Other keywords whose value is a map from names to schemas: compared name by name, no additions.
const CLOSED_MAPS: [&str; 3] = ["patternProperties", "dependentSchemas", "dependencies"];

/// Keywords whose value is one schema.
const SCHEMA: [&str; 11] = [
    "additionalProperties",
    "unevaluatedProperties",
    "unevaluatedItems",
    "items",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
    "additionalItems",
];

/// Keywords whose value is a list of schemas, compared position by position.
const SCHEMA_LISTS: [&str; 4] = ["oneOf", "anyOf", "allOf", "prefixItems"];

/// Documentation annotations: a change of words alone is not a change of what decodes. `default`
/// is not one: a producer's omitted field decodes to it, so changing it changes the event's
/// meaning.
const ANNOTATIONS: [&str; 4] = ["title", "description", "examples", "$comment"];

fn is_annotation(key: &str, value: &Value) -> bool {
    // a property named `title` is a map entry, never reaches here; a non-string value is no annotation
    ANNOTATIONS.contains(&key) && (value.is_string() || value.is_array())
}

fn required_of(schema: &Value) -> BTreeSet<&str> {
    schema
        .get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// Compares one schema node of the base with the head's, recording each incompatible difference
/// with its JSON pointer. The head may only add names to `properties` and definitions, and
/// annotations; every other keyword, in the base or newly in the head, must be identical,
/// recursively.
fn compare(path: &str, base: &Value, head: &Value, out: &mut Vec<String>) {
    let (Value::Object(base_map), Value::Object(head_map)) = (base, head) else {
        if base != head {
            out.push(format!("`{path}` changed"));
        }
        return;
    };
    let keys: BTreeSet<&String> = base_map
        .iter()
        .chain(head_map.iter())
        .filter(|(k, v)| !is_annotation(k, v))
        .map(|(k, _)| k)
        .collect();
    for key in keys {
        let (b, h) = (base_map.get(key), head_map.get(key));
        let at = format!("{path}/{key}");
        match (key.as_str(), b, h) {
            ("required", _, _) => {
                let (base_required, head_required) = (required_of(base), required_of(head));
                for property in base_required.difference(&head_required) {
                    out.push(format!(
                        "`{path}`: property `{property}` is no longer required; that needs a new version with an upcaster"
                    ));
                }
                for property in head_required.difference(&base_required) {
                    out.push(format!(
                        "`{path}`: property `{property}` is newly required; stored events and older producers lack it, so within a version a new field must be optional (`#[serde(default)]`), or take a new version with an upcaster"
                    ));
                }
            }
            (k, Some(Value::Object(bm)), Some(Value::Object(hm)))
                if ADDITIVE_MAPS.contains(&k) || CLOSED_MAPS.contains(&k) =>
            {
                for (name, schema) in bm {
                    match hm.get(name) {
                        None => out.push(format!(
                            "`{at}/{name}` was removed; a removed field or definition needs a new version with an upcaster"
                        )),
                        Some(now) => compare(&format!("{at}/{name}"), schema, now, out),
                    }
                }
                if CLOSED_MAPS.contains(&k) {
                    for name in hm.keys().filter(|n| !bm.contains_key(*n)) {
                        out.push(format!(
                            "`{at}/{name}` was added to a keyword that constrains existing data"
                        ));
                    }
                }
            }
            (k, None, Some(Value::Object(_))) if ADDITIVE_MAPS.contains(&k) => {}
            (k, Some(Value::Object(bm)), None) if ADDITIVE_MAPS.contains(&k) => {
                for name in bm.keys() {
                    out.push(format!(
                        "`{at}/{name}` was removed; a removed field or definition needs a new version with an upcaster"
                    ));
                }
            }
            (k, Some(bs), Some(hs)) if SCHEMA.contains(&k) => compare(&at, bs, hs, out),
            (k, Some(Value::Array(bl)), Some(Value::Array(hl))) if SCHEMA_LISTS.contains(&k) => {
                if bl.len() != hl.len() {
                    out.push(format!(
                        "`{at}` changed: its branches were added or removed"
                    ));
                } else {
                    for (i, (bs, hs)) in bl.iter().zip(hl).enumerate() {
                        compare(&format!("{at}/{i}"), bs, hs, out);
                    }
                }
            }
            (_, b, h) => {
                if b != h {
                    out.push(format!("keyword `{at}` changed"));
                }
            }
        }
    }
}

/// The problems of one file whose base and head schemas are known.
fn breaking_in(name: &str, base: &Value, head: &Value) -> Vec<String> {
    let mut found = Vec::new();
    compare("", base, head, &mut found);
    found
        .into_iter()
        .map(|p| {
            format!(
                "{DIR}/{name}: {p}; a changed payload shape needs a new version with an upcaster"
            )
        })
        .collect()
}

/// The breaking changes from `base` to `head` (file name to schema); empty when none.
#[must_use]
pub fn breaking(base: &BTreeMap<String, Value>, head: &BTreeMap<String, Value>) -> Vec<String> {
    let mut problems = Vec::new();
    for (name, base_schema) in base {
        match head.get(name) {
            None => problems.push(format!(
                "{DIR}/{name} was removed; a removed event type or version breaks stored events"
            )),
            Some(head_schema) => problems.extend(breaking_in(name, base_schema, head_schema)),
        }
    }
    problems
}

fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("starting git")?;
    if !output.status.success() {
        bail!("`git {}` failed ({})", args.join(" "), output.status);
    }
    Ok(output.stdout)
}

/// Every `docs/events/*.json` of revision `rev`, by file name. A revision without the directory
/// (the first run) gives none.
fn base_files(root: &Path, rev: &str) -> Result<BTreeMap<String, Value>> {
    git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .with_context(|| format!("the base revision `{rev}` does not exist"))?;
    let listing = git(root, &["ls-tree", "-r", "--name-only", rev, "--", DIR])?;
    let mut out = BTreeMap::new();
    for path in String::from_utf8_lossy(&listing).lines() {
        let Some(name) = path.strip_prefix(&format!("{DIR}/")) else {
            continue;
        };
        if !name.to_ascii_lowercase().ends_with(".json") || name.contains('/') {
            continue;
        }
        let bytes = git(root, &["show", &format!("{rev}:{path}")])?;
        let value = serde_json::from_slice(&bytes)
            .with_context(|| format!("{path} at {rev} is not JSON"))?;
        out.insert(name.to_owned(), value);
    }
    Ok(out)
}

fn head_files(root: &Path) -> Result<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    for name in existing(root)? {
        let path = root.join(DIR).join(&name);
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let value =
            serde_json::from_str(&text).with_context(|| format!("{DIR}/{name} is not JSON"))?;
        out.insert(name, value);
    }
    Ok(out)
}

/// The breaking changes from revision `rev` to the working tree under `root`.
///
/// # Errors
/// When `rev` does not exist, git fails or a file is not JSON.
pub fn breaking_against(root: &Path, rev: &str) -> Result<Vec<String>> {
    Ok(breaking(&base_files(root, rev)?, &head_files(root)?))
}

/// `cargo run --quiet --locked -p wrapt-server -- events` in `root`.
#[must_use]
pub fn invocation(root: &Path, cargo: &str) -> Invocation {
    Invocation {
        program: cargo.to_string(),
        args: [
            "run",
            "--quiet",
            "--locked",
            "-p",
            "wrapt-server",
            "--",
            "events",
        ]
        .map(str::to_string)
        .to_vec(),
        dir: root.to_path_buf(),
    }
}

fn print_catalog(inv: &Invocation) -> Result<String> {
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
        bail!("the event catalog export failed ({})", output.status);
    }
    String::from_utf8(output.stdout).context("the event catalog export printed non-UTF-8 text")
}

/// `cargo xtask events [--check | --breaking <rev>]`.
///
/// # Errors
/// When the workspace cannot be read, the catalog cannot be built, git fails or a file cannot be
/// read or written.
pub fn run(manifest_path: Option<&Path>, check: bool, base: Option<&str>) -> Result<i32> {
    let root = metadata::load(manifest_path)?.root;
    if let Some(rev) = base {
        let problems = breaking_against(&root, rev)?;
        for problem in &problems {
            eprintln!("error: {problem}");
        }
        if problems.is_empty() {
            println!("events: no breaking change against {rev}");
        }
        return Ok(i32::from(!problems.is_empty()));
    }
    let cargo: OsString = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let inv = invocation(&root, &cargo.to_string_lossy());
    let mode = if check { Mode::Check } else { Mode::Write };
    run_with(&root, mode, || print_catalog(&inv))
}
