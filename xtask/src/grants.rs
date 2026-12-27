//! Derived grants (ADR-0002 enforcement 4, KR4 plan D4): the `grants.toml` model and the two
//! `arch-check` rules built on it.
//!
//! A platform crate that module roles call into (today only `wrapt-graph`) lists in
//! `crates/platform/<p>/grants.toml` what a module role needs:
//!
//! ```toml
//! [[schema]]
//! name = "graph"
//! privileges = ["USAGE"]
//! [[table]]
//! name = "graph.entity"
//! privileges = ["SELECT", "INSERT", "UPDATE"]
//! [[sequence]]
//! pattern = "graph.key_seq_*"
//! privileges = ["USAGE"]
//! scope = "owned-prefix"
//! ```
//!
//! - **Admissibility** ([`check_grant`], called by the SQL lint): in a service, module or
//!   fixture migration a `GRANT` is allowed only when every object, privilege and the single
//!   grantee (`wrapt_<own schema>`) are listed in some platform `grants.toml`. `REVOKE`,
//!   role grants and default privileges stay forbidden everywhere.
//! - **Completeness** ([`completeness`]): per crate and per platform file, all or nothing. A
//!   crate whose migrations grant anything from a file must grant the schema entry and every
//!   table entry with every listed privilege; module impl crates must grant every file.
//!   Sequence grants are per prefix and are checked at startup only.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use pg_query::protobuf::{GrantTargetType, ObjectType, RoleSpecType};
use serde_json::Value;

use crate::arch_check::Class;
use crate::metadata::Workspace;
use crate::sql_lint;

/// The file name inside a platform crate's directory.
pub const FILE_NAME: &str = "grants.toml";

/// `GRANT` privileges a `grants.toml` may list, per kind of object.
const SCHEMA_PRIVILEGES: &[&str] = &["USAGE"];
const TABLE_PRIVILEGES: &[&str] = &["SELECT", "INSERT", "UPDATE", "DELETE"];
const SEQUENCE_PRIVILEGES: &[&str] = &["USAGE", "SELECT", "UPDATE"];

/// The only scope a `[[sequence]]` entry may have: per-prefix sequences are granted to the
/// module that owns the prefix.
const SEQUENCE_SCOPE: &str = "owned-prefix";

/// `[[schema]]`: schema `USAGE`, which PostgreSQL checks before any object privilege.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaGrant {
    /// The schema name.
    pub name: String,
    /// Privileges, uppercase.
    pub privileges: Vec<String>,
}

/// `[[table]]`: one table of a platform schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableGrant {
    /// `schema.table`.
    pub name: String,
    /// Privileges, uppercase.
    pub privileges: Vec<String>,
}

/// `[[sequence]]`: the sequences matching `pattern` (`schema.prefix*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceGrant {
    /// `schema.prefix*`.
    pub pattern: String,
    /// Privileges, uppercase.
    pub privileges: Vec<String>,
}

/// One parsed `grants.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantsFile {
    /// The path relative to the workspace root, for messages.
    pub path: String,
    /// `[[schema]]` entries.
    pub schemas: Vec<SchemaGrant>,
    /// `[[table]]` entries.
    pub tables: Vec<TableGrant>,
    /// `[[sequence]]` entries.
    pub sequences: Vec<SequenceGrant>,
}

/// What kind of object a grant is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A schema.
    Schema,
    /// A table.
    Table,
    /// A sequence.
    Sequence,
}

/// One granted privilege on one object.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Granted {
    /// The kind of object.
    pub kind: Kind,
    /// The schema name or `schema.object`.
    pub name: String,
    /// The privilege, uppercase.
    pub privilege: String,
}

impl Granted {
    /// `USAGE on schema graph`, `SELECT on graph.entity`.
    #[must_use]
    pub fn describe(&self) -> String {
        match self.kind {
            Kind::Schema => format!("{} on schema {}", self.privilege, self.name),
            Kind::Table => format!("{} on {}", self.privilege, self.name),
            Kind::Sequence => format!("{} on sequence {}", self.privilege, self.name),
        }
    }
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn split_name(name: &str) -> Option<(&str, &str)> {
    let (schema, object) = name.split_once('.')?;
    (is_ident(schema) && is_ident(object)).then_some((schema, object))
}

fn privileges_of(
    t: &toml::Table,
    what: &str,
    allowed: &[&str],
    out: &mut Vec<String>,
) -> Vec<String> {
    let Some(list) = t.get("privileges").and_then(toml::Value::as_array) else {
        out.push(format!("{what} needs privileges = [..] (strings)"));
        return Vec::new();
    };
    let before = out.len();
    let mut privileges = Vec::new();
    for item in list {
        match item.as_str() {
            Some(p) if allowed.contains(&p) => {
                if privileges.iter().any(|q| q == p) {
                    out.push(format!("{what} lists {p} twice"));
                } else {
                    privileges.push(p.to_string());
                }
            }
            Some(p) => out.push(format!(
                "{what} has privilege {p}, which is not allowed here (allowed: {})",
                allowed.join(", ")
            )),
            None => out.push(format!("{what} has a privilege that is not a string")),
        }
    }
    if privileges.is_empty() && out.len() == before {
        out.push(format!("{what} lists no privileges"));
    }
    privileges
}

fn only_keys(t: &toml::Table, what: &str, keys: &[&str], out: &mut Vec<String>) {
    for key in t.keys().filter(|k| !keys.contains(&k.as_str())) {
        out.push(format!(
            "{what} has unknown key {key}; allowed: {}",
            keys.join(", ")
        ));
    }
}

/// Parse the text of one `grants.toml`.
///
/// # Errors
/// One line per problem, each starting with the entry it is about (the caller adds the file).
pub fn parse(text: &str, path: &str) -> Result<GrantsFile, Vec<String>> {
    let table: toml::Table = toml::from_str(text).map_err(|e| {
        vec![format!(
            "does not parse: {}. Fix the TOML syntax",
            e.message()
        )]
    })?;
    let mut problems = Vec::new();
    only_keys(
        &table,
        "the file",
        &["schema", "table", "sequence"],
        &mut problems,
    );
    let entries = |key: &str, problems: &mut Vec<String>| -> Vec<toml::Table> {
        match table.get(key) {
            None => Vec::new(),
            Some(toml::Value::Array(items)) => items
                .iter()
                .filter_map(|i| {
                    if let Some(t) = i.as_table() {
                        Some(t.clone())
                    } else {
                        problems.push(format!("[[{key}]] entry is not a table"));
                        None
                    }
                })
                .collect(),
            Some(_) => {
                problems.push(format!("{key} must be an array of [[{key}]] tables"));
                Vec::new()
            }
        }
    };
    let mut file = GrantsFile {
        path: path.to_string(),
        schemas: Vec::new(),
        tables: Vec::new(),
        sequences: Vec::new(),
    };
    for t in entries("schema", &mut problems) {
        let name = t.get("name").and_then(toml::Value::as_str).unwrap_or("");
        let what = format!("[[schema]] {name}");
        only_keys(&t, &what, &["name", "privileges"], &mut problems);
        if !is_ident(name) {
            problems.push(format!(
                "[[schema]] name {name:?} must match [a-z][a-z0-9_]*"
            ));
        }
        if file.schemas.iter().any(|s| s.name == name) {
            problems.push(format!("{what} is listed twice"));
        }
        let privileges = privileges_of(&t, &what, SCHEMA_PRIVILEGES, &mut problems);
        file.schemas.push(SchemaGrant {
            name: name.to_string(),
            privileges,
        });
    }
    for t in entries("table", &mut problems) {
        let name = t.get("name").and_then(toml::Value::as_str).unwrap_or("");
        let what = format!("[[table]] {name}");
        only_keys(&t, &what, &["name", "privileges"], &mut problems);
        match split_name(name) {
            None => problems.push(format!("[[table]] name {name:?} must be schema.table")),
            Some((schema, _)) => {
                if !file.schemas.iter().any(|s| s.name == schema) {
                    problems.push(format!(
                        "{what} is in schema {schema}, which has no [[schema]] entry"
                    ));
                }
            }
        }
        if file.tables.iter().any(|x| x.name == name) {
            problems.push(format!("{what} is listed twice"));
        }
        let privileges = privileges_of(&t, &what, TABLE_PRIVILEGES, &mut problems);
        file.tables.push(TableGrant {
            name: name.to_string(),
            privileges,
        });
    }
    for t in entries("sequence", &mut problems) {
        let pattern = t.get("pattern").and_then(toml::Value::as_str).unwrap_or("");
        let what = format!("[[sequence]] {pattern}");
        only_keys(
            &t,
            &what,
            &["pattern", "privileges", "scope"],
            &mut problems,
        );
        let stem = pattern.strip_suffix('*').unwrap_or("");
        match stem.split_once('.') {
            Some((schema, object))
                if is_ident(schema)
                    && !object.is_empty()
                    && object
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') =>
            {
                if !file.schemas.iter().any(|s| s.name == schema) {
                    problems.push(format!(
                        "{what} is in schema {schema}, which has no [[schema]] entry"
                    ));
                }
            }
            _ => problems.push(format!(
                "[[sequence]] pattern {pattern:?} must be schema.prefix* (one trailing *)"
            )),
        }
        if t.get("scope").and_then(toml::Value::as_str) != Some(SEQUENCE_SCOPE) {
            problems.push(format!("{what} needs scope = \"{SEQUENCE_SCOPE}\""));
        }
        let privileges = privileges_of(&t, &what, SEQUENCE_PRIVILEGES, &mut problems);
        file.sequences.push(SequenceGrant {
            pattern: pattern.to_string(),
            privileges,
        });
    }
    if problems.is_empty() {
        Ok(file)
    } else {
        Err(problems)
    }
}

/// Every platform crate's `grants.toml` (`crates/platform/*/grants.toml` among the workspace
/// members), sorted by path; unreadable or malformed files are violations naming the file.
#[must_use]
pub fn load_all(ws: &Workspace, classes: &BTreeMap<&str, Class>) -> (Vec<GrantsFile>, Vec<String>) {
    let mut files = Vec::new();
    let mut problems = Vec::new();
    let mut members: Vec<_> = ws
        .members
        .iter()
        .filter(|m| matches!(classes.get(m.name.as_str()), Some(Class::Platform(_))))
        .collect();
    members.sort_by(|a, b| a.dir.cmp(&b.dir));
    for m in members {
        let rel = format!("{}/{FILE_NAME}", m.dir);
        let path = ws.root.join(&rel);
        if !path.is_file() {
            continue;
        }
        match fs::read_to_string(&path) {
            Ok(text) => match parse(&text, &rel) {
                Ok(file) => files.push(file),
                Err(list) => {
                    for p in list {
                        problems.push(format!("error: {rel}: {p}"));
                    }
                }
            },
            Err(e) => problems.push(format!("error: cannot read {rel}: {e}")),
        }
    }
    (files, problems)
}

/// Does `name` (`schema.object`) match the sequence `pattern` (`schema.prefix*`)?
#[must_use]
pub fn pattern_matches(pattern: &str, name: &str) -> bool {
    pattern
        .strip_suffix('*')
        .and_then(|stem| name.strip_prefix(stem))
        .is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

// ---- admissibility ----

fn reject(reason: &str) -> String {
    format!(
        "GRANT/REVOKE is not allowed in migrations unless a platform grants.toml lists it: \
         {reason}. Generate the allowed grants with `cargo xtask new-grants`"
    )
}

fn names_of_string_nodes(objects: &[Value]) -> Vec<String> {
    objects
        .iter()
        .filter_map(|o| o.pointer("/node/String/sval").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect()
}

/// Judge one `GrantStmt` of a crate that owns schema `own`.
///
/// # Errors
/// The messages (without file prefix) when the statement is not admissible.
#[allow(clippy::too_many_lines)]
pub fn check_grant(
    body: &Value,
    files: &[GrantsFile],
    own: &str,
) -> Result<Vec<Granted>, Vec<String>> {
    let mut errs: Vec<String> = Vec::new();
    if body.get("is_grant").and_then(Value::as_bool) != Some(true) {
        return Err(vec![reject(
            "REVOKE is never allowed (migrations do not take grants away, so a shrinking \
             grants.toml cannot stop startup); remove it",
        )]);
    }
    if body.get("grant_option").and_then(Value::as_bool) == Some(true) {
        errs.push(reject(
            "WITH GRANT OPTION would let the role pass the privilege on; remove it",
        ));
    }
    if body.get("grantor").is_some_and(|g| !g.is_null()) {
        errs.push(reject("GRANTED BY is not allowed; remove it"));
    }
    let targtype = body.get("targtype").and_then(Value::as_i64).unwrap_or(0);
    if targtype != GrantTargetType::AclTargetObject as i64 {
        errs.push(reject(
            "GRANT ... ON ALL ... IN SCHEMA and default privileges are not allowed; grant each \
             listed table by name",
        ));
    }
    let privileges: Vec<&Value> = body
        .get("privileges")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let mut privs: Vec<String> = Vec::new();
    if privileges.is_empty() {
        errs.push(reject(
            "GRANT ALL [PRIVILEGES] is not allowed; list the privileges grants.toml gives",
        ));
    }
    for p in privileges {
        let ap = p.pointer("/node/AccessPriv");
        if ap
            .and_then(|a| a.get("cols"))
            .and_then(Value::as_array)
            .is_some_and(|c| !c.is_empty())
        {
            errs.push(reject(
                "GRANT on columns is not allowed; grant the whole table with the privileges \
                 grants.toml lists",
            ));
        }
        match ap.and_then(|a| a.get("priv_name")).and_then(Value::as_str) {
            Some(name) => privs.push(name.to_uppercase()),
            None => errs.push(reject(
                "GRANT ALL [PRIVILEGES] is not allowed; list the privileges",
            )),
        }
    }
    let role = format!("harness_{own}");
    let grantees: Vec<Option<String>> = body
        .get("grantees")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|g| {
                    let spec = g.pointer("/node/RoleSpec")?;
                    (spec.get("roletype").and_then(Value::as_i64)
                        == Some(RoleSpecType::RolespecCstring as i64))
                    .then(|| {
                        spec.get("rolename")
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                    })
                    .flatten()
                })
                .collect()
        })
        .unwrap_or_default();
    if grantees.len() != 1 || grantees[0].as_deref() != Some(role.as_str()) {
        let shown: Vec<String> = grantees
            .iter()
            .map(|g| g.clone().unwrap_or_else(|| "a special role".to_string()))
            .collect();
        let hint = if shown.iter().any(|g| g.starts_with("workplace_plugin_")) {
            "; a plugin login role (workplace_plugin_<id>) takes no grant of its own, it reaches data only through its schema roles"
        } else {
            ""
        };
        errs.push(reject(&format!(
            "the only grantee is {role} (this crate's own role), not {}{hint}",
            shown.join(", ")
        )));
    }

    let objtype = body
        .get("objtype")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .and_then(|v| ObjectType::try_from(v).ok());
    let objects: Vec<Value> = body
        .get("objects")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut granted = Vec::new();
    match objtype {
        Some(ObjectType::ObjectSchema) => {
            for name in names_of_string_nodes(&objects) {
                let listed: Vec<(&GrantsFile, &SchemaGrant)> = files
                    .iter()
                    .flat_map(|f| f.schemas.iter().map(move |s| (f, s)))
                    .filter(|(_, s)| s.name == name)
                    .collect();
                if listed.is_empty() {
                    let known: BTreeSet<&str> = files
                        .iter()
                        .flat_map(|f| f.schemas.iter().map(|s| s.name.as_str()))
                        .collect();
                    errs.push(reject(&format!(
                        "schema {name} is not listed in any platform grants.toml (listed: {})",
                        if known.is_empty() {
                            "none".to_string()
                        } else {
                            known.into_iter().collect::<Vec<_>>().join(", ")
                        }
                    )));
                    continue;
                }
                for p in &privs {
                    if listed.iter().any(|(_, s)| s.privileges.contains(p)) {
                        granted.push(Granted {
                            kind: Kind::Schema,
                            name: name.clone(),
                            privilege: p.clone(),
                        });
                    } else {
                        let (f, s) = listed[0];
                        errs.push(reject(&format!(
                            "{p} on schema {name} is not in {}, which lists only {}",
                            f.path,
                            s.privileges.join(", ")
                        )));
                    }
                }
            }
        }
        Some(t @ (ObjectType::ObjectTable | ObjectType::ObjectSequence)) => {
            let is_table = t == ObjectType::ObjectTable;
            for obj in &objects {
                let rv = obj.pointer("/node/RangeVar");
                let schema = rv
                    .and_then(|r| r.get("schemaname"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let rel = rv
                    .and_then(|r| r.get("relname"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if schema.is_empty() {
                    errs.push(reject(&format!("{rel} must be schema-qualified")));
                    continue;
                }
                let name = format!("{schema}.{rel}");
                let listed: Vec<(&GrantsFile, &[String])> = if is_table {
                    files
                        .iter()
                        .flat_map(|f| {
                            f.tables
                                .iter()
                                .filter(|x| x.name == name)
                                .map(move |x| (f, x.privileges.as_slice()))
                        })
                        .collect()
                } else {
                    files
                        .iter()
                        .flat_map(|f| {
                            f.sequences
                                .iter()
                                .filter(|x| pattern_matches(&x.pattern, &name))
                                .map(move |x| (f, x.privileges.as_slice()))
                        })
                        .collect()
                };
                if listed.is_empty() {
                    errs.push(reject(&if is_table {
                        format!("table {name} is not listed in any platform grants.toml")
                    } else {
                        format!("no platform grants.toml has a sequence pattern matching {name}")
                    }));
                    continue;
                }
                let kind = if is_table {
                    Kind::Table
                } else {
                    Kind::Sequence
                };
                for p in &privs {
                    if listed.iter().any(|(_, ps)| ps.contains(p)) {
                        granted.push(Granted {
                            kind,
                            name: name.clone(),
                            privilege: p.clone(),
                        });
                    } else {
                        let (f, ps) = listed[0];
                        errs.push(reject(&format!(
                            "{p} on {name} is not in {}, which lists only {}",
                            f.path,
                            ps.join(", ")
                        )));
                    }
                }
            }
        }
        other => errs.push(reject(&format!(
            "GRANT ON {} is not allowed; only schemas, tables and sequences listed in a \
             platform grants.toml may be granted",
            other.map_or_else(|| "an unknown object".to_string(), |t| format!("{t:?}"))
        ))),
    }
    if errs.is_empty() {
        Ok(granted)
    } else {
        Err(errs)
    }
}

/// The schemas a set of admissible grants touches (the only cross-schema references the
/// ownership walk allows in that statement).
#[must_use]
pub fn schemas_of(granted: &[Granted]) -> BTreeSet<String> {
    granted
        .iter()
        .map(|g| match g.kind {
            Kind::Schema => g.name.clone(),
            _ => g
                .name
                .split_once('.')
                .map_or(g.name.clone(), |(s, _)| s.to_string()),
        })
        .collect()
}

/// Every admissible grant in `sql` (inadmissible statements and unparsable files grant
/// nothing).
#[must_use]
pub fn collect(sql: &str, files: &[GrantsFile], own: &str) -> BTreeSet<Granted> {
    let mut out = BTreeSet::new();
    if let Ok((_, stmts)) = sql_lint::parse(sql) {
        for (kind, body) in &stmts {
            if kind == "GrantStmt"
                && let Ok(items) = check_grant(body, files, own)
            {
                out.extend(items);
            }
        }
    }
    out
}

// ---- completeness ----

/// What `file` requires of a crate: the schema entries and every table entry, with every
/// privilege (sequences are checked at startup).
#[must_use]
pub fn required(file: &GrantsFile) -> BTreeSet<Granted> {
    let mut out = BTreeSet::new();
    for s in &file.schemas {
        for p in &s.privileges {
            out.insert(Granted {
                kind: Kind::Schema,
                name: s.name.clone(),
                privilege: p.clone(),
            });
        }
    }
    for t in &file.tables {
        for p in &t.privileges {
            out.insert(Granted {
                kind: Kind::Table,
                name: t.name.clone(),
                privilege: p.clone(),
            });
        }
    }
    out
}

/// The completeness rule for one crate given everything its migrations grant. `is_module` is
/// true for module impl crates, which must grant every file.
#[must_use]
pub fn completeness(
    krate: &str,
    is_module: bool,
    granted: &BTreeSet<Granted>,
    files: &[GrantsFile],
) -> Vec<String> {
    let mut out = Vec::new();
    for file in files {
        let need = required(file);
        let have: BTreeSet<&Granted> = granted.iter().filter(|g| need.contains(*g)).collect();
        let any = granted.iter().any(|g| {
            g.kind != Kind::Sequence && need.iter().any(|n| n.kind == g.kind && n.name == g.name)
        });
        if !any {
            if is_module && !need.is_empty() {
                out.push(format!(
                    "error: {krate} migrations grant nothing from {}; every module crate needs \
                     those grants to call the platform crate. Run `cargo xtask new-grants \
                     --package {krate}`.",
                    file.path
                ));
            }
            continue;
        }
        let missing: Vec<String> = need
            .iter()
            .filter(|n| !have.contains(n))
            .map(Granted::describe)
            .collect();
        if !missing.is_empty() {
            out.push(format!(
                "error: {krate} migrations grant only part of {}; missing: {}. Add the missing \
                 GRANTs (`cargo xtask new-grants --package {krate}` writes the full set).",
                file.path,
                missing.join(", ")
            ));
        }
    }
    out
}

// ---- the new-grants text ----

/// The `GRANT` statements that give `role` everything `files` list for schemas and tables.
#[must_use]
pub fn grant_statements(files: &[GrantsFile], role: &str) -> Vec<String> {
    let mut out = Vec::new();
    for file in files {
        for s in &file.schemas {
            out.push(format!(
                "GRANT {} ON SCHEMA {} TO {role};",
                s.privileges.join(", "),
                s.name
            ));
        }
        for t in &file.tables {
            out.push(format!(
                "GRANT {} ON {} TO {role};",
                t.privileges.join(", "),
                t.name
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRAPH: &str = r#"
[[schema]]
name = "graph"
privileges = ["USAGE"]
[[table]]
name = "graph.entity"
privileges = ["SELECT", "INSERT", "UPDATE"]
[[sequence]]
pattern = "graph.key_seq_*"
privileges = ["USAGE"]
scope = "owned-prefix"
"#;

    fn file() -> GrantsFile {
        parse(GRAPH, "crates/platform/graph/grants.toml").expect("parses")
    }

    #[test]
    fn the_documented_format_parses() {
        let f = file();
        assert_eq!(f.schemas[0].name, "graph");
        assert_eq!(f.tables[0].privileges, ["SELECT", "INSERT", "UPDATE"]);
        assert_eq!(f.sequences[0].pattern, "graph.key_seq_*");
    }

    #[test]
    fn malformed_files_say_what_is_wrong() {
        let bad = |text: &str| parse(text, "p").expect_err(text).join("\n");
        assert!(bad("[[schema").contains("does not parse"));
        assert!(bad("[other]\nx = 1\n").contains("unknown key other"));
        assert!(bad("[[schema]]\nname = \"graph\"\n").contains("needs privileges"));
        assert!(
            bad("[[schema]]\nname = \"graph\"\nprivileges = [\"CREATE\"]\n")
                .contains("privilege CREATE, which is not allowed")
        );
        assert!(
            bad("[[table]]\nname = \"graph.entity\"\nprivileges = [\"SELECT\"]\n")
                .contains("has no [[schema]] entry")
        );
        assert!(
            bad(&GRAPH.replace("graph.key_seq_*", "graph.key_seq_"))
                .contains("must be schema.prefix*")
        );
        assert!(bad(&GRAPH.replace("scope = \"owned-prefix\"", "")).contains("needs scope"));
        assert!(
            bad(&GRAPH.replace("\"SELECT\", \"INSERT\"", "\"SELECT\", \"SELECT\""))
                .contains("twice")
        );
        assert!(
            bad(&GRAPH.replace("\"SELECT\", \"INSERT\", \"UPDATE\"", "\"TRUNCATE\""))
                .contains("TRUNCATE")
        );
    }

    #[test]
    fn sequence_patterns_match_one_trailing_identifier() {
        assert!(pattern_matches("graph.key_seq_*", "graph.key_seq_t"));
        assert!(pattern_matches("graph.key_seq_*", "graph.key_seq_th"));
        assert!(!pattern_matches("graph.key_seq_*", "graph.key_seq_"));
        assert!(!pattern_matches("graph.key_seq_*", "graph.other"));
        assert!(!pattern_matches("graph.key_seq_*", "graph.key_seq_T"));
        assert!(!pattern_matches("graph.key_seq_*", "tasks.key_seq_t"));
    }

    fn grant(sql: &str) -> Result<Vec<Granted>, Vec<String>> {
        let (_, stmts) = sql_lint::parse(sql).expect("parses");
        let (kind, body) = &stmts[0];
        assert_eq!(kind, "GrantStmt");
        check_grant(body, &[file()], "tasks")
    }

    #[test]
    fn listed_grants_to_the_own_role_are_admissible() {
        let ok = grant("GRANT SELECT, INSERT ON graph.entity TO harness_tasks;").expect("ok");
        assert_eq!(ok.len(), 2);
        assert!(grant("GRANT USAGE ON SCHEMA graph TO harness_tasks;").is_ok());
        assert!(grant("GRANT USAGE ON SEQUENCE graph.key_seq_t TO harness_tasks;").is_ok());
        assert!(grant("GRANT SELECT ON TABLE graph.entity TO harness_tasks;").is_ok());
    }

    #[test]
    fn a_plugin_login_role_never_takes_a_grant() {
        // Plugin login roles (`workplace_plugin_<id>`) reach data only through their schema roles
        // (PL1b-2): a migration may grant to the crate's own role and nothing else.
        for sql in [
            "GRANT SELECT ON graph.entity TO workplace_plugin_tasks;",
            "GRANT SELECT ON graph.entity TO harness_tasks, workplace_plugin_notes;",
        ] {
            let err = grant(sql).expect_err(sql).join("\n");
            assert!(err.contains("plugin login role"), "{sql}: {err}");
            assert!(err.contains("cargo xtask new-grants"), "{sql}: {err}");
        }
        assert!(grant("GRANT SELECT ON graph.entity TO harness_tasks;").is_ok());
    }

    #[test]
    fn everything_else_is_rejected_with_the_reason() {
        for (sql, needle) in [
            (
                "GRANT CREATE ON SCHEMA graph TO harness_tasks;",
                "CREATE on schema graph is not in",
            ),
            (
                "GRANT USAGE ON SCHEMA notes TO harness_tasks;",
                "schema notes is not listed",
            ),
            (
                "GRANT DELETE ON graph.entity TO harness_tasks;",
                "DELETE on graph.entity is not in",
            ),
            (
                "GRANT SELECT ON graph.entity TO harness_notes;",
                "the only grantee is harness_tasks",
            ),
            (
                "GRANT SELECT ON graph.entity TO harness_tasks, bob;",
                "not harness_tasks, bob",
            ),
            (
                "GRANT SELECT ON graph.entity TO harness_tasks WITH GRANT OPTION;",
                "WITH GRANT OPTION",
            ),
            ("GRANT ALL ON graph.entity TO harness_tasks;", "GRANT ALL"),
            (
                "GRANT SELECT (id) ON graph.entity TO harness_tasks;",
                "GRANT on columns",
            ),
            (
                "GRANT SELECT ON ALL TABLES IN SCHEMA graph TO harness_tasks;",
                "ON ALL ... IN SCHEMA",
            ),
            (
                "GRANT SELECT ON graph.unlisted TO harness_tasks;",
                "table graph.unlisted is not listed",
            ),
            (
                "GRANT SELECT ON notes.note TO harness_tasks;",
                "table notes.note is not listed",
            ),
            (
                "GRANT UPDATE ON SEQUENCE graph.key_seq_t TO harness_tasks;",
                "UPDATE on graph.key_seq_t is not in",
            ),
            (
                "GRANT USAGE ON SEQUENCE graph.other TO harness_tasks;",
                "no platform grants.toml has a sequence pattern",
            ),
            (
                "REVOKE SELECT ON graph.entity FROM harness_tasks;",
                "REVOKE is never allowed",
            ),
            (
                "GRANT SELECT ON entity TO harness_tasks;",
                "must be schema-qualified",
            ),
            (
                "GRANT EXECUTE ON FUNCTION now() TO harness_tasks;",
                "GRANT ON ObjectFunction",
            ),
        ] {
            let err = grant(sql).expect_err(sql).join("\n");
            assert!(err.contains(needle), "{sql}: {err}");
            assert!(err.contains("cargo xtask new-grants"), "{sql}: {err}");
        }
    }

    #[test]
    fn completeness_is_all_or_nothing_per_file() {
        let f = file();
        let all: BTreeSet<Granted> = required(&f);
        assert!(completeness("wrapt-tasks", true, &all, std::slice::from_ref(&f)).is_empty());
        // Nothing: only module crates are told off.
        let none = BTreeSet::new();
        assert!(completeness("wrapt-fixture-x", false, &none, std::slice::from_ref(&f)).is_empty());
        let m = completeness("wrapt-tasks", true, &none, std::slice::from_ref(&f));
        assert_eq!(m.len(), 1);
        assert!(
            m[0].contains("grant nothing from crates/platform/graph/grants.toml"),
            "{m:?}"
        );
        // Part: everyone is.
        let mut part = all;
        part.retain(|g| g.name != "graph.entity" || g.privilege != "UPDATE");
        let m = completeness("wrapt-fixture-x", false, &part, &[f]);
        assert_eq!(m.len(), 1);
        assert!(m[0].contains("missing: UPDATE on graph.entity."), "{m:?}");
    }

    #[test]
    fn generated_statements_are_admissible() {
        let f = file();
        let sql = grant_statements(std::slice::from_ref(&f), "harness_tasks").join("\n");
        assert_eq!(
            collect(&sql, std::slice::from_ref(&f), "tasks"),
            required(&f)
        );
    }
}
