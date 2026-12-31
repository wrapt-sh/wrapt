//! Migration rules of `xtask arch-check` (KR2 plan, section 5.4, rules 1 to 9, rule 10 and the
//! KR4 GRANT rules).
//!
//! Rules 1 to 5 (listing, schema names, order, `sqlx.toml`, file names) live here; rules 6 to 9
//! (headers, statement kinds, schema ownership, `.sqlx` queries) are in [`crate::sql_lint`].
//! Rule 10 (here) needs the crate's build script to print `cargo:rerun-if-changed=<dir>` for
//! each migrations directory it embeds: `sqlx::migrate!` cannot track the directory on stable
//! Rust, so without it an incremental build keeps the old list when a file is added.
//! The GRANT admissibility rule (part of rules 7 and 8) and the completeness rule are in
//! [`crate::grants`]; the completeness rule runs here, per listed crate.
//! Every function returns `error: ...` lines that say what to do instead.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use crate::arch_check::Class;
use crate::grants;
use crate::metadata::{DepKind, Member, Workspace};
use crate::sql_lint;

/// The declared migrator order, relative to the workspace root (ADR-0003, plan D2).
pub const MIGRATORS_PATH: &str = "crates/platform/db/migrators.toml";

/// Platform schemas in the order ADR-0003 runs them.
pub const PLATFORM_SCHEMAS: [&str; 9] = [
    "identity",
    "graph",
    "events",
    "audit",
    "jobs",
    "settings",
    "api",
    "wrapt_foundation_v1",
    "wrapt_api_v1",
];

/// The registry crate and schema (ADR-0112): a service crate that migrates between identity and graph.
pub const REGISTRY_CRATE: &str = "wrapt-projects";
/// The registry's schema.
pub const REGISTRY_SCHEMA: &str = "projects";

/// The longest schema name: `harness_<schema>` must fit in 63 bytes.
const MAX_SCHEMA_BYTES: usize = 55;

/// One `[[migrator]]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The schema the crate owns.
    pub schema: String,
    /// The package name.
    pub krate: String,
    /// The crate directory relative to the workspace root.
    pub path: String,
    /// The migrations directory relative to the crate directory (default `migrations`).
    pub migrations: String,
    /// `dml` (default) or `append-only`.
    pub privileges: String,
}

/// One `[[retired]]` entry: a schema whose crate was removed (ADR-0003, "Retiring a schema").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retired {
    /// The retired schema.
    pub schema: String,
    /// Why it was retired.
    pub reason: String,
}

/// The parsed declared order file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OrderFile {
    /// The `[[migrator]]` entries in order.
    pub entries: Vec<Entry>,
    /// The `[[retired]]` entries.
    pub retired: Vec<Retired>,
}

/// The migrations directory of an entry that does not name one.
pub const DEFAULT_MIGRATIONS: &str = "migrations";

/// The accepted values of an entry's `privileges` key.
pub const PRIVILEGES: [&str; 2] = ["dml", "append-only"];

/// Groups of the declared order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// Platform crates.
    Platform,
    /// Service implementation crates.
    Service,
    /// Module implementation crates.
    Module,
    /// Fixture crates.
    Fixture,
}

impl Group {
    /// The name used in messages.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Group::Platform => "platform",
            Group::Service => "service",
            Group::Module => "module",
            Group::Fixture => "fixture",
        }
    }
}

/// The group of a crate class, if crates of that class may own a schema.
#[must_use]
pub fn group_of(class: &Class) -> Option<Group> {
    match class {
        Class::Platform(_) => Some(Group::Platform),
        Class::ServiceImpl => Some(Group::Service),
        Class::ModuleImpl(_) => Some(Group::Module),
        Class::Fixture(_) => Some(Group::Fixture),
        _ => None,
    }
}

/// The declared order file: absent, or its entries (in order).
///
/// # Errors
/// A message when the file exists but cannot be read or parsed.
pub fn load_entries(root: &Path) -> Result<Option<Vec<Entry>>, Vec<String>> {
    Ok(load_file(root)?.map(|f| f.entries))
}

/// The declared order file with its retired schemas: absent, or parsed.
///
/// # Errors
/// A message when the file exists but cannot be read or parsed.
pub fn load_file(root: &Path) -> Result<Option<OrderFile>, Vec<String>> {
    let path = root.join(MIGRATORS_PATH);
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)
        .map_err(|e| vec![format!("error: cannot read {MIGRATORS_PATH}: {e}")])?;
    parse_file(&text).map(Some)
}

/// Parse the text of the declared order file.
///
/// # Errors
/// Violation lines for a file that does not parse or whose entries are malformed.
pub fn parse_entries(text: &str) -> Result<Vec<Entry>, Vec<String>> {
    parse_file(text).map(|f| f.entries)
}

/// Parse the text of the declared order file: `[[migrator]]` and `[[retired]]` tables.
///
/// # Errors
/// Violation lines for a file that does not parse or whose entries are malformed.
pub fn parse_file(text: &str) -> Result<OrderFile, Vec<String>> {
    let table: toml::Table = toml::from_str(text).map_err(|e| {
        vec![format!(
            "error: {MIGRATORS_PATH} does not parse: {}. Fix the TOML syntax",
            e.message()
        )]
    })?;
    let mut problems = Vec::new();
    for key in table
        .keys()
        .filter(|k| !matches!(k.as_str(), "migrator" | "retired"))
    {
        problems.push(format!(
            "error: {MIGRATORS_PATH} has unknown top-level key {key}; only [[migrator]] and \
             [[retired]] tables are allowed"
        ));
    }
    let retired = parse_retired(&table, &mut problems);
    let list = match table.get("migrator") {
        None => Vec::new(),
        Some(toml::Value::Array(items)) => items.clone(),
        Some(_) => {
            problems.push(format!(
                "error: {MIGRATORS_PATH}: migrator must be an array of [[migrator]] tables"
            ));
            Vec::new()
        }
    };
    let mut entries = Vec::new();
    for (i, item) in list.iter().enumerate() {
        let n = i + 1;
        let Some(t) = item.as_table() else {
            problems.push(format!("error: {MIGRATORS_PATH} entry {n} is not a table"));
            continue;
        };
        for key in t.keys().filter(|k| {
            !matches!(
                k.as_str(),
                "schema"
                    | "crate"
                    | "path"
                    | "migrations"
                    | "privileges"
                    | "plugin"
                    | "delegates"
                    | "api"
            )
        }) {
            problems.push(format!(
                "error: {MIGRATORS_PATH} entry {n} has unknown key {key}; entries have schema, \
                 crate, path and the optional migrations, privileges, plugin, delegates and api"
            ));
        }
        let get = |key: &str| t.get(key).and_then(toml::Value::as_str).map(str::to_string);
        let optional = |key: &str, default: &str, problems: &mut Vec<String>| match t.get(key) {
            None => default.to_string(),
            Some(v) => v.as_str().map_or_else(
                || {
                    problems.push(format!(
                        "error: {MIGRATORS_PATH} entry {n}: {key} must be a string"
                    ));
                    default.to_string()
                },
                str::to_string,
            ),
        };
        let migrations = optional("migrations", DEFAULT_MIGRATIONS, &mut problems);
        let privileges = optional("privileges", PRIVILEGES[0], &mut problems);
        if !PRIVILEGES.contains(&privileges.as_str()) {
            problems.push(format!(
                "error: {MIGRATORS_PATH} entry {n}: privileges must be one of {} (found \
                 \"{privileges}\")",
                PRIVILEGES.join(", ")
            ));
        }
        match (get("schema"), get("crate"), get("path")) {
            (Some(schema), Some(krate), Some(path)) => entries.push(Entry {
                schema,
                krate,
                path,
                migrations,
                privileges,
            }),
            _ => problems.push(format!(
                "error: {MIGRATORS_PATH} entry {n} needs string keys schema, crate and path"
            )),
        }
    }
    if problems.is_empty() {
        Ok(OrderFile { entries, retired })
    } else {
        Err(problems)
    }
}

fn parse_retired(table: &toml::Table, problems: &mut Vec<String>) -> Vec<Retired> {
    let list = match table.get("retired") {
        None => return Vec::new(),
        Some(toml::Value::Array(items)) => items,
        Some(_) => {
            problems.push(format!(
                "error: {MIGRATORS_PATH}: retired must be an array of [[retired]] tables"
            ));
            return Vec::new();
        }
    };
    let mut retired = Vec::new();
    for (i, item) in list.iter().enumerate() {
        let n = i + 1;
        let Some(t) = item.as_table() else {
            problems.push(format!(
                "error: {MIGRATORS_PATH} retired entry {n} is not a table"
            ));
            continue;
        };
        for key in t
            .keys()
            .filter(|k| !matches!(k.as_str(), "schema" | "reason"))
        {
            problems.push(format!(
                "error: {MIGRATORS_PATH} retired entry {n} has unknown key {key}; retired \
                 entries have schema and reason"
            ));
        }
        let get = |key: &str| t.get(key).and_then(toml::Value::as_str).map(str::to_string);
        match (get("schema"), get("reason")) {
            (Some(schema), Some(reason)) => retired.push(Retired { schema, reason }),
            _ => problems.push(format!(
                "error: {MIGRATORS_PATH} retired entry {n} needs string keys schema and reason"
            )),
        }
    }
    retired
}

/// Why `name` is not a valid schema name (plan D3), if it is not.
///
/// # Errors
/// The reason, to follow `is invalid: `.
pub fn validate_schema_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let shape_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !shape_ok {
        return Err("must match [a-z][a-z0-9_]*".to_string());
    }
    if name.len() > MAX_SCHEMA_BYTES {
        return Err(format!(
            "longer than {MAX_SCHEMA_BYTES} bytes (harness_<schema> must fit in 63)"
        ));
    }
    if matches!(name, "public" | "information_schema") || name.starts_with("pg_") {
        return Err("reserved by PostgreSQL".to_string());
    }
    if matches!(name, "migrator" | "app") {
        return Err(format!(
            "reserved: harness_{name} is the {name} role, not a schema role"
        ));
    }
    Ok(())
}

/// Rule 2 for one crate: what is wrong with `schema` for a crate of `group` (each message
/// starts with `schema <name> ...`, so the caller prefixes the crate name).
#[must_use]
pub fn schema_problems(group: Group, schema: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Err(reason) = validate_schema_name(schema) {
        out.push(format!("schema {schema} is invalid: {reason}."));
    }
    match group {
        Group::Fixture if !schema.starts_with("fx_") => out.push(format!(
            "schema {schema} must start with fx_ (fixture crates own fx_* schemas only)."
        )),
        Group::Fixture => {}
        _ if schema.starts_with("fx_") => out.push(format!(
            "schema {schema} starts with fx_, which is reserved for fixture crates; pick \
             another name."
        )),
        Group::Platform if !PLATFORM_SCHEMAS.contains(&schema) => out.push(format!(
            "schema {schema} is not a platform schema; platform crates own one of: {}.",
            PLATFORM_SCHEMAS.join(", ")
        )),
        _ => {}
    }
    out
}

/// Position key of an entry in the declared order: its group, then (for platform crates) its
/// place in ADR-0003's platform order.
#[must_use]
pub fn order_key(group: Group, schema: &str) -> (Group, usize) {
    let sub = if group == Group::Platform {
        PLATFORM_SCHEMAS
            .iter()
            .position(|p| *p == schema)
            .unwrap_or(PLATFORM_SCHEMAS.len())
    } else {
        0
    };
    (group, sub)
}

/// The `build.rs` that `new-migration` writes for a crate with no build script (rule 10):
/// it tracks the embedded migrations directory `dir`.
#[must_use]
pub fn build_rs_text(dir: &str) -> String {
    format!(
        "//! `sqlx::migrate!` embeds `{dir}/` at compile time but cannot track the directory on\n\
         //! stable Rust: without this, an incremental build keeps the old list when a migration is\n\
         //! added.\n\
         \n\
         #[allow(clippy::print_stdout)] // Cargo build-script directives must be written to stdout.\n\
         fn main() {{\n    {}\n}}\n",
        rerun_line(dir)
    )
}

/// The `println!` line of rule 10 for the directory `dir`.
#[must_use]
pub fn rerun_line(dir: &str) -> String {
    format!("println!(\"cargo:rerun-if-changed={dir}\");")
}

/// The canonical `sqlx.toml` of a migrating crate (rule 4).
#[must_use]
pub fn sqlx_toml_text(schema: &str) -> String {
    format!(
        "[migrate]\n\
         table-name = \"{schema}._sqlx_migrations\"\n\
         migrations-dir = \"migrations\"\n\
         \n\
         [migrate.defaults]\n\
         migration-type = \"simple\"\n\
         migration-versioning = \"timestamp\"\n\
         \n\
         [macros.type-overrides]\n\
         'TIMESTAMPTZ' = \"wrapt_core::time::Timestamp\"\n\
         'DATE' = \"wrapt_core::time::Date\"\n"
    )
}

/// Rule 4 over the text of one `sqlx.toml`; messages follow `error: <crate> sqlx.toml: `.
#[must_use]
pub fn check_sqlx_toml(text: &str, schema: &str) -> Vec<String> {
    let table: toml::Table = match toml::from_str(text) {
        Ok(t) => t,
        Err(e) => return vec![format!("does not parse: {}", e.message())],
    };
    let mut out = Vec::new();
    let migrate = table.get("migrate").and_then(toml::Value::as_table);
    let str_at = |t: Option<&toml::Table>, key: &str| -> Option<String> {
        t?.get(key)
            .and_then(toml::Value::as_str)
            .map(str::to_string)
    };
    let expected_table = format!("{schema}._sqlx_migrations");
    let found = str_at(migrate, "table-name");
    if found.as_deref() != Some(expected_table.as_str()) {
        out.push(format!(
            "table-name must be \"{expected_table}\" under [migrate] (found {})",
            found.map_or_else(|| "nothing".to_string(), |f| format!("\"{f}\""))
        ));
    }
    if str_at(migrate, "migrations-dir").as_deref() != Some("migrations") {
        out.push("migrations-dir must be \"migrations\" under [migrate]".to_string());
    }
    let defaults = migrate
        .and_then(|m| m.get("defaults"))
        .and_then(toml::Value::as_table);
    for (key, want) in [
        ("migration-type", "simple"),
        ("migration-versioning", "timestamp"),
    ] {
        if str_at(defaults, key).as_deref() != Some(want) {
            out.push(format!(
                "[migrate.defaults] {key} must be \"{want}\" (forward-only, timestamped files)"
            ));
        }
    }
    let overrides = table
        .get("macros")
        .and_then(toml::Value::as_table)
        .and_then(|m| m.get("type-overrides"))
        .and_then(toml::Value::as_table);
    for (key, want) in [
        ("TIMESTAMPTZ", "wrapt_core::time::Timestamp"),
        ("DATE", "wrapt_core::time::Date"),
    ] {
        if str_at(overrides, key).as_deref() != Some(want) {
            out.push(format!(
                "[macros.type-overrides] '{key}' must be \"{want}\""
            ));
        }
    }
    if migrate.is_some_and(|m| m.contains_key("create-schemas")) {
        out.push("create-schemas is not allowed (run_all creates schemas); remove it".to_string());
    }
    if migrate.is_some_and(|m| m.contains_key("ignored-chars")) {
        out.push(
            "ignored-chars is not allowed (checksums must match the files byte for byte); \
             remove it"
                .to_string(),
        );
    }
    out
}

fn has_migrations(root: &Path, m: &Member) -> bool {
    let dir = root.join(&m.dir);
    // A ClickHouse schema crate's migrations are ClickHouse SQL (clickhouse_lint), not sqlx's.
    if dir.join("clickhouse.toml").is_file() {
        return false;
    }
    dir.join("sqlx.toml").is_file() || dir.join("migrations").is_dir()
}

/// Does `from` reach `to` over normal and build dependencies between workspace members?
pub(crate) fn reaches(ws: &Workspace, from: &str, to: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([from.to_string()]);
    while let Some(name) = queue.pop_front() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(m) = ws.member(&name) else {
            continue;
        };
        for d in &m.deps {
            if d.kind == DepKind::Dev {
                continue;
            }
            if d.name == to {
                return true;
            }
            queue.push_back(d.name.clone());
        }
    }
    false
}

/// The `-api` crate of a service or module impl crate, when it is a workspace member.
pub(crate) fn api_crate<'a>(ws: &'a Workspace, impl_crate: &str) -> Option<&'a Member> {
    ws.member(&format!("{impl_crate}-api"))
}

/// The retired-schema rules: a valid name, a reason, listed once, not a live schema, and no
/// crate's `sqlx.toml` still names the schema's history table.
fn check_retired(
    ws: &Workspace,
    migrating: &[&Member],
    listed: &[Entry],
    retired: &[Retired],
    out: &mut BTreeSet<String>,
) {
    let mut seen = BTreeSet::new();
    for r in retired {
        let schema = r.schema.as_str();
        if let Err(why) = validate_schema_name(schema) {
            out.insert(format!(
                "error: {MIGRATORS_PATH} retired schema {schema} is invalid: {why}"
            ));
        }
        if r.reason.trim().is_empty() {
            out.insert(format!(
                "error: {MIGRATORS_PATH} retired schema {schema} needs a non-empty reason"
            ));
        }
        if !seen.insert(schema) {
            out.insert(format!(
                "error: {MIGRATORS_PATH} lists retired schema {schema} more than once"
            ));
        }
        if listed.iter().any(|e| e.schema == schema) {
            out.insert(format!(
                "error: {MIGRATORS_PATH}: schema {schema} is both a live [[migrator]] and retired. \
                 Remove one of the two entries."
            ));
        }
        let table = format!("{schema}._sqlx_migrations");
        for m in migrating {
            let declared = fs::read_to_string(ws.root.join(&m.dir).join("sqlx.toml"))
                .is_ok_and(|text| text.contains(&table));
            if declared {
                out.insert(format!(
                    "error: {} still declares retired schema {schema} in its sqlx.toml ({table}). \
                     Remove the schema from the crate or take it off the [[retired]] list.",
                    m.name
                ));
            }
        }
    }
}

/// Run rules 1 to 9 over the workspace.
#[must_use]
pub fn check(ws: &Workspace, classes: &BTreeMap<&str, Class>) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    let migrating: Vec<&Member> = ws
        .members
        .iter()
        .filter(|m| has_migrations(&ws.root, m))
        .collect();
    let file = match load_file(&ws.root) {
        Ok(f) => f,
        Err(problems) => {
            out.extend(problems);
            return out.into_iter().collect();
        }
    };
    let entries: Option<&Vec<Entry>> = file.as_ref().map(|f| &f.entries);
    let listed: &[Entry] = entries.map_or(&[], Vec::as_slice);
    let retired: &[Retired] = file.as_ref().map_or(&[], |f| f.retired.as_slice());
    check_retired(ws, &migrating, listed, retired, &mut out);

    // Rule 1: listing.
    for m in &migrating {
        let Some(class) = classes.get(m.name.as_str()) else {
            continue;
        };
        if group_of(class).is_none() {
            out.insert(format!(
                "error: {} is a {} crate but has sqlx.toml or migrations/; only platform, \
                 service impl, module impl and fixture crates own a schema",
                m.name,
                class.describe()
            ));
        } else if !listed.iter().any(|e| e.krate == m.name) {
            out.insert(if entries.is_some() {
                format!(
                    "error: {} has sqlx.toml or migrations/ but is not listed in \
                     {MIGRATORS_PATH}. Add a [[migrator]] entry (cargo xtask new-migration \
                     inserts one at a valid position).",
                    m.name
                )
            } else {
                format!(
                    "error: {} has sqlx.toml or migrations/ but {MIGRATORS_PATH} does not exist. \
                     Create it with a [[migrator]] entry for this crate (cargo xtask \
                     new-migration creates the file and the entry).",
                    m.name
                )
            });
        }
    }
    let mut by_schema: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut by_crate: BTreeSet<&str> = BTreeSet::new();
    for e in listed {
        by_schema.entry(&e.schema).or_default().push(&e.krate);
        by_crate.insert(&e.krate);
    }
    for (schema, krates) in &by_schema {
        if krates.len() > 1 {
            out.insert(format!(
                "error: {MIGRATORS_PATH} lists schema {schema} more than once ({}). Each schema \
                 has exactly one migrator crate.",
                krates.join(", ")
            ));
        }
    }
    for krate in &by_crate {
        let own: Vec<&Entry> = listed.iter().filter(|e| e.krate == *krate).collect();
        let defaults = own
            .iter()
            .filter(|e| e.migrations == DEFAULT_MIGRATIONS)
            .count();
        if defaults != 1 {
            out.insert(format!(
                "error: {MIGRATORS_PATH} lists crate {krate} with {defaults} entries that use the \
                 default {DEFAULT_MIGRATIONS}/ directory; exactly one entry per crate does (the \
                 schema its sqlx.toml names). Give every other schema of the crate \
                 `migrations = \"{DEFAULT_MIGRATIONS}-<schema>\"`."
            ));
        }
        let mut dirs = BTreeSet::new();
        for e in &own {
            if e.migrations != DEFAULT_MIGRATIONS
                && e.migrations != format!("{DEFAULT_MIGRATIONS}-{}", e.schema)
            {
                out.insert(format!(
                    "error: {MIGRATORS_PATH} entry {krate} (schema {}) uses migrations = \"{}\"; \
                     a crate's second schema uses \"{DEFAULT_MIGRATIONS}-{}\".",
                    e.schema, e.migrations, e.schema
                ));
            }
            if !dirs.insert(e.migrations.as_str()) {
                out.insert(format!(
                    "error: {MIGRATORS_PATH} lists crate {krate} twice with directory {}; every \
                     schema of a crate has its own directory.",
                    e.migrations
                ));
            }
        }
    }

    // Resolve entries to members.
    let mut resolved: Vec<(usize, &Entry, &Member, &Class, Group)> = Vec::new();
    for (i, e) in listed.iter().enumerate() {
        let Some(m) = ws.member(&e.krate) else {
            out.insert(format!(
                "error: migrators.toml entry {} is not a workspace member. Fix the crate name or \
                 remove the entry.",
                e.krate
            ));
            continue;
        };
        if m.dir != e.path {
            out.insert(format!(
                "error: migrators.toml entry {} has path {} but the crate lives in {}. Set \
                 path = \"{}\".",
                e.krate, e.path, m.dir, m.dir
            ));
        }
        let Some(class) = classes.get(m.name.as_str()) else {
            continue;
        };
        let Some(group) = group_of(class) else {
            out.insert(format!(
                "error: {} is a {} crate but {MIGRATORS_PATH} lists it; only platform, service \
                 impl, module impl and fixture crates own a schema",
                m.name,
                class.describe()
            ));
            continue;
        };
        resolved.push((i, e, m, class, group));
    }

    // Derived grants: every platform grants.toml (KR4 plan D4).
    let (grant_files, grant_problems) = grants::load_all(ws, classes);
    out.extend(grant_problems);

    // Rule 2: schema names.
    for (_, e, m, _, group) in &resolved {
        for problem in schema_problems(*group, &e.schema) {
            out.insert(format!("error: {} {problem}", m.name));
        }
    }

    // Rule 3: order. The registry crate (`wrapt-projects`, a service crate by its path) migrates
    // between identity and graph, because graph's `project_id` foreign key references
    // `projects.project` (ADR-0112, plan PJ1a decision 6): for ordering it counts as a platform
    // crate placed after `identity`.
    let ordered = |name: &str, group: Group| {
        if name == REGISTRY_CRATE {
            Group::Platform
        } else {
            group
        }
    };
    let platform_pos = |s: &str| {
        if s == REGISTRY_SCHEMA {
            Some(3)
        } else {
            PLATFORM_SCHEMAS
                .iter()
                .position(|p| *p == s)
                .map(|i| i * 2 + 2)
        }
    };
    for (pos, (_, e, m, _, group)) in resolved.iter().enumerate() {
        let group = &ordered(&m.name, *group);
        for (_, ep, mp, _, gp) in &resolved[..pos] {
            let gp = &ordered(&mp.name, *gp);
            if gp > group {
                out.insert(format!(
                    "error: migrators.toml lists {} ({}) after {} ({}); the order is platform, \
                     service, module, fixture. Move {} before {}.",
                    m.name,
                    group.name(),
                    mp.name,
                    gp.name(),
                    m.name,
                    mp.name
                ));
            } else if gp == group
                && *group == Group::Platform
                && let (Some(a), Some(b)) = (platform_pos(&ep.schema), platform_pos(&e.schema))
                && a > b
            {
                out.insert(format!(
                    "error: migrators.toml lists {} (schema {}) after {} (schema {}); \
                     platform schemas run in ADR-0003 order: {} (and {REGISTRY_SCHEMA} \
                     after identity). Move {} before {}.",
                    m.name,
                    e.schema,
                    mp.name,
                    ep.schema,
                    PLATFORM_SCHEMAS.join(", "),
                    m.name,
                    mp.name
                ));
            }
        }
    }
    for (a_pos, (_, _, ma, _, ga)) in resolved.iter().enumerate() {
        if !matches!(ga, Group::Service | Group::Module) {
            continue;
        }
        for (_, _, mb, _, gb) in &resolved[a_pos + 1..] {
            if ga != gb {
                continue;
            }
            let (Some(api_a), Some(api_b)) = (api_crate(ws, &ma.name), api_crate(ws, &mb.name))
            else {
                continue;
            };
            if reaches(ws, &api_a.name, &api_b.name) {
                out.insert(format!(
                    "error: migrators.toml lists {} before {}, but {} depends on {}. List {} \
                     first.",
                    ma.name, mb.name, api_a.name, api_b.name, mb.name
                ));
            }
        }
    }

    let mut checked_queries: BTreeSet<&str> = BTreeSet::new();
    // Rules 4 to 8 per listed entry (each entry has its own directory and schema), rule 9 once
    // per crate for its .sqlx queries.
    let mut granted_by_crate: BTreeMap<&str, (bool, BTreeSet<grants::Granted>)> = BTreeMap::new();
    for (_, e, m, class, group) in &resolved {
        let dir = ws.root.join(&m.dir);
        let default_dir = e.migrations == DEFAULT_MIGRATIONS;
        let sqlx_toml = dir.join("sqlx.toml");
        // The crate's sqlx.toml names the schema of its default entry.
        if default_dir {
            if sqlx_toml.is_file() {
                match fs::read_to_string(&sqlx_toml) {
                    Ok(text) => {
                        for msg in check_sqlx_toml(&text, &e.schema) {
                            out.insert(format!("error: {} sqlx.toml: {msg}", m.name));
                        }
                    }
                    Err(err) => {
                        out.insert(format!("error: {} sqlx.toml cannot be read: {err}", m.name));
                    }
                }
            } else {
                out.insert(format!(
                    "error: {} is listed in migrators.toml but has no sqlx.toml. Create it with \
                     `cargo xtask new-migration --package {} --schema {} <slug>`.",
                    m.name, m.name, e.schema
                ));
            }
        }
        if !dir.join(&e.migrations).is_dir() {
            out.insert(if default_dir {
                format!(
                    "error: {} is listed in migrators.toml but has no migrations/ directory. Add \
                     the first migration with `cargo xtask new-migration --package {} <slug>`.",
                    m.name, m.name
                )
            } else {
                format!(
                    "error: {} is listed in migrators.toml for schema {} but has no {}/ \
                     directory. Add the first migration with `cargo xtask new-migration \
                     --package {} --schema {} <slug>`.",
                    m.name, e.schema, e.migrations, m.name, e.schema
                )
            });
        }
        if let Some(msg) = check_build_script(&ws.root, m, &e.migrations) {
            out.insert(msg);
        }
        let policy = sql_lint::GrantPolicy {
            files: &grant_files,
            allow: *group != Group::Platform,
        };
        let granted =
            check_migration_files(&dir, &m.name, &e.migrations, &e.schema, &policy, &mut out);
        granted_by_crate
            .entry(m.name.as_str())
            .or_insert_with(|| (matches!(class, Class::ModuleImpl(_)), BTreeSet::new()))
            .1
            .extend(granted);
        if !checked_queries.insert(m.name.as_str()) {
            continue;
        }
        let owned: Vec<&str> = resolved
            .iter()
            .filter(|(_, other, _, _, _)| other.krate == m.name)
            .map(|(_, other, _, _, _)| other.schema.as_str())
            .collect();
        let allowed: Vec<&str> = if *group == Group::Platform {
            PLATFORM_SCHEMAS.to_vec()
        } else {
            owned
        };
        check_sqlx_queries(&dir, &m.name, &allowed, &mut out);
    }
    for (krate, (is_module, granted)) in &granted_by_crate {
        let non_platform = resolved
            .iter()
            .any(|(_, _, m, _, g)| m.name == *krate && *g != Group::Platform);
        if non_platform {
            out.extend(grants::completeness(
                krate,
                *is_module,
                granted,
                &grant_files,
            ));
        }
    }

    // Rule 9 for every other member: committed queries need an owned schema (ADR-0002), except
    // that a platform crate may query platform schemas without migrations of its own.
    let resolved_names: BTreeSet<&str> = resolved
        .iter()
        .map(|(_, _, m, _, _)| m.name.as_str())
        .collect();
    for m in &ws.members {
        if resolved_names.contains(m.name.as_str()) {
            continue;
        }
        let dir = ws.root.join(&m.dir);
        if matches!(classes.get(m.name.as_str()), Some(Class::Platform(_))) {
            check_sqlx_queries(&dir, &m.name, &PLATFORM_SCHEMAS, &mut out);
        } else if !has_migrations(&ws.root, m)
            && sorted_files(&dir.join(".sqlx"))
                .iter()
                .any(|n| n.starts_with("query-") && n.ends_with(".json"))
        {
            out.insert(format!(
                "error: {} has committed sqlx queries but owns no schema: list it in \
                 {MIGRATORS_PATH} with its schema, or remove the queries",
                m.name
            ));
        }
    }

    // Rule 11: literal SQL outside the sqlx macros.
    let mut known: BTreeSet<&str> = PLATFORM_SCHEMAS.iter().copied().collect();
    known.extend(resolved.iter().map(|(_, e, _, _, _)| e.schema.as_str()));
    for m in &ws.members {
        let allowed: Vec<&str> = match classes.get(m.name.as_str()) {
            // Fixture crates are test-only and inspect other schemas through their admin pool.
            None | Some(Class::Exempt | Class::Fixture(_)) => continue,
            Some(Class::Platform(_)) => PLATFORM_SCHEMAS.to_vec(),
            Some(_) => resolved
                .iter()
                .filter(|(_, e, other, _, _)| other.name == m.name && !e.schema.is_empty())
                .map(|(_, e, _, _, _)| e.schema.as_str())
                .collect(),
        };
        check_literal_sql(&ws.root.join(&m.dir), &m.name, &known, &allowed, &mut out);
    }

    out.into_iter().collect()
}

/// The string literals of the build script `text` that start with `cargo:rerun-if-` or
/// `cargo::rerun-if-`, found by tokenizing the script (comments are not tokens, doc comments
/// are `#[doc = ".."]` literals that never match).
///
/// # Errors
/// The tokenizer's message when `text` does not tokenize as Rust.
pub fn rerun_directives(text: &str) -> Result<Vec<String>, String> {
    use std::str::FromStr;
    let stream = proc_macro2::TokenStream::from_str(text).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    collect_strings(stream, &mut out);
    out.retain(|s| s.starts_with("cargo:rerun-if-") || s.starts_with("cargo::rerun-if-"));
    Ok(out)
}

fn collect_strings(stream: proc_macro2::TokenStream, out: &mut Vec<String>) {
    for tt in stream {
        match tt {
            proc_macro2::TokenTree::Group(g) => collect_strings(g.stream(), out),
            proc_macro2::TokenTree::Literal(l) => {
                if let syn::Lit::Str(s) = syn::Lit::new(l) {
                    out.push(s.value());
                }
            }
            _ => {}
        }
    }
}

/// Does the build script `text` print `cargo:rerun-if-changed=<dir>` (or the `cargo::` form)
/// in a string literal? Comments never count, and the value must equal the directive exactly
/// (`migrations` is not satisfied by `migrations-audit`).
///
/// # Errors
/// The tokenizer's message when `text` does not tokenize as Rust.
pub fn has_rerun_line(text: &str, dir: &str) -> Result<bool, String> {
    let wanted = [
        format!("cargo:rerun-if-changed={dir}"),
        format!("cargo::rerun-if-changed={dir}"),
    ];
    Ok(rerun_directives(text)?.iter().any(|d| wanted.contains(d)))
}

/// Rule 10: the build script of `m` must print `cargo:rerun-if-changed=<dir>` (or the
/// `cargo::` form) for the embedded migrations directory `dir`. Commented-out lines do not
/// count, and the directory name must end at the closing quote (`migrations` is not
/// satisfied by `migrations-audit`).
fn check_build_script(root: &Path, m: &Member, dir: &str) -> Option<String> {
    let directive = format!("cargo:rerun-if-changed={dir}");
    let line = format!("println!(\"{directive}\");");
    let Some(build) = &m.build_src else {
        return Some(format!(
            "error: {name} embeds {dir}/ at compile time (sqlx::migrate!) but has no build.rs, \
             so an incremental build keeps the old migration list when a file is added. Create \
             {mdir}/build.rs with `fn main() {{ {line} }}` (see crates/modules/loops/impl/\
             build.rs; cargo xtask new-migration writes it for a new crate).",
            name = m.name,
            mdir = m.dir
        ));
    };
    match fs::read_to_string(root.join(build)) {
        Ok(text) => match has_rerun_line(&text, dir) {
            Err(e) => Some(format!(
                "error: {} build script {build} does not parse as Rust tokens: {e}",
                m.name
            )),
            Ok(true) => None,
            Ok(false) => Some(format!(
                "error: {name} embeds {dir}/ at compile time (sqlx::migrate!) but its build \
                     script {build} does not print {directive}, so an incremental build keeps \
                     the old migration list when a file is added. Add {line} to its main (see \
                     crates/modules/loops/impl/build.rs; cargo xtask new-migration writes it for \
                     a new crate). If the script prints no other rerun-if directive, also list \
                     its own inputs, since one directive narrows Cargo's default of rerunning \
                     on any package change.",
                name = m.name
            )),
        },
        Err(err) => Some(format!(
            "error: {} build script {build} cannot be read: {err}",
            m.name
        )),
    }
}

/// Is `name` a valid migration file name: `^\d{14}_[a-z0-9_]+\.sql$`?
#[must_use]
pub fn valid_migration_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".sql") else {
        return false;
    };
    let Some((version, slug)) = stem.split_once('_') else {
        return false;
    };
    version.len() == 14
        && version.bytes().all(|b| b.is_ascii_digit())
        && !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Is `slug` acceptable in a migration file name?
#[must_use]
pub fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn sorted_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Rules 5 to 8 over `<crate>/<subdir>/`, where every file may reference only `schema`; returns
/// everything the files admissibly grant.
fn check_migration_files(
    dir: &Path,
    krate: &str,
    subdir: &str,
    schema: &str,
    policy: &sql_lint::GrantPolicy<'_>,
    out: &mut BTreeSet<String>,
) -> BTreeSet<grants::Granted> {
    let mut granted = BTreeSet::new();
    let mut versions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for name in sorted_files(&dir.join(subdir)) {
        let prefix = format!("error: {krate} {subdir}/{name}:");
        if name.ends_with(".up.sql") || name.ends_with(".down.sql") {
            out.insert(format!(
                "{prefix} reversible migrations (.up.sql/.down.sql) are not used; migrations \
                 are forward-only. Rename it to <14-digit timestamp>_<slug>.sql."
            ));
        } else if !valid_migration_name(&name) {
            out.insert(format!(
                "{prefix} name must match <14-digit UTC timestamp>_<slug>.sql (slug: lowercase \
                 letters, digits and underscores). Use `cargo xtask new-migration`."
            ));
        } else if let Some((version, _)) = name.split_once('_') {
            versions
                .entry(version.to_string())
                .or_default()
                .push(name.clone());
        }
        if !name.ends_with(".sql") {
            continue;
        }
        match fs::read_to_string(dir.join(subdir).join(&name)) {
            Ok(sql) => {
                let exceptions = sql_lint::exceptions_for_file(krate, &name);
                for msg in sql_lint::lint_migration_with(&sql, krate, schema, &exceptions, policy) {
                    out.insert(format!("{prefix} {msg}"));
                }
                if policy.allow {
                    granted.extend(grants::collect(&sql, policy.files, schema));
                }
            }
            Err(err) => {
                out.insert(format!("{prefix} cannot be read as UTF-8 text: {err}"));
            }
        }
    }
    for (version, names) in versions {
        if let [a, b, ..] = names.as_slice() {
            out.insert(format!(
                "error: {krate} {subdir}/: version {version} is used by {a} and {b}; versions \
                 must be unique. Give the newer file a later timestamp."
            ));
        }
    }
    granted
}

/// Rule 9 over `<crate>/.sqlx/query-*.json`.
fn check_sqlx_queries(dir: &Path, krate: &str, allowed: &[&str], out: &mut BTreeSet<String>) {
    for name in sorted_files(&dir.join(".sqlx")) {
        if !(name.starts_with("query-") && name.ends_with(".json")) {
            continue;
        }
        let prefix = format!("error: {krate} .sqlx/{name}:");
        let text = match fs::read_to_string(dir.join(".sqlx").join(&name)) {
            Ok(t) => t,
            Err(err) => {
                out.insert(format!("{prefix} cannot be read: {err}"));
                continue;
            }
        };
        let json: serde_json::Value = match serde_json::from_str(&text) {
            Ok(j) => j,
            Err(err) => {
                out.insert(format!(
                    "{prefix} file is not valid JSON ({err}); regenerate it with \
                     `cargo xtask sqlx-prepare`"
                ));
                continue;
            }
        };
        let Some(query) = json.get("query").and_then(serde_json::Value::as_str) else {
            out.insert(format!(
                "{prefix} has no \"query\" string; regenerate it with `cargo xtask sqlx-prepare`"
            ));
            continue;
        };
        for msg in sql_lint::lint_query(query, allowed) {
            out.insert(format!("{prefix} {msg}"));
        }
    }
}

/// Calls whose first argument is SQL text: `sqlx::query`, `query_as`, `query_scalar`,
/// `query_with` (the `!` macros are covered by `.sqlx`, rule 9).
const SQL_CALLS: [&str; 4] = ["query", "query_as", "query_scalar", "query_with"];

/// Rule 11: a crate's non-macro SQL (a string literal handed to `sqlx::query`, `query_as`,
/// `query_scalar`, `query_with` or `QueryBuilder::new`) may name `<schema>.<table>` only for the
/// `allowed` schemas. The `.sqlx` metadata of rule 9 never sees these queries, so this scan
/// reads `<dir>/src/**/*.rs` as tokens (comments and unrelated strings never match).
fn check_literal_sql(
    dir: &Path,
    krate: &str,
    known: &BTreeSet<&str>,
    allowed: &[&str],
    out: &mut BTreeSet<String>,
) {
    let mut files = Vec::new();
    rust_files(&dir.join("src"), &mut files);
    files.sort();
    for file in files {
        let stem = file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if stem == "tests" || stem.ends_with("_tests") {
            continue; // `#[cfg(test)] mod x;` files
        }
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        let Ok(stream) = <proc_macro2::TokenStream as std::str::FromStr>::from_str(&text) else {
            continue;
        };
        let mut sql = Vec::new();
        collect_sql_literals(stream, &mut sql);
        let rel = file
            .strip_prefix(dir)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        for literal in sql {
            for table in schema_tables(&literal, known) {
                let schema = table.split('.').next().unwrap_or_default();
                if allowed.contains(&schema)
                    || sql_lint::LITERAL_SQL_EXCEPTIONS
                        .iter()
                        .any(|e| e.krate == krate && e.file == rel && e.schemas.contains(&schema))
                {
                    continue;
                }
                let owned = if allowed.len() == PLATFORM_SCHEMAS.len() {
                    format!("platform schemas: {}", PLATFORM_SCHEMAS.join(", "))
                } else if allowed.is_empty() {
                    "none: this crate owns no schema".to_owned()
                } else {
                    allowed.join(", ")
                };
                out.insert(format!(
                    "error: {krate} {rel}: SQL string touches {table}, which is not in a schema \
                     this crate may use ({owned}). Reach another crate's tables only through \
                     the primitive its owner exports (ADR-0002, Calls between modules)."
                ));
            }
        }
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => rust_files(&path, out),
            Ok(t) if t.is_file() && path.extension().is_some_and(|x| x == "rs") => out.push(path),
            _ => {}
        }
    }
}

/// The string literal arguments of SQL-taking calls (and of `format!`, `push` and `push_str`,
/// which assemble SQL text) in `stream`, at any depth.
fn collect_sql_literals(stream: proc_macro2::TokenStream, out: &mut Vec<String>) {
    use proc_macro2::{Delimiter, TokenTree};
    let tts: Vec<TokenTree> = stream.into_iter().collect();
    let mut skip_until = 0usize;
    for (i, tt) in tts.iter().enumerate() {
        if i < skip_until {
            continue;
        }
        if let Some(end) = cfg_test_item_end(&tts, i) {
            skip_until = end;
            continue;
        }
        match tt {
            TokenTree::Group(g) => collect_sql_literals(g.stream(), out),
            TokenTree::Ident(id) => {
                let name = id.to_string();
                // SQL held in an item: `const Q: &str = "…";`, `static Q: &str = concat!(…);`.
                if matches!(name.as_str(), "const" | "static") {
                    if let Some(end) = item_literals(&tts, i + 1, out) {
                        skip_until = end;
                    }
                    continue;
                }
                // `concat!("SELECT …", "FROM …")` builds one SQL text from literals.
                if name == "concat"
                    && matches!(tts.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '!')
                    && let Some(TokenTree::Group(g)) = tts.get(i + 2)
                {
                    concat_literals(g.stream(), out);
                    skip_until = i + 3;
                    continue;
                }
                // SQL assembled as text: `format!("…")`, `qb.push("…")` and `s.push_str("…")`.
                // Only the first literal counts; `schema_tables` keeps unrelated text out.
                let assembled = match name.as_str() {
                    "format" => {
                        matches!(tts.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '!')
                            .then_some(i + 2)
                    }
                    "push" | "push_str" => (i > 0
                        && matches!(&tts[i - 1], TokenTree::Punct(p) if p.as_char() == '.'))
                    .then_some(i + 1),
                    _ => None,
                };
                if let Some(at) = assembled {
                    if let Some(TokenTree::Group(g)) = tts.get(at)
                        && matches!(g.delimiter(), Delimiter::Parenthesis | Delimiter::Bracket)
                        && let Some(TokenTree::Literal(l)) = g.stream().into_iter().next()
                        && let syn::Lit::Str(s) = syn::Lit::new(l)
                    {
                        out.push(s.value());
                    }
                    continue;
                }
                let builder = name == "QueryBuilder";
                if !builder && !SQL_CALLS.contains(&name.as_str()) {
                    continue;
                }
                let mut j = i + 1;
                // `QueryBuilder::<Postgres>::new(` and `query_as::<_, Row>(`.
                if builder {
                    j = skip_generics(&tts, j);
                    let is_path = matches!(tts.get(j), Some(TokenTree::Punct(p)) if p.as_char() == ':')
                        && matches!(tts.get(j + 1), Some(TokenTree::Punct(p)) if p.as_char() == ':');
                    if !is_path
                        || !matches!(tts.get(j + 2), Some(TokenTree::Ident(n)) if n == "new")
                    {
                        continue;
                    }
                    j += 3;
                } else {
                    j = skip_generics(&tts, j);
                }
                if let Some(TokenTree::Group(g)) = tts.get(j)
                    && g.delimiter() == Delimiter::Parenthesis
                    && let Some(TokenTree::Literal(l)) = g.stream().into_iter().next()
                    && let syn::Lit::Str(s) = syn::Lit::new(l)
                {
                    out.push(s.value());
                }
            }
            _ => {}
        }
    }
}

/// For `const`/`static` at `tts[i - 1]`: when an `= value;` initializer follows (not a
/// `const fn`, a generic `const N: usize` or an inline `const { }` block), pushes every string
/// literal of the value into `out` and returns the index after its `;`.
fn item_literals(
    tts: &[proc_macro2::TokenTree],
    from: usize,
    out: &mut Vec<String>,
) -> Option<usize> {
    use proc_macro2::{Delimiter, TokenTree};
    let mut j = from;
    // Angle depth: the `=` of an associated-type binding (`Iterator<Item = u8>`) is not the
    // initializer. A `>` with no `<` before it closes a const generic (`<const N: usize>`).
    let mut angle = 0usize;
    loop {
        match tts.get(j)? {
            TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => return None,
            TokenTree::Punct(p) if p.as_char() == ';' => return None,
            TokenTree::Punct(p) if p.as_char() == '=' && angle == 0 => break,
            TokenTree::Punct(p) if p.as_char() == '<' => angle += 1,
            TokenTree::Punct(p) if p.as_char() == '>' => angle = angle.saturating_sub(1),
            TokenTree::Ident(id) if id == "fn" => return None,
            _ => {}
        }
        j += 1;
    }
    j += 1;
    while let Some(tt) = tts.get(j) {
        j += 1;
        match tt {
            TokenTree::Punct(p) if p.as_char() == ';' => break,
            // `concat!(…)` in the value: its literals form one text.
            TokenTree::Group(g)
                if j >= 3
                    && matches!(&tts[j - 3], TokenTree::Ident(id) if id == "concat")
                    && matches!(&tts[j - 2], TokenTree::Punct(p) if p.as_char() == '!') =>
            {
                concat_literals(g.stream(), out);
            }
            TokenTree::Group(g) => all_str_literals(g.stream(), out),
            TokenTree::Literal(l) => {
                if let syn::Lit::Str(s) = syn::Lit::new(l.clone()) {
                    out.push(s.value());
                }
            }
            _ => {}
        }
    }
    Some(j)
}

/// The arguments of a `concat!`: consecutive string-literal arguments are joined into one text
/// (the keyword and the table may be split anywhere); any other argument (a macro call, say) is
/// scanned for its literals on its own.
fn concat_literals(stream: proc_macro2::TokenStream, out: &mut Vec<String>) {
    use proc_macro2::TokenTree;
    let mut joined = String::new();
    let mut arg: Vec<TokenTree> = Vec::new();
    let flush_arg = |arg: &mut Vec<TokenTree>, joined: &mut String, out: &mut Vec<String>| {
        if let [TokenTree::Literal(l)] = arg.as_slice()
            && let syn::Lit::Str(s) = syn::Lit::new(l.clone())
        {
            joined.push_str(&s.value());
        } else if !arg.is_empty() {
            if !joined.is_empty() {
                out.push(std::mem::take(joined));
            }
            all_str_literals(arg.drain(..).collect(), out);
        }
        arg.clear();
    };
    for tt in stream {
        if matches!(&tt, TokenTree::Punct(p) if p.as_char() == ',') {
            flush_arg(&mut arg, &mut joined, out);
        } else {
            arg.push(tt);
        }
    }
    flush_arg(&mut arg, &mut joined, out);
    if !joined.is_empty() {
        out.push(joined);
    }
}

/// Every string literal in `stream`, at any depth.
fn all_str_literals(stream: proc_macro2::TokenStream, out: &mut Vec<String>) {
    use proc_macro2::TokenTree;
    for tt in stream {
        match tt {
            TokenTree::Group(g) => all_str_literals(g.stream(), out),
            TokenTree::Literal(l) => {
                if let syn::Lit::Str(s) = syn::Lit::new(l) {
                    out.push(s.value());
                }
            }
            _ => {}
        }
    }
}

/// When `tts[i]` starts `#[cfg(test)]`, the index just after the item it gates (up to its
/// braces or the next `;`): test code may inspect other schemas through its admin pool.
pub(crate) fn cfg_test_item_end(tts: &[proc_macro2::TokenTree], i: usize) -> Option<usize> {
    use proc_macro2::{Delimiter, TokenTree};
    let TokenTree::Punct(p) = tts.get(i)? else {
        return None;
    };
    let TokenTree::Group(attr) = tts.get(i + 1)? else {
        return None;
    };
    if p.as_char() != '#' || attr.delimiter() != Delimiter::Bracket {
        return None;
    }
    let compact: String = attr.stream().to_string().split_whitespace().collect();
    if compact != "cfg(test)" {
        return None;
    }
    let mut j = i + 2;
    while let Some(tt) = tts.get(j) {
        j += 1;
        match tt {
            TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => break,
            TokenTree::Punct(p) if p.as_char() == ';' => break,
            _ => {}
        }
    }
    Some(j)
}

/// Skip an optional `::<...>` turbofish starting at `j`; returns the index after it.
fn skip_generics(tts: &[proc_macro2::TokenTree], mut j: usize) -> usize {
    use proc_macro2::TokenTree;
    let punct =
        |k: usize, c: char| matches!(tts.get(k), Some(TokenTree::Punct(p)) if p.as_char() == c);
    if !(punct(j, ':') && punct(j + 1, ':') && punct(j + 2, '<')) {
        return j;
    }
    let mut depth = 0usize;
    j += 2;
    while j < tts.len() {
        if punct(j, '<') {
            depth += 1;
        } else if punct(j, '>') {
            depth -= 1;
            if depth == 0 {
                return j + 1;
            }
        }
        j += 1;
    }
    j
}

/// One lexical piece of a SQL string, as far as relation names need.
#[derive(Debug, PartialEq)]
enum SqlTok {
    /// A bare word (lower-cased) or a double-quoted identifier (unquoted, case kept).
    Word(String, bool),
    Dot,
    Comma,
    Other,
}

/// Tokenize `sql`: single-quoted values vanish (they are data, not table names), double quotes
/// are stripped from identifiers.
fn sql_tokens(sql: &str) -> Vec<SqlTok> {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            i += 1;
            while i < chars.len() && chars[i] != '\'' {
                i += 1;
            }
            i += 1;
            out.push(SqlTok::Other);
        } else if c == '"' {
            let mut word = String::new();
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                word.push(chars[i]);
                i += 1;
            }
            i += 1;
            out.push(SqlTok::Word(word, true));
        } else if c.is_ascii_alphanumeric() || c == '_' || c == '$' {
            let mut word = String::new();
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                word.push(chars[i].to_ascii_lowercase());
                i += 1;
            }
            out.push(SqlTok::Word(word, false));
        } else {
            i += 1;
            match c {
                '.' => out.push(SqlTok::Dot),
                ',' => out.push(SqlTok::Comma),
                c if c.is_whitespace() => {}
                _ => out.push(SqlTok::Other),
            }
        }
    }
    out
}

/// Words that end a relation's optional alias.
const NOT_ALIAS: [&str; 22] = [
    "where",
    "join",
    "on",
    "group",
    "order",
    "limit",
    "left",
    "right",
    "inner",
    "full",
    "cross",
    "natural",
    "set",
    "union",
    "returning",
    "for",
    "having",
    "window",
    "using",
    "values",
    "select",
    "offset",
];

/// Every `<known schema>.<table>` that `sql` uses as a relation: a qualified name after `FROM`,
/// `JOIN`, `UPDATE`, `INTO`, `TABLE` or `USING`, or in a comma list after `FROM`. Column
/// references (`alias.col`) and aliases named like a schema are not relations.
fn schema_tables(sql: &str, known: &BTreeSet<&str>) -> BTreeSet<String> {
    let toks = sql_tokens(sql);
    let word = |i: usize| match toks.get(i) {
        Some(SqlTok::Word(w, quoted)) => Some((w.as_str(), *quoted)),
        _ => None,
    };
    let mut found = BTreeSet::new();
    for (i, _) in toks.iter().enumerate() {
        let Some((kw, false)) = word(i) else {
            continue;
        };
        if !matches!(kw, "from" | "join" | "update" | "into" | "table" | "using") {
            continue;
        }
        let list = matches!(kw, "from" | "using");
        let mut j = i + 1;
        if word(j) == Some(("only", false)) {
            j += 1;
        }
        loop {
            if let (Some((schema, _)), Some(SqlTok::Dot), Some((table, _))) =
                (word(j), toks.get(j + 1), word(j + 2))
            {
                let schema = schema.to_ascii_lowercase();
                if known.contains(schema.as_str()) {
                    found.insert(format!("{schema}.{}", table.to_ascii_lowercase()));
                }
                j += 3;
            } else {
                j += 1;
            }
            if !list {
                break;
            }
            // Skip `[AS] alias`, then continue only on a comma.
            if word(j) == Some(("as", false)) {
                j += 1;
            }
            if let Some((w, quoted)) = word(j)
                && (quoted || !NOT_ALIAS.contains(&w))
            {
                j += 1;
            }
            if toks.get(j) == Some(&SqlTok::Comma) {
                j += 1;
            } else {
                break;
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("tasks", true)]
    #[case("fx_widgets", true)]
    #[case("a1_b", true)]
    #[case("", false)]
    #[case("Tasks", false)]
    #[case("1tasks", false)]
    #[case("ta-sks", false)]
    #[case("public", false)]
    #[case("information_schema", false)]
    #[case("pg_toast", false)]
    #[case("migrator", false)]
    #[case("app", false)]
    fn schema_names(#[case] name: &str, #[case] ok: bool) {
        assert_eq!(validate_schema_name(name).is_ok(), ok, "{name}");
    }

    #[test]
    fn a_55_byte_schema_is_fine_and_56_is_not() {
        assert!(validate_schema_name(&"a".repeat(55)).is_ok());
        assert!(validate_schema_name(&"a".repeat(56)).is_err());
    }

    #[rstest]
    #[case("20261021000001_create_task.sql", true)]
    #[case("20261021000001_a.sql", true)]
    #[case("20261021000001_Create.sql", false)]
    #[case("2026102100001_create.sql", false)]
    #[case("20261021000001_.sql", false)]
    #[case("20261021000001create.sql", false)]
    #[case("20261021000001_create.up.sql", false)]
    #[case("20261021000001_create.sql.bak", false)]
    fn migration_names(#[case] name: &str, #[case] ok: bool) {
        assert_eq!(valid_migration_name(name), ok, "{name}");
    }

    #[test]
    fn the_canonical_sqlx_toml_passes_its_own_check() {
        assert_eq!(
            check_sqlx_toml(&sqlx_toml_text("tasks"), "tasks"),
            Vec::<String>::new()
        );
        assert!(!check_sqlx_toml(&sqlx_toml_text("tasks"), "notes").is_empty());
    }

    #[test]
    fn entries_parse_in_order_and_reject_unknown_keys() {
        let text = "# header
[[migrator]]
schema = \"a\"\ncrate = \"wrapt-a\"\npath = \"p/a\"\n\n\
                    [[migrator]]\nschema = \"b\"\ncrate = \"wrapt-b\"\npath = \"p/b\"\n";
        let entries = parse_entries(text).expect("parses");
        assert_eq!(
            entries
                .iter()
                .map(|e| e.schema.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(parse_entries("# only a header\n").expect("empty"), []);
        let err = parse_entries("[[migrator]]\nschema = \"a\"\n").expect_err("incomplete");
        assert!(
            err[0].contains("needs string keys schema, crate and path"),
            "{err:?}"
        );
        let err = parse_entries("[other]\nx = 1\n").expect_err("unknown table");
        assert!(err[0].contains("unknown top-level key other"), "{err:?}");
    }

    #[test]
    fn retired_entries_parse_with_both_keys() {
        let text = "[[retired]]\nschema = \"old\"\nreason = \"gone\"\n";
        let file = parse_file(text).expect("parses");
        assert_eq!(
            file.retired,
            [Retired {
                schema: "old".into(),
                reason: "gone".into()
            }]
        );
        assert_eq!(parse_entries(text).expect("entries only"), []);
        let err = parse_file("[[retired]]\nschema = \"old\"\n").expect_err("no reason");
        assert!(
            err[0].contains("needs string keys schema and reason"),
            "{err:?}"
        );
    }
}
