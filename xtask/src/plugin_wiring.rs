//! `cargo xtask plugin-wiring` (ADR-0115, PL1b-2): the composition root's plugin registration
//! sequence, generated.
//!
//! `crates/apps/app/src/plugins_gen.rs` is a flat sequence of
//! `crate::modules::<adapter>::register(app, &lates)` calls in the lock's frozen
//! `registration_order`. `crates/apps/app/wiring.toml` maps each plugin id to its root-owned
//! adapter and may declare one `post` hook (a second phase that runs right after another
//! plugin's registration):
//!
//! ```toml
//! [plugins.ab-tests]
//! adapter = "modules::ab"
//! post = { fn = "register_clickhouse", after = "analytics" }
//! ```
//!
//! The output is deterministic (no timestamps, ordered by the lock) so `--check` can compare it
//! byte for byte, like `openapi --check` and `plugin-lock --check`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::metadata;
use crate::plugin_check::{self, Plugin, Rule, Violation, violation};

/// The adapter map, relative to the repository root.
pub const WIRING_PATH: &str = "crates/apps/app/wiring.toml";
/// The generated file, relative to the repository root.
pub const GENERATED_PATH: &str = "crates/apps/app/src/plugins_gen.rs";

struct Post {
    function: String,
    after: String,
}

struct Entry {
    adapter: String,
    post: Option<Post>,
}

fn is_path(s: &str) -> bool {
    !s.is_empty()
        && s.split("::").all(|seg| {
            let mut chars = seg.chars();
            chars
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
                && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

fn is_ident(s: &str) -> bool {
    is_path(s) && !s.contains("::")
}

fn problem(detail: impl Into<String>) -> Violation {
    violation(Rule::WiringIncomplete, WIRING_PATH, detail)
}

/// Parses `wiring.toml`; the `Err` side is its shape problems.
fn read_wiring(root: &Path) -> Result<BTreeMap<String, Entry>, Vec<Violation>> {
    let text = fs::read_to_string(root.join(WIRING_PATH)).map_err(|e| {
        vec![problem(format!(
            "cannot be read ({e}); it maps every plugin id to its adapter"
        ))]
    })?;
    let doc: toml::Table = text
        .parse()
        .map_err(|e| vec![problem(format!("is not valid TOML: {e}"))])?;
    let mut out = BTreeMap::new();
    let mut bad = Vec::new();
    let Some(plugins) = doc.get("plugins").and_then(toml::Value::as_table) else {
        return Err(vec![problem("has no [plugins.<id>] tables")]);
    };
    for (id, value) in plugins {
        let Some(t) = value.as_table() else {
            bad.push(problem(format!("`{id}` must be a table")));
            continue;
        };
        let adapter = t
            .get("adapter")
            .and_then(toml::Value::as_str)
            .filter(|a| is_path(a));
        let Some(adapter) = adapter else {
            bad.push(problem(format!(
                "`{id}` needs `adapter = \"modules::<name>\"` (a lower-case module path)"
            )));
            continue;
        };
        let post = match t.get("post") {
            None => None,
            Some(v) => {
                let function = v
                    .get("fn")
                    .and_then(toml::Value::as_str)
                    .filter(|f| is_ident(f));
                let after = v.get("after").and_then(toml::Value::as_str);
                match (function, after) {
                    (Some(f), Some(a)) => Some(Post {
                        function: f.to_owned(),
                        after: a.to_owned(),
                    }),
                    _ => {
                        bad.push(problem(format!(
                            "`{id}`.post needs `fn` (a function name) and `after` (a plugin id)"
                        )));
                        continue;
                    }
                }
            }
        };
        out.insert(
            id.clone(),
            Entry {
                adapter: adapter.to_owned(),
                post,
            },
        );
    }
    if bad.is_empty() { Ok(out) } else { Err(bad) }
}

/// `wiring.toml` against the plugins: one entry per plugin and no other, and every post hook
/// after a known plugin. A repository without the file (the fixtures) has nothing to check.
#[must_use]
pub fn completeness(root: &Path, plugins: &[Plugin]) -> Vec<Violation> {
    if !root.join(WIRING_PATH).exists() {
        return Vec::new();
    }
    let entries = match read_wiring(root) {
        Ok(e) => e,
        Err(v) => return v,
    };
    let ids: BTreeSet<&str> = plugins.iter().map(Plugin::id).collect();
    let mut out = Vec::new();
    for id in &ids {
        if !entries.contains_key(*id) {
            out.push(problem(format!(
                "plugin `{id}` has no [plugins.{id}] entry; add its adapter"
            )));
        }
    }
    for (id, entry) in &entries {
        if !ids.contains(id.as_str()) {
            out.push(problem(format!(
                "[plugins.{id}] is not a plugin of plugins.lock; remove it"
            )));
        }
        if let Some(post) = &entry.post
            && !ids.contains(post.after.as_str())
        {
            out.push(problem(format!(
                "`{id}`.post.after names `{}`, which is not a plugin",
                post.after
            )));
        }
    }
    out
}

/// The text of `plugins_gen.rs`.
///
/// # Errors
/// The violations that stop generation: unreadable manifests or lock, an invalid
/// `registration_order`, an incomplete `wiring.toml`.
pub fn render(root: &Path) -> Result<String, Vec<Violation>> {
    let (plugins, violations) =
        plugin_check::load(root).map_err(|e| vec![problem(format!("{e:#}"))])?;
    if !violations.is_empty() {
        return Err(violations);
    }
    let committed = fs::read_to_string(root.join(plugin_check::LOCK_PATH)).map_err(|_| {
        vec![violation(
            Rule::LockMissing,
            plugin_check::LOCK_PATH,
            "the file does not exist; run `cargo xtask plugin-lock` and commit it",
        )]
    })?;
    let registration = plugin_check::registration_problems(&committed, &plugins);
    if !registration.is_empty() {
        return Err(registration);
    }
    if !root.join(WIRING_PATH).exists() {
        return Err(vec![problem(
            "does not exist; it maps every plugin id to its adapter",
        )]);
    }
    let incomplete = completeness(root, &plugins);
    if !incomplete.is_empty() {
        return Err(incomplete);
    }
    let order = plugin_check::frozen_registration_of(&committed).unwrap_or_default();
    let entries = read_wiring(root)?;

    let mut text = String::new();
    text.push_str(
        "// @generated by `cargo xtask plugin-wiring` from plugins.lock and \
         crates/apps/app/wiring.toml.\n// Do not edit: change the lock or wiring.toml and \
         regenerate (CI runs `cargo xtask plugin-wiring --check`).\n\n",
    );
    text.push_str("use crate::AppBuilder;\nuse crate::modules::lates::Lates;\n\n");
    text.push_str(
        "/// Registers every plugin in the lock's registration order, with the post hooks where \
         wiring.toml puts them.\n",
    );
    text.push_str("pub(crate) fn register_plugins(app: &mut AppBuilder) {\n");
    text.push_str("    let lates = Lates::new();\n");
    for id in &order {
        let Some(entry) = entries.get(id) else {
            continue;
        };
        let _ = writeln!(text, "    // {id}");
        let _ = writeln!(text, "    crate::{}::register(app, &lates);", entry.adapter);
        for owner in &order {
            let Some(owner_entry) = entries.get(owner) else {
                continue;
            };
            if let Some(post) = &owner_entry.post
                && post.after == *id
            {
                let _ = writeln!(text, "    // {owner}: after {id}");
                let _ = writeln!(
                    text,
                    "    crate::{}::{}(app);",
                    owner_entry.adapter, post.function
                );
            }
        }
    }
    text.push_str("}\n");
    Ok(text)
}

/// Writes `plugins_gen.rs`, or with `check_only` verifies it is current.
///
/// # Errors
/// When the repository cannot be read or the file cannot be written.
pub fn wiring(root: &Path, check_only: bool) -> Result<Vec<Violation>> {
    let fresh = match render(root) {
        Ok(t) => t,
        Err(v) => return Ok(v),
    };
    let path = root.join(GENERATED_PATH);
    if check_only {
        return Ok(match fs::read_to_string(&path) {
            Ok(text) if text == fresh => Vec::new(),
            _ => vec![violation(
                Rule::WiringStale,
                GENERATED_PATH,
                "the file is missing or differs from plugins.lock and wiring.toml; run \
                 `cargo xtask plugin-wiring` and commit it",
            )],
        });
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    fs::write(&path, fresh).with_context(|| format!("writing {}", path.display()))?;
    Ok(Vec::new())
}

fn resolve_root(manifest_path: Option<&Path>, root: Option<&Path>) -> Result<PathBuf> {
    match root {
        Some(root) => Ok(root.to_path_buf()),
        None => Ok(metadata::load(manifest_path)?.root),
    }
}

/// `cargo xtask plugin-wiring [--check]`.
///
/// # Errors
/// When the repository cannot be read or the file cannot be written.
pub fn run(manifest_path: Option<&Path>, root: Option<&Path>, check_only: bool) -> Result<i32> {
    let root = resolve_root(manifest_path, root)?;
    let violations = wiring(&root, check_only)?;
    if violations.is_empty() {
        if check_only {
            println!("plugin-wiring: ok");
        } else {
            println!("wrote {GENERATED_PATH}");
        }
        return Ok(0);
    }
    for v in &violations {
        eprintln!("{v}");
    }
    eprintln!("plugin-wiring: {} violation(s)", violations.len());
    Ok(1)
}
