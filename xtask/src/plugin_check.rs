//! `xtask plugin-check` and `xtask plugin-lock` (ADR-0115, PL1a): the static checks of the
//! first-party plugin manifests and the generated `plugins.lock`.
//!
//! Every function takes the repository root, so fixtures under `xtask/tests/fixtures/plugin-*`
//! stand in for the repository. The checks:
//!
//! * every `crates/modules/*/wrapt-plugin.json` and
//!   `crates/services/integrations/*/wrapt-plugin.json` is valid against the JSON Schema and parses
//!   with the first-party flag of `wrapt-plugin-sdk`;
//! * plugin ids are unique, and `wrapt` (the platform) is never a plugin;
//! * `dependencies.requires` targets exist, their ranges are satisfied by the declared version
//!   and the graph is acyclic (`optional` may form cycles; Tasks and CRM do);
//! * key prefixes are unique across plugins;
//! * `native.schema` is a schema of `crates/platform/db/migrators.toml`, owned by the crate at
//!   `native.impl_crate`, and that entry's `plugin` key is the plugin's id (the db crate creates the
//!   plugin's login role from it);
//! * `plugins.lock` is current: `order` is the topological order of `requires` (ties broken by the
//!   position in `migrators.toml`), `migration_order` is the schema list of `migrators.toml`
//!   copied verbatim and frozen (it never follows `requires`: Threads requires Loops and still
//!   migrates first), and every entry carries the SHA-256 of its manifest;
//! * a plugin adds only its own keys to the Directory (`provides.directory`), depends on it when it
//!   does, never gives a key another type than the committed lock recorded, and gives no creation
//!   source a default: every source starts switched off.
//!
//! What a plugin registers at run time is compared with its manifest by the `wrapt-app`
//! test `plugin_manifests` (it needs the composed app), not here.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use semver::Version;
use serde::Serialize;
use sha2::{Digest, Sha256};
use wrapt_plugin_sdk::directory::{DirectoryRule, changed_keys, removed_keys};
use wrapt_plugin_sdk::manifest::{self, Manifest, ManifestError, Options};
use wrapt_plugin_sdk::{PLUGIN_API, SCHEMA_JSON};

use crate::metadata;

/// The lock file, relative to the repository root.
pub const LOCK_PATH: &str = "plugins.lock";
/// The declared migrator order, relative to the repository root.
pub const MIGRATORS_PATH: &str = "crates/platform/db/migrators.toml";
/// Where first-party manifests live: `<dir>/<module>/wrapt-plugin.json`.
pub const MODULES_DIR: &str = "crates/modules";
/// Where first-party connector manifests live: `<dir>/<connector>/wrapt-plugin.json` (PL6-2).
/// A directory counts only when it holds a manifest; `api`, `impl` and the other provider crates
/// next to it are ignored.
pub const CONNECTORS_DIR: &str = "crates/services/integrations";

/// The first-party plugins that register before a plugin they require, as the hand-written
/// `register_all` of `87e6e5d71` did (`(plugin, requirement)`): Threads before Loops, whose seed
/// the shell expects, and the A/B tests before Analytics. The exception list is explicit so that
/// no other pair, and no third-party plugin, can register before its requirements (ADR-0115).
pub const REGISTRATION_EXCEPTIONS: &[(&str, &str)] =
    &[("threads", "loops"), ("ab-tests", "analytics")];

/// The named rule a violation breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    /// A manifest file cannot be read or is not JSON.
    ManifestUnreadable,
    /// A manifest does not validate against the JSON Schema.
    SchemaInvalid,
    /// A manifest passes the schema but not the SDK's rules (id, prefixes, blocks).
    ManifestInvalid,
    /// Two manifests have the same `plugin.id`.
    DuplicateId,
    /// The platform id `wrapt` is used by a plugin.
    PlatformIdUsed,
    /// A `requires` target is not a known plugin.
    RequiresMissing,
    /// `requires` has a cycle.
    RequiresCycle,
    /// A removable plugin is in another plugin's `requires`: removing it would break that plugin
    /// (use `optional` and an availability probe instead, PL5).
    RemovableRequired,
    /// A dependency range is not satisfied by the target's version, or `plugin_api` is not the
    /// SDK major.
    CompatUnsatisfied,
    /// Two plugins declare the same key prefix.
    DuplicateKeyPrefix,
    /// `native.schema` is not a schema of `migrators.toml`.
    SchemaNotInMigrators,
    /// The `migrators.toml` entry of `native.schema` is not the crate at `native.impl_crate`.
    MigratorPathMismatch,
    /// `migrators.toml` cannot be read.
    MigratorsUnreadable,
    /// The lock's `migration_order` is not the schema list of `migrators.toml`.
    MigrationOrderMismatch,
    /// The block order of `migrators.toml` is not the generated migrator plan.
    MigrationPlanStale,
    /// The `plugin` key of a `[[migrator]]` entry is not the id of the plugin whose
    /// `native.schema` it is (or is missing, or names a schema no plugin owns): the db crate
    /// creates each plugin's login role from it.
    MigratorPluginMismatch,
    /// The migrator plan cannot be generated (a `requires` cycle among plugins it orders).
    MigrationPlanInvalid,
    /// The lock's `registration_order` is not a permutation of the plugins, or a plugin registers
    /// before one it requires outside the recorded first-party exceptions.
    RegistrationOrderInvalid,
    /// `wiring.toml` and the lock's plugins disagree, or a post hook names an unknown plugin.
    WiringIncomplete,
    /// `plugins_gen.rs` differs from what `plugin-wiring` would write.
    WiringStale,
    /// `plugins.lock` does not exist.
    LockMissing,
    /// `plugins.lock` differs from what `plugin-lock` would write.
    LockStale,
    /// `plugin.foundation` is set on a manifest that is not scanned from `crates/modules/*`
    /// (ADR-0126 section 1: only first-party native modules can be foundations).
    FoundationNotFirstParty,
    /// A foundation's own `requires` names a plugin that is not core, so a cascade could reach
    /// upwards (ADR-0126 section 1).
    FoundationRequires,
    /// A foundation migrates after a dependent's schema or after the module schemas, registers
    /// after a plugin that requires it, or is named in [`REGISTRATION_EXCEPTIONS`].
    FoundationOrder,
    /// The `delegates` list of a `migrators.toml` entry differs from the one derived from the
    /// manifests (or a non-foundation has one): the delegated scope of ADR-0126 section 2.
    FoundationDelegation,
    /// A key of `provides.directory` does not start with the plugin's id (ADR-0126 section 7).
    DirectoryNamespace,
    /// A plugin with `provides.directory` does not depend on the Directory, or its sections do
    /// not extend the Directory's extension point.
    DirectoryEdge,
    /// A declared key of the Directory has another type than in the committed `plugins.lock`:
    /// values of the old type are stored under it.
    DirectoryKeyTypeChanged,
    /// A key of the Directory in the committed `plugins.lock` is not declared any more: its
    /// values are still stored, and only the lock knows their type.
    DirectoryKeyRemoved,
    /// A creation source of the Directory names a default: every source starts switched off
    /// (ADR-0126 section 6).
    DirectorySourceDefault,
}

impl Rule {
    /// The kebab-case name printed with a violation.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::ManifestUnreadable => "manifest-unreadable",
            Self::SchemaInvalid => "schema-invalid",
            Self::ManifestInvalid => "manifest-invalid",
            Self::DuplicateId => "duplicate-id",
            Self::PlatformIdUsed => "platform-id-used",
            Self::RequiresMissing => "requires-missing",
            Self::RequiresCycle => "requires-cycle",
            Self::RemovableRequired => "removable-required",
            Self::CompatUnsatisfied => "compat-unsatisfied",
            Self::DuplicateKeyPrefix => "duplicate-key-prefix",
            Self::SchemaNotInMigrators => "schema-not-in-migrators",
            Self::MigratorPathMismatch => "migrator-path-mismatch",
            Self::MigratorsUnreadable => "migrators-unreadable",
            Self::MigrationOrderMismatch => "migration-order-mismatch",
            Self::MigrationPlanStale => "migration-plan-stale",
            Self::MigratorPluginMismatch => "migrator-plugin-mismatch",
            Self::MigrationPlanInvalid => "migration-plan-invalid",
            Self::RegistrationOrderInvalid => "registration-order-invalid",
            Self::WiringIncomplete => "wiring-incomplete",
            Self::WiringStale => "wiring-stale",
            Self::LockMissing => "lock-missing",
            Self::LockStale => "lock-stale",
            Self::FoundationNotFirstParty => "foundation-not-first-party",
            Self::FoundationRequires => "foundation-requires",
            Self::FoundationOrder => "foundation-order",
            Self::FoundationDelegation => "foundation-delegation",
            Self::DirectoryNamespace => "directory-namespace",
            Self::DirectoryEdge => "directory-edge",
            Self::DirectoryKeyTypeChanged => "directory-key-type-changed",
            Self::DirectoryKeyRemoved => "directory-key-removed",
            Self::DirectorySourceDefault => "directory-source-default",
        }
    }
}

/// One finding.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Violation {
    /// The rule broken.
    pub rule: Rule,
    /// The file or plugin the finding is about.
    pub subject: String,
    /// What is wrong and how to fix it.
    pub detail: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "error[{}]: {}: {}",
            self.rule.name(),
            self.subject,
            self.detail
        )
    }
}

pub(crate) fn violation(
    rule: Rule,
    subject: impl Into<String>,
    detail: impl Into<String>,
) -> Violation {
    Violation {
        rule,
        subject: subject.into(),
        detail: detail.into(),
    }
}

/// One manifest found in the repository.
#[derive(Debug, Clone)]
pub struct Plugin {
    /// The plugin's directory relative to the root, `/`-separated (the lock's `path`).
    pub path: String,
    /// The parsed manifest.
    pub manifest: Manifest,
    /// Lower-case hex SHA-256 of the manifest file's bytes.
    pub sha256: String,
}

impl Plugin {
    pub(crate) fn id(&self) -> &str {
        &self.manifest.plugin.id
    }
}

/// One `[[migrator]]` entry of `migrators.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migrator {
    /// The schema.
    pub schema: String,
    /// The owning crate's directory relative to the root.
    pub path: String,
    /// The `plugin` key: the id of the plugin that owns the schema, if the entry has one.
    pub plugin: Option<String>,
    /// The `delegates` key of a foundation's entry (ADR-0126 section 2): the plugins whose login
    /// roles may open a delegated scope into the schema. `None` when the key is absent.
    pub delegates: Option<Vec<String>>,
}

/// The manifest files, sorted: `crates/modules/*/wrapt-plugin.json` and
/// `crates/services/integrations/*/wrapt-plugin.json`.
///
/// # Errors
/// When a scan root exists and cannot be listed.
pub fn discover(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for dir in [MODULES_DIR, CONNECTORS_DIR] {
        let dir = root.join(dir);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("listing {}", dir.display())),
        };
        for entry in entries {
            let file = entry?.path().join(manifest::FILE_NAME);
            if file.is_file() {
                out.push(file);
            }
        }
    }
    out.sort();
    Ok(out)
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn sha256_hex(bytes: &[u8]) -> String {
    use fmt::Write;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// Reads every manifest; those that cannot be loaded become violations.
///
/// # Errors
/// When the schema constant is broken or the directory cannot be listed.
pub fn load(root: &Path) -> Result<(Vec<Plugin>, Vec<Violation>)> {
    let schema: serde_json::Value =
        serde_json::from_str(SCHEMA_JSON).context("the embedded plugin schema is not JSON")?;
    let validator = jsonschema::validator_for(&schema)
        .map_err(|e| anyhow::anyhow!("the embedded plugin schema is invalid: {e}"))?;
    let options = Options { first_party: true };
    let mut plugins = Vec::new();
    let mut violations = Vec::new();
    for file in discover(root)? {
        let name = relative(root, &file);
        let bytes = match fs::read(&file) {
            Ok(b) => b,
            Err(e) => {
                violations.push(violation(Rule::ManifestUnreadable, name, e.to_string()));
                continue;
            }
        };
        let Ok(text) = String::from_utf8(bytes.clone()) else {
            violations.push(violation(
                Rule::ManifestUnreadable,
                name,
                "the file is not UTF-8",
            ));
            continue;
        };
        let doc: serde_json::Value = match serde_json::from_str(&text) {
            Ok(doc) => doc,
            Err(e) => {
                violations.push(violation(Rule::ManifestUnreadable, name, e.to_string()));
                continue;
            }
        };
        let errors: Vec<String> = validator
            .iter_errors(&doc)
            .map(|e| format!("{e} (at {})", e.instance_path()))
            .collect();
        if !errors.is_empty() {
            for e in errors {
                violations.push(violation(Rule::SchemaInvalid, name.clone(), e));
            }
            // A rule with a name of its own says more than the schema's "not allowed".
            if let Err(e) = manifest::parse_with(&text, &options)
                && manifest_rule(&e) != Rule::ManifestInvalid
            {
                violations.push(violation(manifest_rule(&e), name, e.to_string()));
            }
            continue;
        }
        match manifest::parse_with(&text, &options) {
            Ok(manifest) => {
                let dir = file.parent().unwrap_or(root);
                plugins.push(Plugin {
                    path: relative(root, dir),
                    manifest,
                    sha256: sha256_hex(&bytes),
                });
            }
            Err(e) => violations.push(violation(manifest_rule(&e), name, e.to_string())),
        }
    }
    Ok((plugins, violations))
}

/// The rule a manifest the SDK refuses breaks.
fn manifest_rule(error: &ManifestError) -> Rule {
    match error {
        ManifestError::DirectoryInvalid { rule, .. } => match rule {
            DirectoryRule::Namespace => Rule::DirectoryNamespace,
            DirectoryRule::Edge => Rule::DirectoryEdge,
            DirectoryRule::SourceDefault => Rule::DirectorySourceDefault,
            DirectoryRule::Tier | DirectoryRule::DataClass | DirectoryRule::Shape => {
                Rule::ManifestInvalid
            }
        },
        _ => Rule::ManifestInvalid,
    }
}

/// The `[[migrator]]` entries of `crates/platform/db/migrators.toml`, in file order.
///
/// # Errors
/// When the file cannot be read or is not the expected shape.
pub fn migrators(root: &Path) -> Result<Vec<Migrator>> {
    let file = root.join(MIGRATORS_PATH);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let doc: toml::Table = text
        .parse()
        .with_context(|| format!("parsing {}", file.display()))?;
    let mut out = Vec::new();
    let Some(entries) = doc.get("migrator").and_then(toml::Value::as_array) else {
        return Ok(out);
    };
    for entry in entries {
        let field = |key: &str| {
            entry
                .get(key)
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
                .with_context(|| format!("a [[migrator]] entry has no `{key}`"))
        };
        out.push(Migrator {
            schema: field("schema")?,
            path: field("path")?,
            plugin: entry
                .get("plugin")
                .and_then(toml::Value::as_str)
                .map(str::to_owned),
            delegates: match entry.get("delegates") {
                None => None,
                Some(v) => Some(
                    v.as_array()
                        .and_then(|a| {
                            a.iter()
                                .map(|x| x.as_str().map(str::to_owned))
                                .collect::<Option<Vec<_>>>()
                        })
                        .context("`delegates` of a [[migrator]] entry must be a list of strings")?,
                ),
            },
        });
    }
    Ok(out)
}

fn duplicates(plugins: &[Plugin]) -> Vec<Violation> {
    let mut out = Vec::new();
    let mut ids: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut prefixes: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for p in plugins {
        ids.entry(p.id()).or_default().push(&p.path);
        if let Some(native) = &p.manifest.native {
            for prefix in &native.key_prefixes {
                prefixes.entry(prefix).or_default().push(p.id());
            }
        }
        if p.id() == "wrapt" {
            out.push(violation(
                Rule::PlatformIdUsed,
                p.path.clone(),
                "the id `wrapt` is the platform's and cannot be a plugin",
            ));
        }
    }
    for (id, paths) in ids {
        if paths.len() > 1 {
            out.push(violation(
                Rule::DuplicateId,
                id,
                format!("the id is used by {}", paths.join(" and ")),
            ));
        }
    }
    for (prefix, owners) in prefixes {
        if owners.len() > 1 {
            out.push(violation(
                Rule::DuplicateKeyPrefix,
                prefix,
                format!("the key prefix is declared by {}", owners.join(" and ")),
            ));
        }
    }
    out
}

fn dependency_problems(plugins: &[Plugin]) -> Vec<Violation> {
    let versions: BTreeMap<&str, &Version> = plugins
        .iter()
        .map(|p| (p.id(), &p.manifest.plugin.version))
        .collect();
    let mut out = Vec::new();
    for p in plugins {
        let deps = &p.manifest.dependencies;
        for (target, range) in &deps.requires {
            match versions.get(target.as_str()) {
                None => out.push(violation(
                    Rule::RequiresMissing,
                    p.id(),
                    format!("requires `{target}`, which is not a plugin in this repository"),
                )),
                Some(version) if !range.matches(version) => out.push(violation(
                    Rule::CompatUnsatisfied,
                    p.id(),
                    format!("requires `{target}` {range}, but its version is {version}"),
                )),
                Some(_) => {}
            }
        }
        for target in deps.requires.keys() {
            if plugins.iter().any(|t| {
                t.id() == target && t.manifest.plugin.removable && !t.manifest.plugin.foundation
            }) {
                out.push(violation(
                    Rule::RemovableRequired,
                    p.id(),
                    format!(
                        "requires `{target}`, which is removable; a removable plugin must not be \
                         required unless it is a foundation (declare it optional)"
                    ),
                ));
            }
        }
        for (target, range) in &deps.optional {
            if let Some(version) = versions.get(target.as_str())
                && !range.matches(version)
            {
                out.push(violation(
                    Rule::CompatUnsatisfied,
                    p.id(),
                    format!("optional `{target}` {range} is not satisfied by version {version}"),
                ));
            }
        }
        if p.manifest.compat.plugin_api != PLUGIN_API.to_string() {
            out.push(violation(
                Rule::CompatUnsatisfied,
                p.id(),
                format!(
                    "compat.plugin_api is {:?}, the SDK major is {PLUGIN_API}",
                    p.manifest.compat.plugin_api
                ),
            ));
        }
    }
    out
}

/// The `requires` cycles, each as `a -> b -> a`. Targets that are not plugins are ignored.
fn cycles(plugins: &[Plugin]) -> Vec<Vec<String>> {
    let edges: BTreeMap<&str, Vec<&str>> = plugins
        .iter()
        .map(|p| {
            (
                p.id(),
                p.manifest
                    .dependencies
                    .requires
                    .keys()
                    .map(String::as_str)
                    .collect(),
            )
        })
        .collect();
    // 0 = unvisited, 1 = on the stack, 2 = done
    let mut state: BTreeMap<&str, u8> = BTreeMap::new();
    let mut found = Vec::new();
    fn visit<'a>(
        node: &'a str,
        edges: &BTreeMap<&'a str, Vec<&'a str>>,
        state: &mut BTreeMap<&'a str, u8>,
        stack: &mut Vec<&'a str>,
        found: &mut Vec<Vec<String>>,
    ) {
        state.insert(node, 1);
        stack.push(node);
        for &next in edges.get(node).map_or(&[][..], Vec::as_slice) {
            if !edges.contains_key(next) {
                continue;
            }
            match state.get(next).copied().unwrap_or(0) {
                0 => visit(next, edges, state, stack, found),
                1 => {
                    let start = stack.iter().position(|n| *n == next).unwrap_or(0);
                    let mut cycle: Vec<String> =
                        stack[start..].iter().map(|s| (*s).to_owned()).collect();
                    cycle.push(next.to_owned());
                    found.push(cycle);
                }
                _ => {}
            }
        }
        stack.pop();
        state.insert(node, 2);
    }
    for &id in edges.keys() {
        if state.get(id).copied().unwrap_or(0) == 0 {
            visit(id, &edges, &mut state, &mut Vec::new(), &mut found);
        }
    }
    found
}

fn native_problems(plugins: &[Plugin], migrators: &[Migrator]) -> Vec<Violation> {
    let mut out = Vec::new();
    for p in plugins {
        let Some(native) = &p.manifest.native else {
            continue;
        };
        let Some(schema) = &native.schema else {
            continue;
        };
        match migrators.iter().find(|m| &m.schema == schema) {
            None => out.push(violation(
                Rule::SchemaNotInMigrators,
                p.id(),
                format!("native.schema `{schema}` is not a schema in {MIGRATORS_PATH}"),
            )),
            Some(m) => {
                if m.plugin.as_deref() != Some(p.id()) {
                    out.push(violation(
                        Rule::MigratorPluginMismatch,
                        p.id(),
                        format!(
                            "the {MIGRATORS_PATH} entry of schema `{schema}` has plugin = {:?}, \
                             expected plugin = \"{}\"",
                            m.plugin.as_deref().unwrap_or(""),
                            p.id()
                        ),
                    ));
                }
                if let Some(impl_crate) = &native.impl_crate
                    && impl_crate.trim_end_matches('/') != m.path
                {
                    out.push(violation(
                        Rule::MigratorPathMismatch,
                        p.id(),
                        format!(
                            "native.impl_crate is {impl_crate:?}, but {MIGRATORS_PATH} puts \
                             schema `{schema}` in {:?}",
                            m.path
                        ),
                    ));
                }
            }
        }
    }
    // A `plugin` key on a schema that no plugin owns names nobody's role.
    for m in migrators {
        if let Some(plugin) = &m.plugin
            && !plugins.iter().any(|p| {
                p.manifest.native.as_ref().and_then(|n| n.schema.as_ref()) == Some(&m.schema)
            })
        {
            out.push(violation(
                Rule::MigratorPluginMismatch,
                MIGRATORS_PATH,
                format!(
                    "schema `{}` has plugin = {plugin:?}, but no plugin manifest has \
                     native.schema `{}`",
                    m.schema, m.schema
                ),
            ));
        }
    }
    out
}

/// The plugins that may open a delegated scope into each foundation (ADR-0126 sections 1 and 2),
/// keyed by foundation id: the native plugins whose `requires` or `optional` names it, sorted and
/// unique. A foundation with no dependents has no entry.
pub fn derived_delegates(plugins: &[Plugin]) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for f in plugins.iter().filter(|p| p.manifest.plugin.foundation) {
        let dependents: BTreeSet<String> = plugins
            .iter()
            .filter(|d| d.id() != f.id() && d.manifest.native.is_some())
            .filter(|d| {
                let deps = &d.manifest.dependencies;
                deps.requires.contains_key(f.id()) || deps.optional.contains_key(f.id())
            })
            .map(|d| d.id().to_owned())
            .collect();
        if !dependents.is_empty() {
            out.insert(f.id().to_owned(), dependents);
        }
    }
    out.into_iter()
        .map(|(k, v)| (k, v.into_iter().collect()))
        .collect()
}

/// The foundation rules that need only the manifests and `migrators.toml` (ADR-0126 section 1):
/// `foundation-not-first-party`, `foundation-requires`, the migration half of `foundation-order`
/// and `foundation-delegation`.
fn foundation_problems(plugins: &[Plugin], migrators: &[Migrator]) -> Vec<Violation> {
    let mut out = Vec::new();
    let by_id: BTreeMap<&str, &Plugin> = plugins.iter().map(|p| (p.id(), p)).collect();
    let schema_of = |p: &Plugin| p.manifest.native.as_ref().and_then(|n| n.schema.clone());
    let foundation_schemas: BTreeSet<String> = plugins
        .iter()
        .filter(|p| p.manifest.plugin.foundation)
        .filter_map(schema_of)
        .collect();
    let at = |schema: &str| migrators.iter().position(|m| m.schema == schema);
    let derived = derived_delegates(plugins);
    for f in plugins.iter().filter(|p| p.manifest.plugin.foundation) {
        if !f.path.starts_with(&format!("{MODULES_DIR}/")) {
            out.push(violation(
                Rule::FoundationNotFirstParty,
                f.id(),
                format!(
                    "plugin.foundation is set, but the manifest is in {:?}; only a first-party \
                     manifest under {MODULES_DIR}/ can be a foundation",
                    f.path
                ),
            ));
        }
        for target in f.manifest.dependencies.requires.keys() {
            if let Some(t) = by_id.get(target.as_str())
                && !t.manifest.plugin.core
            {
                out.push(violation(
                    Rule::FoundationRequires,
                    f.id(),
                    format!(
                        "the foundation requires `{target}`, which is not a core plugin; a \
                         foundation may require only core plugins"
                    ),
                ));
            }
        }
        let Some(schema) = schema_of(f) else { continue };
        let Some(own) = at(&schema) else { continue };
        for (i, m) in migrators.iter().enumerate() {
            let module_or_later = group_rank(m) >= 2 && !foundation_schemas.contains(&m.schema);
            if i < own && module_or_later {
                out.push(violation(
                    Rule::FoundationOrder,
                    f.id(),
                    format!(
                        "schema `{schema}` migrates after `{}`; a foundation's schema comes \
                         after the platform and service schemas and before the module schemas",
                        m.schema
                    ),
                ));
            } else if i > own && group_rank(m) < 2 {
                out.push(violation(
                    Rule::FoundationOrder,
                    f.id(),
                    format!(
                        "schema `{schema}` migrates before the platform or service schema `{}`; \
                         a foundation's schema comes after them",
                        m.schema
                    ),
                ));
            }
        }
        for d in plugins.iter().filter(|d| {
            let deps = &d.manifest.dependencies;
            deps.requires.contains_key(f.id()) || deps.optional.contains_key(f.id())
        }) {
            if let Some(dep_at) = schema_of(d).and_then(|s| at(&s))
                && dep_at < own
            {
                out.push(violation(
                    Rule::FoundationOrder,
                    f.id(),
                    format!(
                        "schema `{schema}` migrates after the schema of `{}`, which depends on it",
                        d.id()
                    ),
                ));
            }
        }
    }
    for m in migrators {
        let owner = plugins
            .iter()
            .find(|p| schema_of(p).as_deref() == Some(&m.schema));
        let subject = m.plugin.clone().unwrap_or_else(|| m.schema.clone());
        let is_foundation = owner.is_some_and(|p| p.manifest.plugin.foundation);
        if !is_foundation {
            if m.delegates.is_some() {
                out.push(violation(
                    Rule::FoundationDelegation,
                    subject,
                    format!(
                        "the {MIGRATORS_PATH} entry of schema `{}` has `delegates`, but its plugin \
                         is not a foundation; remove it",
                        m.schema
                    ),
                ));
            }
            continue;
        }
        let Some(owner) = owner else { continue };
        let expected = derived.get(owner.id()).cloned().unwrap_or_default();
        let actual = m.delegates.clone().unwrap_or_default();
        if actual != expected {
            let missing: Vec<&String> = expected.iter().filter(|e| !actual.contains(e)).collect();
            let extra: Vec<&String> = actual.iter().filter(|a| !expected.contains(a)).collect();
            out.push(violation(
                Rule::FoundationDelegation,
                subject,
                format!(
                    "`delegates` is {actual:?}, but the plugins that require or optionally use \
                     `{}` are {expected:?} (missing {missing:?}, extra {extra:?}); run \
                     `cargo xtask plugin-migrations` and commit it",
                    owner.id()
                ),
            ));
        }
    }
    out
}

/// The ids in topological order of `requires`; among ready plugins the one whose schema comes
/// first in `migrators.toml` goes first (a plugin without a migrator after all of them, by id).
///
/// # Errors
/// The ids left over when `requires` has a cycle.
pub fn topological_order(
    plugins: &[Plugin],
    migrators: &[Migrator],
) -> std::result::Result<Vec<String>, Vec<String>> {
    let position = |p: &Plugin| {
        let schema = p.manifest.native.as_ref().and_then(|n| n.schema.as_deref());
        let at = schema.and_then(|s| migrators.iter().position(|m| m.schema == s));
        (at.unwrap_or(usize::MAX), p.id().to_owned())
    };
    let mut remaining: Vec<&Plugin> = plugins.iter().collect();
    remaining.sort_by_key(|p| position(p));
    let known: BTreeSet<&str> = plugins.iter().map(Plugin::id).collect();
    let mut done: BTreeSet<String> = BTreeSet::new();
    let mut order = Vec::new();
    while !remaining.is_empty() {
        let ready = remaining.iter().position(|p| {
            p.manifest
                .dependencies
                .requires
                .keys()
                .all(|r| done.contains(r) || !known.contains(r.as_str()))
        });
        let Some(at) = ready else {
            return Err(remaining.iter().map(|p| p.id().to_owned()).collect());
        };
        let p = remaining.remove(at);
        done.insert(p.id().to_owned());
        order.push(p.id().to_owned());
    }
    Ok(order)
}

/// The frozen `migration_order` of a committed lock, when it parses.
fn frozen_of(lock_text: &str) -> Option<Vec<String>> {
    frozen_list(lock_text, "migration_order")
}

/// The frozen `registration_order` of a committed lock, when it parses.
pub(crate) fn frozen_registration_of(lock_text: &str) -> Option<Vec<String>> {
    frozen_list(lock_text, "registration_order")
}

fn frozen_list(lock_text: &str, key: &str) -> Option<Vec<String>> {
    let doc: serde_json::Value = serde_json::from_str(lock_text).ok()?;
    let list = doc.get(key)?.as_array()?;
    Some(
        list.iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
    )
}

/// The schemas that existed before the generated plan (the first-party schemas of ADR-0003 and
/// ADR-0115): the only schemas whose order the lock freezes, because an existing database's
/// migration history depends on it. A schema that is not listed here is placed by the plan from
/// its group and `requires` on every run, however often the lock was generated.
pub const LEGACY_MIGRATION_ORDER: [&str; 33] = [
    "identity",
    "projects",
    "graph",
    "events",
    "audit",
    "jobs",
    "settings",
    "api",
    "files",
    "mail",
    "search",
    "ai",
    "console",
    "integrations",
    "privacy",
    "plugins",
    "shell",
    "notes",
    "threads",
    "tasks",
    "loops",
    "meetings",
    "crm",
    "analytics",
    "experiments",
    "web",
    "product",
    "revenue",
    "boards",
    "campaigns",
    "outreach",
    "fx_widgets",
    "fx_gadgets",
];

/// The first-party plugins that existed before the generated registration order: the only ids
/// whose registration order the lock freezes (Threads registers before Loops, which it requires).
pub const LEGACY_REGISTRATION_ORDER: [&str; 15] = [
    "tasks",
    "ab-tests",
    "notes",
    "boards",
    "threads",
    "loops",
    "meetings",
    "crm",
    "campaigns",
    "mail",
    "shell",
    "analytics",
    "web-analytics",
    "product-analytics",
    "revenue",
];

/// The group of a migrator in the declared order (platform, service, module, fixture), from its
/// crate path. The projects registry sits under `crates/services` but counts as platform.
fn group_rank(m: &Migrator) -> u8 {
    if m.schema == "projects" || m.path.starts_with("crates/platform/") {
        0
    } else if m.path.starts_with("crates/services/") {
        1
    } else if m.path.starts_with("crates/fixtures/") {
        3
    } else {
        2
    }
}

/// The migrator plan: the schemas of `migrators.toml` in the order the migrators run, group by
/// group (platform, services, modules, fixtures). Within a group:
///
/// 0. the schemas of foundations (ADR-0126), in the order of `requires` among them: they lead
///    their group, so a foundation migrates after the platform and service schemas and before
///    the frozen module schemas;
/// 1. the legacy schemas (`frozen` restricted to [`LEGACY_MIGRATION_ORDER`]) keep the order of
///    `frozen`, for the schemas still in the file; `frozen` is the lock's `migration_order`;
/// 2. then the other schemas no plugin owns, in file order;
/// 3. then the schemas of the other plugins, in topological order of `requires`, ties broken by
///    plugin id. This is recomputed on every run, so a plugin that adds a `requires` later is
///    reordered after what it requires.
///
/// # Errors
/// The plugin ids left over when `requires` has a cycle among the plugins step 3 orders.
pub fn migration_plan(
    frozen: &[String],
    plugins: &[Plugin],
    migrators: &[Migrator],
) -> std::result::Result<Vec<String>, Vec<String>> {
    let in_file: BTreeMap<&str, &Migrator> =
        migrators.iter().map(|m| (m.schema.as_str(), m)).collect();
    let foundation_schemas: BTreeSet<String> = plugins
        .iter()
        .filter(|p| p.manifest.plugin.foundation)
        .filter_map(|p| p.manifest.native.as_ref().and_then(|n| n.schema.clone()))
        .collect();
    let mut legacy: Vec<String> = Vec::new();
    for schema in frozen {
        // A foundation is never legacy: it goes before the frozen module schemas (ADR-0126).
        if in_file.contains_key(schema.as_str())
            && LEGACY_MIGRATION_ORDER.contains(&schema.as_str())
            && !foundation_schemas.contains(schema)
            && !legacy.contains(schema)
        {
            legacy.push(schema.clone());
        }
    }
    let owned = |p: &Plugin| p.manifest.native.as_ref().and_then(|n| n.schema.clone());
    let owners: BTreeSet<String> = plugins.iter().filter_map(owned).collect();
    // The other schemas no plugin owns, in file order.
    let mut rest: Vec<String> = migrators
        .iter()
        .filter(|m| !legacy.contains(&m.schema) && !owners.contains(&m.schema))
        .map(|m| m.schema.clone())
        .collect();
    // The plugins whose schema is not legacy: ordered by `requires`.
    let mut remaining: Vec<&Plugin> = plugins
        .iter()
        .filter(|p| owned(p).is_none_or(|s| !legacy.contains(&s)))
        .collect();
    let known: BTreeSet<&str> = remaining.iter().map(|p| p.id()).collect();
    let mut done: BTreeSet<String> = BTreeSet::new();
    let mut by_requires: Vec<String> = Vec::new();
    while !remaining.is_empty() {
        let next = remaining
            .iter()
            .filter(|p| {
                p.manifest
                    .dependencies
                    .requires
                    .keys()
                    .all(|r| done.contains(r) || !known.contains(r.as_str()))
            })
            .min_by(|a, b| a.id().cmp(b.id()))
            .map(|p| p.id().to_owned());
        let Some(id) = next else {
            let mut left: Vec<String> = remaining.iter().map(|p| p.id().to_owned()).collect();
            left.sort();
            return Err(left);
        };
        let at = remaining.iter().position(|p| p.id() == id).unwrap_or(0);
        let p = remaining.remove(at);
        if let Some(schema) = owned(p)
            && in_file.contains_key(schema.as_str())
            && !by_requires.contains(&schema)
        {
            by_requires.push(schema);
        }
        done.insert(id);
    }
    rest.retain(|s| !by_requires.contains(s));
    // The foundations' schemas lead their group, in the order of `requires` among them.
    let (foundations, by_requires): (Vec<String>, Vec<String>) = by_requires
        .into_iter()
        .partition(|s| foundation_schemas.contains(s));
    let mut plan: Vec<String> = Vec::new();
    for rank in 0..4 {
        for list in [&foundations, &legacy, &rest, &by_requires] {
            plan.extend(
                list.iter()
                    .filter(|s| {
                        in_file
                            .get(s.as_str())
                            .is_some_and(|m| group_rank(m) == rank)
                    })
                    .cloned(),
            );
        }
    }
    Ok(plan)
}

/// `migrators.toml` with its `[[migrator]]` blocks in the order of `plan`; every other byte
/// (the preamble and the tail from the first non-`[[migrator]]` table on) is kept.
///
/// # Errors
/// When the plan and the file's blocks are not the same set of schemas.
pub fn reorder_migrators(text: &str, plan: &[String]) -> Result<String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let is_header = |l: &str| l.trim_end() == "[[migrator]]";
    let Some(first) = lines.iter().position(|l| is_header(l)) else {
        anyhow::bail!("{MIGRATORS_PATH} has no [[migrator]] block");
    };
    // The tail starts at the first other table header, together with the comment lines above it.
    let mut tail_at = lines.len();
    if let Some(other) = lines
        .iter()
        .enumerate()
        .skip(first)
        .find(|(_, l)| l.starts_with("[[") && !is_header(l))
        .map(|(i, _)| i)
    {
        tail_at = other;
        while tail_at > first && lines[tail_at - 1].starts_with('#') {
            tail_at -= 1;
        }
    }
    let mut blocks: Vec<(String, String)> = Vec::new();
    let mut i = first;
    while i < tail_at {
        let mut j = i + 1;
        while j < tail_at && !is_header(lines[j]) {
            j += 1;
        }
        let mut body: Vec<&str> = lines[i..j].to_vec();
        while body.last().is_some_and(|l| l.trim().is_empty()) {
            body.pop();
        }
        let schema = body
            .iter()
            .find_map(|l| l.strip_prefix("schema = \"")?.split('"').next())
            .with_context(|| format!("a [[migrator]] block has no schema:\n{}", body.concat()))?
            .to_owned();
        blocks.push((schema, body.concat()));
        i = j;
    }
    let mut by_schema: BTreeMap<String, String> = BTreeMap::new();
    for (schema, body) in blocks {
        if by_schema.insert(schema.clone(), body).is_some() {
            anyhow::bail!("schema `{schema}` is listed twice in {MIGRATORS_PATH}");
        }
    }
    if by_schema.len() != plan.len() || plan.iter().any(|s| !by_schema.contains_key(s)) {
        anyhow::bail!(
            "the plan {plan:?} and the blocks of {MIGRATORS_PATH} are not the same schemas"
        );
    }
    let mut out: String = lines[..first].concat();
    let ordered: Vec<&str> = plan
        .iter()
        .filter_map(|s| by_schema.get(s))
        .map(String::as_str)
        .collect();
    out.push_str(&ordered.join("\n"));
    if tail_at < lines.len() {
        out.push('\n');
        out.push_str(&lines[tail_at..].concat());
    }
    Ok(out)
}

/// The derived `delegates` lists keyed by the foundation's schema.
fn plugins_delegates(plugins: &[Plugin]) -> BTreeMap<String, Vec<String>> {
    let derived = derived_delegates(plugins);
    plugins
        .iter()
        .filter_map(|p| {
            let schema = p.manifest.native.as_ref()?.schema.clone()?;
            Some((schema, derived.get(p.id())?.clone()))
        })
        .collect()
}

/// `text` with the `delegates` line of every `[[migrator]]` block set from `by_schema` (a
/// foundation's entry gets one right after its `plugin` key; every other block has none).
fn with_delegates(text: &str, by_schema: &BTreeMap<String, Vec<String>>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut schema = String::new();
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("delegates =") {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("schema = \"") {
            schema = rest.split('"').next().unwrap_or_default().to_owned();
        }
        out.push_str(line);
        if trimmed.starts_with("plugin =")
            && let Some(list) = by_schema.get(&schema)
        {
            let quoted: Vec<String> = list.iter().map(|d| format!("\"{d}\"")).collect();
            out.push_str(&format!("delegates = [{}]\n", quoted.join(", ")));
        }
    }
    out
}

/// `plugin-migrations`: rewrites the block order of `migrators.toml` to the generated plan, or
/// with `check_only` verifies it. The plan is generated from `plugins.lock` and the manifests.
///
/// # Errors
/// When the repository cannot be read or the file cannot be written.
pub fn migrations(root: &Path, check_only: bool) -> Result<Vec<Violation>> {
    let (plugins, mut violations) = load(root)?;
    violations.extend(dependency_problems(&plugins));
    let migrators = migrators(root)?;
    let frozen = fs::read_to_string(root.join(LOCK_PATH))
        .ok()
        .and_then(|text| frozen_of(&text))
        .unwrap_or_else(|| migrators.iter().map(|m| m.schema.clone()).collect());
    let plan = match migration_plan(&frozen, &plugins, &migrators) {
        Ok(plan) => plan,
        Err(left) => {
            violations.push(violation(
                Rule::MigrationPlanInvalid,
                MIGRATORS_PATH,
                format!("requires cannot be ordered; left over: {}", left.join(", ")),
            ));
            return Ok(violations);
        }
    };
    if !violations.is_empty() {
        violations.sort();
        return Ok(violations);
    }
    let path = root.join(MIGRATORS_PATH);
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let fresh = with_delegates(
        &reorder_migrators(&text, &plan)?,
        &plugins_delegates(&plugins),
    );
    if fresh == text {
        return Ok(Vec::new());
    }
    if check_only {
        return Ok(vec![violation(
            Rule::MigrationPlanStale,
            MIGRATORS_PATH,
            "the block order differs from the generated migrator plan; run \
             `cargo xtask plugin-migrations` and commit it",
        )]);
    }
    fs::write(&path, fresh).with_context(|| format!("writing {}", path.display()))?;
    Ok(Vec::new())
}

/// `cargo xtask plugin-migrations [--check]`.
///
/// # Errors
/// When the repository cannot be read or the file cannot be written.
pub fn run_migrations(
    manifest_path: Option<&Path>,
    root: Option<&Path>,
    check_only: bool,
) -> Result<i32> {
    let root = resolve_root(manifest_path, root)?;
    let violations = migrations(&root, check_only)?;
    if violations.is_empty() && !check_only {
        println!("wrote {MIGRATORS_PATH}");
        return Ok(0);
    }
    Ok(report("plugin-migrations", &violations))
}

#[derive(Serialize)]
struct LockEntry<'a> {
    id: &'a str,
    version: String,
    path: &'a str,
    manifest_sha256: &'a str,
    /// The keys the plugin adds to the Directory and their types, which never change.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    directory_keys: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct Lock<'a> {
    version: u32,
    order: Vec<String>,
    migration_order: Vec<String>,
    registration_order: Vec<String>,
    plugins: Vec<LockEntry<'a>>,
}

/// The text `plugin-lock` writes: JSON with two-space indentation and one final newline.
/// `plugins` are listed in `order`.
///
/// # Errors
/// The ids involved in a `requires` cycle.
pub fn render_lock(
    plugins: &[Plugin],
    migrators: &[Migrator],
    frozen: Option<&[String]>,
) -> std::result::Result<String, Vec<String>> {
    render_lock_with(plugins, migrators, frozen, None)
}

/// [`render_lock`] with the frozen `registration_order` too: it keeps its order for the plugins
/// still present, and plugins it does not list follow in `order` (topological) order. With no
/// frozen list the registration order is `order`.
///
/// # Errors
/// The ids involved in a `requires` cycle.
pub fn render_lock_with(
    plugins: &[Plugin],
    migrators: &[Migrator],
    frozen: Option<&[String]>,
    frozen_registration: Option<&[String]>,
) -> std::result::Result<String, Vec<String>> {
    let order = topological_order(plugins, migrators)?;
    let mut registration_order: Vec<String> = Vec::new();
    for id in frozen_registration.unwrap_or_default() {
        // Only the first-party legacy order is frozen; anything else follows `requires`.
        if LEGACY_REGISTRATION_ORDER.contains(&id.as_str())
            && order.contains(id)
            && !registration_order.contains(id)
        {
            registration_order.push(id.clone());
        }
    }
    for id in &order {
        if !registration_order.contains(id) {
            registration_order.push(id.clone());
        }
    }
    // A foundation registers before every plugin that requires it (ADR-0126): it moves to just
    // after the last plugin it requires, or to the front.
    for f in plugins.iter().filter(|p| p.manifest.plugin.foundation) {
        registration_order.retain(|id| id != f.id());
        let at = f
            .manifest
            .dependencies
            .requires
            .keys()
            .filter_map(|r| registration_order.iter().position(|id| id == r))
            .max()
            .map_or(0, |i| i + 1);
        registration_order.insert(at, f.id().to_owned());
    }
    let file_order: Vec<String> = migrators.iter().map(|m| m.schema.clone()).collect();
    let migration_order = migration_plan(frozen.unwrap_or(&file_order), plugins, migrators)?;
    let by_id: BTreeMap<&str, &Plugin> = plugins.iter().map(|p| (p.id(), p)).collect();
    let entries = order
        .iter()
        .filter_map(|id| by_id.get(id.as_str()))
        .map(|p| LockEntry {
            id: p.id(),
            version: p.manifest.plugin.version.to_string(),
            path: &p.path,
            manifest_sha256: &p.sha256,
            directory_keys: p.manifest.provides.directory.key_types(),
        })
        .collect();
    let lock = Lock {
        version: 1,
        order,
        migration_order,
        registration_order,
        plugins: entries,
    };
    let mut text = serde_json::to_string_pretty(&lock).unwrap_or_default();
    text.push('\n');
    Ok(text)
}

/// Every static check; the violations are sorted.
///
/// # Errors
/// When the repository cannot be read at all (not when it breaks a rule).
pub fn check(root: &Path) -> Result<Vec<Violation>> {
    let (plugins, mut violations) = load(root)?;
    violations.extend(duplicates(&plugins));
    violations.extend(dependency_problems(&plugins));
    let cyclic = cycles(&plugins);
    for cycle in &cyclic {
        violations.push(violation(
            Rule::RequiresCycle,
            cycle[0].clone(),
            format!("requires cycle {}", cycle.join(" -> ")),
        ));
    }
    let migrators = match migrators(root) {
        Ok(m) => m,
        Err(e) => {
            violations.push(violation(
                Rule::MigratorsUnreadable,
                MIGRATORS_PATH,
                format!("{e:#}"),
            ));
            violations.sort();
            return Ok(violations);
        }
    };
    violations.extend(native_problems(&plugins, &migrators));
    violations.extend(foundation_problems(&plugins, &migrators));
    violations.extend(lock_problems(root, &plugins, &migrators, cyclic.is_empty()));
    violations.extend(crate::plugin_wiring::completeness(root, &plugins));
    if cyclic.is_empty() {
        violations.extend(plan_problems(root, &plugins, &migrators));
    }
    violations.sort();
    violations.dedup();
    Ok(violations)
}

fn lock_problems(
    root: &Path,
    plugins: &[Plugin],
    migrators: &[Migrator],
    acyclic: bool,
) -> Vec<Violation> {
    let mut out = Vec::new();
    let Ok(committed) = fs::read_to_string(root.join(LOCK_PATH)) else {
        out.push(violation(
            Rule::LockMissing,
            LOCK_PATH,
            "the file does not exist; run `cargo xtask plugin-lock` and commit it",
        ));
        return out;
    };
    let expected: Vec<&str> = migrators.iter().map(|m| m.schema.as_str()).collect();
    if let Ok(doc) = serde_json::from_str::<serde_json::Value>(&committed) {
        let listed: Option<Vec<&str>> = doc
            .get("migration_order")
            .and_then(serde_json::Value::as_array)
            .map(|a| a.iter().filter_map(serde_json::Value::as_str).collect());
        if listed.as_deref() != Some(expected.as_slice()) {
            out.push(violation(
                Rule::MigrationOrderMismatch,
                LOCK_PATH,
                format!(
                    "migration_order must equal the schemas of {MIGRATORS_PATH} in file order \
                     (frozen); the lock has {listed:?}"
                ),
            ));
        }
    }
    out.extend(registration_problems(&committed, plugins));
    out.extend(changed_directory_keys(&committed, plugins));
    if !acyclic {
        return out;
    }
    match render_lock_with(
        plugins,
        migrators,
        frozen_of(&committed).as_deref(),
        frozen_registration_of(&committed).as_deref(),
    ) {
        Ok(fresh) if fresh == committed => {}
        Ok(_) => out.push(violation(
            Rule::LockStale,
            LOCK_PATH,
            "the file differs from the manifests; run `cargo xtask plugin-lock` and commit it",
        )),
        Err(_) => {}
    }
    out
}

/// The keys of `provides.directory` whose type is not the one the committed lock recorded, and the
/// recorded ones that are gone: the values stored under them have the old type, so a new type needs
/// a new key, and a key that was dropped could come back with any (ADR-0126 section 7).
fn changed_directory_keys(committed: &str, plugins: &[Plugin]) -> Vec<Violation> {
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(committed) else {
        return Vec::new();
    };
    let entries = doc.get("plugins").and_then(serde_json::Value::as_array);
    let mut out = Vec::new();
    for entry in entries.into_iter().flatten() {
        let Some(before) = entry
            .get("directory_keys")
            .and_then(|keys| serde_json::from_value(keys.clone()).ok())
        else {
            continue;
        };
        let Some(p) = plugins
            .iter()
            .find(|p| entry.get("id").and_then(serde_json::Value::as_str) == Some(p.id()))
        else {
            continue;
        };
        let after = p.manifest.provides.directory.key_types();
        for key in removed_keys(&before, &after) {
            out.push(violation(
                Rule::DirectoryKeyRemoved,
                p.id(),
                format!("`{key}` is not declared any more; its values are stored, so keep it"),
            ));
        }
        for (key, old, new) in changed_keys(&before, &after) {
            out.push(violation(
                Rule::DirectoryKeyTypeChanged,
                p.id(),
                format!(
                    "`{key}` was {old:?} and is {new:?} now; values of the old type are stored \
                     under it, so give the new type a new key"
                ),
            ));
        }
    }
    out
}

/// The committed `registration_order` against the plugins: a permutation of them, and every
/// plugin after what it requires except the recorded first-party exceptions.
pub(crate) fn registration_problems(committed: &str, plugins: &[Plugin]) -> Vec<Violation> {
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(committed) else {
        return Vec::new();
    };
    let Some(list) = doc
        .get("registration_order")
        .and_then(serde_json::Value::as_array)
    else {
        return vec![violation(
            Rule::RegistrationOrderInvalid,
            LOCK_PATH,
            "registration_order is missing; run `cargo xtask plugin-lock` and commit it",
        )];
    };
    let listed: Vec<&str> = list.iter().filter_map(serde_json::Value::as_str).collect();
    let known: BTreeSet<&str> = plugins.iter().map(Plugin::id).collect();
    let mut out = Vec::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for id in &listed {
        if !known.contains(id) {
            out.push(violation(
                Rule::RegistrationOrderInvalid,
                LOCK_PATH,
                format!("registration_order lists `{id}`, which is not a plugin"),
            ));
        } else if !seen.insert(id) {
            out.push(violation(
                Rule::RegistrationOrderInvalid,
                LOCK_PATH,
                format!("registration_order lists `{id}` more than once"),
            ));
        }
    }
    for id in &known {
        if !listed.contains(id) {
            out.push(violation(
                Rule::RegistrationOrderInvalid,
                LOCK_PATH,
                format!(
                    "registration_order does not list `{id}`; run `cargo xtask plugin-lock` \
                     and commit it"
                ),
            ));
        }
    }
    let foundations: BTreeSet<&str> = plugins
        .iter()
        .filter(|p| p.manifest.plugin.foundation)
        .map(Plugin::id)
        .collect();
    for (plugin, required) in REGISTRATION_EXCEPTIONS {
        for named in [plugin, required] {
            if foundations.contains(named) {
                out.push(violation(
                    Rule::FoundationOrder,
                    *named,
                    format!(
                        "`{named}` is a foundation, but REGISTRATION_EXCEPTIONS \
                         ({plugin} before {required}) names it; no exception may name a foundation"
                    ),
                ));
            }
        }
    }
    let position = |id: &str| listed.iter().position(|x| *x == id);
    for p in plugins {
        let Some(at) = position(p.id()) else { continue };
        for required in p.manifest.dependencies.requires.keys() {
            let Some(req_at) = position(required) else {
                continue;
            };
            if req_at > at && foundations.contains(required.as_str()) {
                out.push(violation(
                    Rule::FoundationOrder,
                    required.clone(),
                    format!(
                        "`{}` registers before `{required}`, a foundation it requires; a \
                         foundation registers before every plugin that requires it",
                        p.id()
                    ),
                ));
            } else if req_at > at && !REGISTRATION_EXCEPTIONS.contains(&(p.id(), required.as_str()))
            {
                out.push(violation(
                    Rule::RegistrationOrderInvalid,
                    LOCK_PATH,
                    format!(
                        "`{}` registers before `{required}`, which it requires; only the \
                         first-party exceptions {REGISTRATION_EXCEPTIONS:?} may",
                        p.id()
                    ),
                ));
            }
        }
    }
    out
}

/// The generated migrator plan against the committed block order of `migrators.toml`.
fn plan_problems(root: &Path, plugins: &[Plugin], migrators: &[Migrator]) -> Vec<Violation> {
    let Some(frozen) = fs::read_to_string(root.join(LOCK_PATH))
        .ok()
        .and_then(|text| frozen_of(&text))
    else {
        return Vec::new();
    };
    match migration_plan(&frozen, plugins, migrators) {
        Err(left) => vec![violation(
            Rule::MigrationPlanInvalid,
            MIGRATORS_PATH,
            format!("requires cannot be ordered; left over: {}", left.join(", ")),
        )],
        Ok(plan) => {
            let file: Vec<&str> = migrators.iter().map(|m| m.schema.as_str()).collect();
            if plan.iter().map(String::as_str).eq(file.iter().copied()) {
                Vec::new()
            } else {
                vec![violation(
                    Rule::MigrationPlanStale,
                    MIGRATORS_PATH,
                    format!(
                        "the block order is {file:?} but the generated migrator plan is {plan:?}; \
                         run `cargo xtask plugin-migrations` and commit it"
                    ),
                )]
            }
        }
    }
}

/// Writes `plugins.lock`, or with `check_only` verifies it is current.
///
/// # Errors
/// When the repository cannot be read or the lock cannot be written.
pub fn lock(root: &Path, check_only: bool) -> Result<Vec<Violation>> {
    let (plugins, mut violations) = load(root)?;
    violations.extend(dependency_problems(&plugins));
    let cyclic = cycles(&plugins);
    for cycle in &cyclic {
        violations.push(violation(
            Rule::RequiresCycle,
            cycle[0].clone(),
            format!("requires cycle {}", cycle.join(" -> ")),
        ));
    }
    let committed = fs::read_to_string(root.join(LOCK_PATH)).ok();
    if let Some(committed) = &committed {
        violations.extend(changed_directory_keys(committed, &plugins));
    }
    if !violations.is_empty() {
        violations.sort();
        return Ok(violations);
    }
    let migrators = migrators(root)?;
    let frozen = committed.as_deref().and_then(frozen_of);
    let frozen_registration = committed.as_deref().and_then(frozen_registration_of);
    let fresh = render_lock_with(
        &plugins,
        &migrators,
        frozen.as_deref(),
        frozen_registration.as_deref(),
    )
    .map_err(|left| {
        anyhow::anyhow!("requires cannot be ordered; left over: {}", left.join(", "))
    })?;
    let path = root.join(LOCK_PATH);
    if check_only {
        let committed = fs::read_to_string(&path).ok();
        return Ok(match committed {
            None => vec![violation(
                Rule::LockMissing,
                LOCK_PATH,
                "the file does not exist; run `cargo xtask plugin-lock` and commit it",
            )],
            Some(text) if text != fresh => vec![violation(
                Rule::LockStale,
                LOCK_PATH,
                "the file differs from the manifests; run `cargo xtask plugin-lock` and commit it",
            )],
            Some(_) => Vec::new(),
        });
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

fn report(what: &str, violations: &[Violation]) -> i32 {
    if violations.is_empty() {
        println!("{what}: ok");
        return 0;
    }
    for v in violations {
        eprintln!("{v}");
    }
    eprintln!("{what}: {} violation(s)", violations.len());
    1
}

/// `cargo xtask plugin-check`.
///
/// # Errors
/// When the repository cannot be read.
pub fn run_check(manifest_path: Option<&Path>, root: Option<&Path>) -> Result<i32> {
    let root = resolve_root(manifest_path, root)?;
    Ok(report("plugin-check", &check(&root)?))
}

/// `cargo xtask plugin-lock [--check]`.
///
/// # Errors
/// When the repository cannot be read or the lock cannot be written.
pub fn run_lock(
    manifest_path: Option<&Path>,
    root: Option<&Path>,
    check_only: bool,
) -> Result<i32> {
    let root = resolve_root(manifest_path, root)?;
    let violations = lock(&root, check_only)?;
    if violations.is_empty() && !check_only {
        println!("wrote {LOCK_PATH}");
        return Ok(0);
    }
    Ok(report("plugin-lock", &violations))
}
