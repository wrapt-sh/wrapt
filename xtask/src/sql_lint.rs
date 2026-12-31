//! SQL lint for migrations and committed `.sqlx` queries (KR2 plan, section 5.4 rules 6 to 9).
//!
//! The parser is `pg_query` (PostgreSQL's own grammar). Its parse tree is serialised to
//! `serde_json` and walked generically, so no node type is skipped. The structure of that
//! JSON: each statement is `{"stmt": {"node": {"<Kind>": {..}}}}`; fields typed `Node` wrap
//! their value the same way, while embedded messages (`RangeVar`, `TypeName`, ..) are bare
//! objects, so the walker recognises them by their fields.
//!
//! - Rule 7 (statement kinds) reads the `<Kind>` of each top-level statement, plus the object
//!   type or the `ALTER TABLE` sub-commands where the kind alone is not enough.
//! - Rule 8 (schema ownership) is one recursive walk over the whole tree of each statement:
//!   `RangeVar` (tables, views, sequences, index targets, DML targets), `TypeName` and
//!   `FuncCall` (qualified types and functions), `TypeCast` to `reg*` types and
//!   `nextval`-like calls (relation names in string literals), `DefElem` `owned_by`,
//!   `CommentStmt`, `DropStmt`, `RenameStmt` and domain names (names carried as string lists),
//!   and the `pktable` of foreign keys (the only place the cross-schema exception applies).
//! - Enum values are compared through the typed `pg_query::protobuf` enums, never as numbers.

use std::collections::BTreeSet;

use pg_query::protobuf::{AlterTableType, ConstrType, ObjectType, VariableSetKind};
use serde_json::Value;

use crate::grants::{self, GrantsFile};

/// Header of a no-transaction migration, second line (squawk reads it as a comment).
pub const SQUAWK_ASSUME_LINE: &str = "-- squawk-disable-assume-in-transaction";
/// Header of a no-transaction migration, third line.
pub const SQUAWK_IGNORE_LINE: &str =
    "-- squawk-ignore-file require-lock-timeout, require-statement-timeout";
/// First line of a no-transaction migration; sqlx tests `sql.starts_with(..)`.
pub const NO_TRANSACTION: &str = "-- no-transaction";

/// A statement kind that migrations may use although rule 7 forbids it. Every entry needs a
/// reason and an ADR reference.
#[derive(Debug, Clone, Copy)]
pub struct StatementException {
    /// The crate that may use it.
    pub krate: &'static str,
    /// The statement label as reported in the violation, for example `GRANT/REVOKE`.
    pub kind: &'static str,
    /// When set, the exception covers only the function or trigger of this name (the last
    /// segment of the function name; the trigger name), so one allowed object does not open the
    /// statement kind to the whole crate.
    pub object: Option<&'static str>,
    /// Why the exception exists.
    pub reason: &'static str,
    /// The ADR that allows it.
    pub adr: &'static str,
}

/// A source file that may name tables of a schema its crate does not own in literal SQL
/// (the `xtask` literal-SQL rule, migrations rule 11). Every entry needs a reason and an ADR
/// reference.
#[derive(Debug, Clone, Copy)]
pub struct LiteralSqlException {
    /// The crate.
    pub krate: &'static str,
    /// The file, relative to the crate's directory.
    pub file: &'static str,
    /// The schemas the file may name.
    pub schemas: &'static [&'static str],
    /// Why the exception exists.
    pub reason: &'static str,
    /// The ADR that allows it.
    pub adr: &'static str,
}

/// Exceptions for literal SQL across schemas. They are temporary: each names when it goes.
pub const LITERAL_SQL_EXCEPTIONS: &[LiteralSqlException] = &[LiteralSqlException {
    krate: "wrapt-directory",
    file: "src/legacy.rs",
    schemas: &["crm"],
    reason: "temporary reverse dual-write, ADR-0126 section 15; removed in DR7a",
    adr: "ADR-0126",
}];

/// Exceptions for forbidden statement kinds. `wrapt-search` builds its accent-insensitive text
/// search configurations in its own schema (ADR-0011 D3); the schema-ownership rule checks the
/// names in both statements.
pub const STATEMENT_EXCEPTIONS: &[StatementException] = &[
    StatementException {
        krate: PLUGIN_DB,
        kind: "CREATE FUNCTION/PROCEDURE",
        object: None,
        reason: "the database interface of plugins is made of functions: a plugin's login has no right on the shared tables, and a check in the plugin's own program could be left out",
        adr: "ADR-0136",
    },
    StatementException {
        krate: PLUGIN_DB,
        kind: "GRANT/REVOKE",
        object: None,
        reason: "the functions are for the group of plugins and the server, and for nobody else",
        adr: "ADR-0136",
    },
    StatementException {
        krate: "wrapt-search",
        kind: "CREATE TEXT SEARCH CONFIGURATION",
        object: None,
        reason: "accent-insensitive full text (unaccent dictionary)",
        adr: "ADR-0011",
    },
    StatementException {
        krate: "wrapt-search",
        kind: "ALTER TEXT SEARCH CONFIGURATION",
        object: None,
        reason: "accent-insensitive full text (unaccent dictionary)",
        adr: "ADR-0011",
    },
    StatementException {
        krate: "wrapt-projects",
        kind: "GRANT/REVOKE",
        object: None,
        reason: "identity's role adds a new user to projects in the user's own transaction: USAGE on the schema and INSERT on projects.member only",
        adr: "ADR-0112",
    },
    StatementException {
        krate: "wrapt-crm",
        kind: "GRANT/REVOKE",
        object: None,
        reason: "temporary reverse dual-write, ADR-0126 section 15, revoked in DR7b: the Directory writes the legacy CRM base rows (person, person_email, affiliation; it reads company) in its own transactions so the previous release still reads them",
        adr: "ADR-0126",
    },
    StatementException {
        krate: "wrapt-threads",
        kind: "CREATE FUNCTION/PROCEDURE",
        object: Some(PLATFORM_PROJECT_TRIGGER),
        reason: "the previous release inserts threads without platform_project_id; the function gives such a row the first project (expand step, dropped at N+2)",
        adr: "ADR-0112",
    },
    StatementException {
        krate: "wrapt-threads",
        kind: "CREATE TRIGGER",
        object: Some(PLATFORM_PROJECT_TRIGGER),
        reason: "the BEFORE INSERT trigger that calls the function above (expand step, dropped at N+2)",
        adr: "ADR-0112",
    },
    StatementException {
        krate: "wrapt-revenue",
        kind: "CREATE FUNCTION/PROCEDURE",
        object: Some(WAREHOUSE_ID_TRIGGER),
        reason: "the previous release inserts revenue.source without warehouse_id; the function gives such a row the key (or key plus the uuid when taken), under a per-key advisory lock (expand step, dropped at the contract step)",
        adr: "ADR-0112",
    },
    StatementException {
        krate: "wrapt-revenue",
        kind: "CREATE TRIGGER",
        object: Some(WAREHOUSE_ID_TRIGGER),
        reason: "the BEFORE INSERT trigger that calls the function above (expand step, dropped at the contract step)",
        adr: "ADR-0112",
    },
];

/// The crate of the database interface through which plugins reach the shared tables. Its views and
/// functions are the one place outside the owning crates that names them.
pub const PLUGIN_DB: &str = "wrapt-plugin-db";

/// The schemas the views of [`PLUGIN_DB`] read.
const PLUGIN_DB_SCHEMAS: &[&str] = &[
    "graph",
    "events",
    "jobs",
    "wrapt_foundation_v1",
    "wrapt_api_v1",
];

/// The name of the one function and the one trigger of `revenue.source` that default
/// `warehouse_id` for an N-1 insert (ADR-0112 "PJ8h notes").
pub const WAREHOUSE_ID_TRIGGER: &str = "source_warehouse_id_default";

/// The name of the one function and the one trigger of `threads.thread` that set
/// `platform_project_id` when an N-1 insert leaves it null (ADR-0112 "Absorbing the Threads
/// projects").
pub const PLATFORM_PROJECT_TRIGGER: &str = "thread_platform_project_default";

/// The only migration files that may `CREATE FUNCTION` and `CREATE TRIGGER`: the PJ3 compatibility
/// triggers (ADR-0112, "Absorbing the Threads projects") that stamp the first project on rows the
/// previous binary (N-1) inserts without one. Each is named by crate and file name; they go at the
/// contract step (PJ8). Every other trigger or function stays forbidden.
pub const TRIGGER_MIGRATIONS: &[(&str, &str)] = &[
    (
        "wrapt-tasks",
        "20261113130020_task_project_compat_trigger.sql",
    ),
    (
        "wrapt-notes",
        "20261113140010_notes_project_compat_trigger.sql",
    ),
];

/// The only migration files that may `CREATE FUNCTION` and `CREATE TRIGGER` for a plugin purge
/// fence (ADR-0115, PL7): a statement-level trigger on every table of a module with many writers
/// that reads the module's `purge_fence` row and refuses the write while a purge runs. Each is
/// named by crate and file name.
pub const PURGE_FENCE_MIGRATIONS: &[(&str, &str)] = &[
    ("wrapt-notes", "20261122120000_purge_fence.sql"),
    // The demo tags table joins the guarded tables (OS6f).
    ("wrapt-notes", "20261124100000_demo_record.sql"),
    // The table of page shares does as well (NTS-FR-91).
    ("wrapt-notes", "20261220140000_page_share.sql"),
];

/// The only migration files that may fill a schema of functions that other plugins call (the `api`
/// key of `migrators.toml`), with that schema: `CREATE FUNCTION`, the `REVOKE` that takes every
/// function from `PUBLIC`, and the `DO` block that grants them to the plugins in the database. The
/// lint cannot see the bodies; the crate's tests run them.
pub const API_MIGRATIONS: &[(&str, &str, &str)] = &[
    (
        "wrapt-directory",
        "20261231104756_directory_api_platform.sql",
        "directory_api_v1",
    ),
    (
        "wrapt-directory",
        "20261231104758_directory_api_writes.sql",
        "directory_api_v1",
    ),
    (
        "wrapt-directory",
        "20261231111414_directory_api_own.sql",
        "directory_api_v1",
    ),
];

/// The [`StatementException`] kind that lets a file name the schema of functions it fills.
const API_SCHEMA: &str = "schema of functions";

/// The only migration files that may `DROP TRIGGER` and `DROP FUNCTION`, and the exact objects each
/// may drop: the contract step (PJ8e, ADR-0112) that removes the N-1 compatibility triggers above
/// and the threads default trigger. Each entry is `(crate, file, kind, object)`; `object` is the
/// trigger name or the function's last name segment. Every other `DROP TRIGGER` or `DROP FUNCTION`
/// stays forbidden.
pub const DROP_TRIGGER_MIGRATIONS: &[(&str, &str, &str, &str)] = &[
    (
        "wrapt-tasks",
        "20261118000002_task_drop_project_triggers.sql",
        "DROP TRIGGER",
        "task_stamp_project",
    ),
    (
        "wrapt-tasks",
        "20261118000002_task_drop_project_triggers.sql",
        "DROP TRIGGER",
        "label_stamp_project",
    ),
    (
        "wrapt-tasks",
        "20261118000002_task_drop_project_triggers.sql",
        "DROP TRIGGER",
        "task_type_stamp_project",
    ),
    (
        "wrapt-tasks",
        "20261118000002_task_drop_project_triggers.sql",
        "DROP TRIGGER",
        "custom_field_def_stamp_project",
    ),
    (
        "wrapt-tasks",
        "20261118000002_task_drop_project_triggers.sql",
        "DROP FUNCTION/PROCEDURE",
        "stamp_platform_project",
    ),
    (
        "wrapt-tasks",
        "20261118000002_task_drop_project_triggers.sql",
        "DROP FUNCTION/PROCEDURE",
        "stamp_project",
    ),
    (
        "wrapt-threads",
        "20261118000011_thread_drop_project_trigger.sql",
        "DROP TRIGGER",
        PLATFORM_PROJECT_TRIGGER,
    ),
    (
        "wrapt-threads",
        "20261118000011_thread_drop_project_trigger.sql",
        "DROP FUNCTION/PROCEDURE",
        PLATFORM_PROJECT_TRIGGER,
    ),
];

/// The statement exceptions for one migration file: [`STATEMENT_EXCEPTIONS`] plus
/// `CREATE FUNCTION` and `CREATE TRIGGER` when `(krate, file)` is in [`TRIGGER_MIGRATIONS`], plus
/// the exact `DROP TRIGGER` and `DROP FUNCTION` objects of [`DROP_TRIGGER_MIGRATIONS`].
#[must_use]
pub fn exceptions_for_file(krate: &str, file: &str) -> Vec<StatementException> {
    let mut out = STATEMENT_EXCEPTIONS.to_vec();
    if let Some(&(krate, _)) = TRIGGER_MIGRATIONS
        .iter()
        .find(|&&(k, f)| k == krate && f == file)
    {
        for kind in ["CREATE FUNCTION/PROCEDURE", "CREATE TRIGGER"] {
            out.push(StatementException {
                krate,
                kind,
                object: None,
                reason: "PJ3 N-1 compatibility trigger that stamps the first project",
                adr: "ADR-0112",
            });
        }
    }
    if let Some(&(krate, _)) = PURGE_FENCE_MIGRATIONS
        .iter()
        .find(|&&(k, f)| k == krate && f == file)
    {
        for kind in ["CREATE FUNCTION/PROCEDURE", "CREATE TRIGGER"] {
            out.push(StatementException {
                krate,
                kind,
                object: None,
                reason: "plugin purge fence: statement-level write guard on every table of the module",
                adr: "ADR-0115",
            });
        }
    }
    if let Some(&(krate, _, schema)) = API_MIGRATIONS
        .iter()
        .find(|&&(k, f, _)| k == krate && f == file)
    {
        for (kind, object) in [
            (API_SCHEMA, Some(schema)),
            ("CREATE FUNCTION/PROCEDURE", None),
            ("GRANT/REVOKE", None),
            ("DO", None),
        ] {
            out.push(StatementException {
                krate,
                kind,
                object,
                reason: "versioned write functions that a plugin calls in its own transaction",
                adr: "ADR-0136",
            });
        }
    }
    for &(k, f, kind, object) in DROP_TRIGGER_MIGRATIONS {
        if k == krate && f == file {
            out.push(StatementException {
                krate: k,
                kind,
                object: Some(object),
                reason: "PJ8e contract step: drops one N-1 compatibility trigger or its function",
                adr: "ADR-0112",
            });
        }
    }
    out
}

/// Cross-schema foreign-key targets that rule 8 allows (and only as `(id)`).
const FK_TARGETS: &[(&str, &str)] = &[
    ("identity", "user"),
    ("graph", "entity"),
    ("projects", "project"),
];

/// Functions that run SQL or change session or security state, by exact name.
const BANNED_FUNCTIONS: &[&str] = &[
    "set_config",
    "pg_terminate_backend",
    "pg_cancel_backend",
    "pg_reload_conf",
    "query_to_xml",
    "query_to_xml_and_xmlschema",
    "query_to_xmlschema",
];

/// Prefixes of banned function families.
const BANNED_PREFIXES: &[&str] = &["pg_advisory", "dblink", "lo_", "pg_read_"];

/// Functions whose first argument names a relation.
const RELATION_NAME_FUNCTIONS: &[&str] =
    &["nextval", "setval", "currval", "pg_get_serial_sequence"];

/// `reg*` cast targets whose string literal names a catalog object.
const REG_TYPES: &[&str] = &[
    "regclass",
    "regproc",
    "regprocedure",
    "regoper",
    "regoperator",
    "regtype",
    "regnamespace",
    "regrole",
    "regconfig",
    "regdictionary",
    "regcollation",
];

/// Which schemas a piece of SQL may reference and whether the FK exception applies.
#[derive(Debug, Clone)]
struct Policy {
    allowed: Vec<String>,
    fk_exception: bool,
}

impl Policy {
    fn allows(&self, schema: &str) -> bool {
        self.allowed.iter().any(|a| a == schema)
    }

    fn describe(&self) -> String {
        if let [only] = self.allowed.as_slice() {
            format!("schema {only}")
        } else {
            format!("schemas {}", self.allowed.join(", "))
        }
    }

    fn own_hint(&self) -> String {
        self.allowed
            .first()
            .map_or_else(|| "<schema>".to_string(), Clone::clone)
    }
}

/// Parse `sql`; the result is the JSON tree and the list of `(kind, body)` statements.
pub(crate) fn parse(sql: &str) -> Result<(Value, Vec<(String, Value)>), String> {
    let parsed = pg_query::parse(sql).map_err(|e| e.to_string())?;
    let tree = serde_json::to_value(&parsed.protobuf).map_err(|e| e.to_string())?;
    let mut stmts = Vec::new();
    if let Some(list) = tree.get("stmts").and_then(Value::as_array) {
        for raw in list {
            let node = raw.pointer("/stmt/node").and_then(Value::as_object);
            if let Some((kind, body)) = node.and_then(|n| n.iter().next()) {
                stmts.push((kind.clone(), body.clone()));
            }
        }
    }
    Ok((tree, stmts))
}

/// Which `GRANT`s a migration may contain (KR4 plan D4): the platform `grants.toml` files and
/// whether the crate may grant at all (platform crates may not).
#[derive(Debug, Clone, Copy)]
pub struct GrantPolicy<'a> {
    /// Every platform crate's parsed `grants.toml`.
    pub files: &'a [GrantsFile],
    /// Whether admissible grants are allowed in this crate's migrations.
    pub allow: bool,
}

impl GrantPolicy<'_> {
    /// No grant is allowed at all.
    #[must_use]
    pub const fn none() -> Self {
        GrantPolicy {
            files: &[],
            allow: false,
        }
    }
}

/// Lint one migration file with no grants allowed.
///
/// `own` is the crate's schema. Returns one message per problem (sorted, deduplicated), each
/// saying what to do instead; the caller adds the file prefix.
#[must_use]
pub fn lint_migration(
    sql: &str,
    krate: &str,
    own: &str,
    exceptions: &[StatementException],
) -> Vec<String> {
    lint_migration_with(sql, krate, own, exceptions, &GrantPolicy::none())
}

/// Lint one migration file; `grants` says which `GRANT`s are admissible.
#[must_use]
pub fn lint_migration_with(
    sql: &str,
    krate: &str,
    own: &str,
    exceptions: &[StatementException],
    grants: &GrantPolicy<'_>,
) -> Vec<String> {
    let mut out = BTreeSet::new();
    let no_tx = sql.starts_with(NO_TRANSACTION);
    if sql.match_indices(NO_TRANSACTION).any(|(at, _)| at != 0) {
        out.insert(format!(
            "`{NO_TRANSACTION}` must be at byte 0 of the file (no BOM, no blank line, no text \
             before it) and appear once; sqlx would silently run this file inside a transaction. \
             Move it to the first line"
        ));
    }
    let stmts = match parse(sql) {
        Ok((_, stmts)) => stmts,
        Err(msg) => {
            out.insert(format!("SQL does not parse: {msg}"));
            return out.into_iter().collect();
        }
    };

    let api = exceptions
        .iter()
        .filter(|e| e.krate == krate && e.kind == API_SCHEMA)
        .filter_map(|e| e.object);
    let mut policy = Policy {
        allowed: std::iter::once(own).chain(api).map(str::to_owned).collect(),
        fk_exception: true,
    };
    if krate == PLUGIN_DB {
        policy.allowed = PLUGIN_DB_SCHEMAS.iter().map(|s| (*s).to_string()).collect();
    }
    if no_tx {
        no_transaction_header(sql, &stmts, &mut out);
    } else if let Some(problem) = transactional_header(&stmts) {
        out.insert(problem);
    }

    for (index, (kind, body)) in stmts.iter().enumerate() {
        let set_first = !no_tx && index == 0 && is_timeout_set(kind, body, "lock_timeout");
        let allowed_here = if no_tx {
            kind != "VariableSetStmt"
        } else {
            true
        };
        // Admissible GRANTs (rule 7) may name the platform objects they grant; rule 8 then
        // lets exactly those schemas through for this statement.
        let mut stmt_policy = policy.clone();
        let excepted = exceptions
            .iter()
            .any(|e| e.krate == krate && e.kind == "GRANT/REVOKE");
        // a no-transaction file has no room for grants: the statement allow-list applies
        if kind == "GrantStmt" && grants.allow && !no_tx {
            match grants::check_grant(body, grants.files, own) {
                Ok(items) => stmt_policy.allowed.extend(grants::schemas_of(&items)),
                // An excepted crate may also grant what no grants.toml lists (ADR-0112).
                Err(_) if excepted => {}
                Err(msgs) => out.extend(msgs),
            }
        } else if allowed_here && let Err(msg) = allowed_in_migration(kind, body, krate, exceptions)
        {
            out.insert(msg);
        }
        if set_first {
            continue;
        }
        if let Some(problem) = timeout_problem(kind, body) {
            out.insert(problem);
        }
        if kind == "IndexStmt"
            && body.get("concurrent").and_then(Value::as_bool) == Some(true)
            && body.get("if_not_exists").and_then(Value::as_bool) == Some(true)
        {
            out.insert(
                "IF NOT EXISTS hides an invalid index left by a failed concurrent build; drop IF NOT \
                 EXISTS (a retry after a failure then errors instead of recording the migration \
                 as applied; drop the invalid index and run again)"
                    .to_string(),
            );
        }
        walk_statement(kind, body, &stmt_policy, &mut out);
    }
    out.into_iter().collect()
}

/// Lint one committed `.sqlx` query: only `SELECT`, `INSERT`, `UPDATE`, `DELETE` or `MERGE`,
/// and rule 8 over `allowed` schemas without the FK exception.
#[must_use]
pub fn lint_query(sql: &str, allowed: &[&str]) -> Vec<String> {
    let mut out = BTreeSet::new();
    let stmts = match parse(sql) {
        Ok((_, stmts)) => stmts,
        Err(msg) => {
            out.insert(format!("query does not parse: {msg}"));
            return out.into_iter().collect();
        }
    };
    let policy = Policy {
        allowed: allowed.iter().map(|s| (*s).to_string()).collect(),
        fk_exception: false,
    };
    if stmts.is_empty() {
        out.insert("query is empty".to_string());
    }
    for (kind, body) in &stmts {
        if !matches!(
            kind.as_str(),
            "SelectStmt" | "InsertStmt" | "UpdateStmt" | "DeleteStmt" | "MergeStmt"
        ) {
            out.insert(format!(
                "query must be a SELECT, INSERT, UPDATE, DELETE or MERGE, found {}. Run DDL in a \
                 migration, not through sqlx::query!",
                label(kind, body)
            ));
        }
        walk_statement(kind, body, &policy, &mut out);
    }
    out.into_iter().collect()
}

// ---- headers (rule 6) ----

fn is_timeout_set(kind: &str, body: &Value, name: &str) -> bool {
    kind == "VariableSetStmt" && body.get("name").and_then(Value::as_str) == Some(name)
}

/// The first statement of a transactional file must set `lock_timeout`.
fn transactional_header(stmts: &[(String, Value)]) -> Option<String> {
    const FIX: &str = "The first statement must be `SET lock_timeout = '5s';` (at least 1ms and at most 5s; \
                       only comments may precede it); `cargo xtask new-migration` writes the \
                       template";
    match stmts.first() {
        None => Some(format!("the file contains no statement. {FIX}")),
        Some((kind, body)) if is_timeout_set(kind, body, "lock_timeout") => {
            if lock_timeout_in_bounds(body) {
                None
            } else {
                Some(format!(
                    "the header lock_timeout must be at least 1ms and at most 5s, not 0, a \
                     fraction of a millisecond, DEFAULT, CURRENT, RESET or a longer wait. {FIX}"
                ))
            }
        }
        Some((kind, body)) => Some(format!(
            "the first statement is {}, not SET lock_timeout. {FIX}",
            label(kind, body)
        )),
    }
}

fn variable_kind(body: &Value) -> i64 {
    body.get("kind").and_then(Value::as_i64).unwrap_or(0)
}

/// Is this `SET [LOCAL] lock_timeout = <duration>` with 1 ms <= duration <= 5 s?
///
/// PostgreSQL keeps `lock_timeout` in whole milliseconds and rounds a fraction to the nearest
/// (half to even), so anything below 1 ms as written may become 0, which disables the timeout.
fn lock_timeout_in_bounds(body: &Value) -> bool {
    if variable_kind(body) != VariableSetKind::VarSetValue as i64 {
        return false;
    }
    let args = body
        .get("args")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let [arg] = args else {
        return false;
    };
    let val = arg.pointer("/node/AConst/val");
    let text = if let Some(s) = val
        .and_then(|v| v.pointer("/Sval/sval"))
        .and_then(Value::as_str)
    {
        s.to_string()
    } else if let Some(v) = val.and_then(|v| v.get("Ival")) {
        v.get("ival")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .to_string()
    } else if let Some(f) = val
        .and_then(|v| v.pointer("/Fval/fval"))
        .and_then(Value::as_str)
    {
        f.to_string()
    } else {
        return false;
    };
    duration_ms(&text).is_some_and(|ms| (MIN_LOCK_TIMEOUT_MS..=MAX_LOCK_TIMEOUT_MS).contains(&ms))
}

/// The shortest `lock_timeout` a migration may set: PostgreSQL's unit is 1 ms.
const MIN_LOCK_TIMEOUT_MS: f64 = 1.0;

/// The longest `lock_timeout` a migration may set (ADR-0003: `SET lock_timeout = '5s'`).
const MAX_LOCK_TIMEOUT_MS: f64 = 5000.0;

/// A PostgreSQL time setting (`5s`, `'500'`, `1min`, ...) in milliseconds; a bare number is
/// milliseconds.
fn duration_ms(text: &str) -> Option<f64> {
    let text = text.trim();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f64 = number.parse().ok()?;
    let factor = match unit.trim() {
        "" | "ms" => 1.0,
        "us" => 0.001,
        "s" => 1000.0,
        "min" => 60_000.0,
        "h" => 3_600_000.0,
        "d" => 86_400_000.0,
        _ => return None,
    };
    Some(number * factor)
}

/// A statement after the header that turns `lock_timeout` off again.
fn timeout_problem(kind: &str, body: &Value) -> Option<String> {
    if kind != "VariableSetStmt" {
        return None;
    }
    if variable_kind(body) == VariableSetKind::VarResetAll as i64 {
        return Some(
            "RESET ALL resets lock_timeout; remove it (the header's lock_timeout must stay in \
             force)"
                .to_string(),
        );
    }
    if body.get("name").and_then(Value::as_str) == Some("lock_timeout")
        && !lock_timeout_in_bounds(body)
    {
        return Some(
            "lock_timeout must stay at least 1ms and at most 5s: SET to 0, below 1ms, DEFAULT, CURRENT \
             or a longer wait, and RESET lock_timeout, would let later statements wait for locks \
             too long; remove it"
                .to_string(),
        );
    }
    None
}

fn no_transaction_header(sql: &str, stmts: &[(String, Value)], out: &mut BTreeSet<String>) {
    for line in [SQUAWK_ASSUME_LINE, SQUAWK_IGNORE_LINE] {
        if !sql.lines().any(|l| l.trim_end() == line) {
            out.insert(format!(
                "a no-transaction file needs the comment line `{line}` after `{NO_TRANSACTION}`"
            ));
        }
    }
    if stmts.len() != 1 {
        out.insert(format!(
            "a no-transaction file must contain exactly one statement, found {}. Put each \
             statement in its own migration",
            stmts.len()
        ));
    }
    if stmts.iter().any(|(kind, _)| kind == "VariableSetStmt") {
        out.insert(
            "a no-transaction file must not contain SET (it would turn the file into one \
             implicit transaction, and CREATE INDEX CONCURRENTLY fails in a transaction); the \
             session lock_timeout comes from run_all"
                .to_string(),
        );
    }
}

// ---- statement kinds (rule 7) ----

/// A statement label for messages: `CREATE TYPE ... AS ENUM`, `GRANT/REVOKE`, ...
fn label(kind: &str, body: &Value) -> String {
    if kind == "VariableSetStmt"
        && let Some(name @ ("lock_timeout" | "statement_timeout")) =
            body.get("name").and_then(Value::as_str)
    {
        return format!("SET {name}");
    }
    match known_forbidden(kind, body) {
        Some((label, _)) => label.to_string(),
        None => match kind {
            "CreateStmt" => "CREATE TABLE".to_string(),
            "IndexStmt" => "CREATE INDEX".to_string(),
            "ViewStmt" => "CREATE VIEW".to_string(),
            "CreateSeqStmt" => "CREATE SEQUENCE".to_string(),
            "CompositeTypeStmt" => "CREATE TYPE".to_string(),
            "CommentStmt" => "COMMENT ON".to_string(),
            "RefreshMatViewStmt" => "REFRESH MATERIALIZED VIEW".to_string(),
            "AlterTableStmt" => "ALTER TABLE".to_string(),
            "InsertStmt" => "INSERT".to_string(),
            "UpdateStmt" => "UPDATE".to_string(),
            "DeleteStmt" => "DELETE".to_string(),
            "SelectStmt" => "SELECT".to_string(),
            "DropStmt" => "DROP".to_string(),
            "RenameStmt" => "ALTER ... RENAME".to_string(),
            _ => camel_to_words(kind.strip_suffix("Stmt").unwrap_or(kind)),
        },
    }
}

/// `CreateTableAs` -> `CREATE TABLE AS`.
fn camel_to_words(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if i > 0 && c.is_uppercase() {
            out.push(' ');
        }
        out.extend(c.to_uppercase());
    }
    out
}

fn object_type(body: &Value, field: &str) -> i32 {
    body.get(field)
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0)
}

fn is(v: i32, t: ObjectType) -> bool {
    v == t as i32
}

/// Forbidden statement kinds with a label and what to do instead. `None` for allowed and for
/// unknown kinds (the caller handles those).
fn known_forbidden(kind: &str, body: &Value) -> Option<(&'static str, &'static str)> {
    Some(match kind {
        "CreateEnumStmt" => (
            "CREATE TYPE ... AS ENUM",
            "ADR-0003 requires text + CHECK instead of enum types",
        ),
        "AlterEnumStmt" => (
            "ALTER TYPE ... ADD VALUE",
            "ADR-0003 requires text + CHECK instead of enum types; change the CHECK constraint",
        ),
        "CreateSchemaStmt" => (
            "CREATE SCHEMA",
            "run_all creates the crate's schema; do not create schemas in migrations",
        ),
        "CreateRoleStmt" | "AlterRoleStmt" | "AlterRoleSetStmt" | "DropRoleStmt"
        | "GrantRoleStmt" | "ReassignOwnedStmt" | "DropOwnedStmt" => (
            "role or membership statement",
            "run_all creates roles and memberships (ADR-0003)",
        ),
        "GrantStmt" => (
            "GRANT/REVOKE",
            "default privileges give the schema role its DML; the only grants allowed are the \
             ones a platform grants.toml lists, to the crate's own role (generate them with \
             `cargo xtask new-grants`)",
        ),
        "CreateExtensionStmt" | "AlterExtensionStmt" | "AlterExtensionContentsStmt" => (
            "extension statement",
            "extensions are installed by the platform, not by a module migration",
        ),
        "AlterDefaultPrivilegesStmt" => (
            "ALTER DEFAULT PRIVILEGES",
            "run_all sets default privileges (ADR-0003)",
        ),
        "AlterOwnerStmt" => ("OWNER TO", "harness_migrator owns every object; remove it"),
        "AlterObjectSchemaStmt" => (
            "SET SCHEMA",
            "objects stay in the crate's schema; create them there directly",
        ),
        "DoStmt" => (
            "DO",
            "the lint cannot see inside the block; write plain statements",
        ),
        "CreateFunctionStmt" => (
            "CREATE FUNCTION/PROCEDURE",
            "the lint cannot see function bodies; keep logic in Rust",
        ),
        "CreateTrigStmt" => (
            "CREATE TRIGGER",
            "triggers hide writes from the lint; keep logic in Rust",
        ),
        "CopyStmt" => ("COPY", "use INSERT for seed data"),
        "DefineStmt" if is(object_type(body, "kind"), ObjectType::ObjectTsconfiguration) => (
            "CREATE TEXT SEARCH CONFIGURATION",
            "only wrapt-search may create text search configurations (ADR-0011)",
        ),
        "AlterTsconfigurationStmt" => (
            "ALTER TEXT SEARCH CONFIGURATION",
            "only wrapt-search may alter text search configurations (ADR-0011)",
        ),
        "TransactionStmt" => (
            "transaction control",
            "sqlx already wraps each file in a transaction; remove BEGIN/COMMIT",
        ),
        "VariableSetStmt" => match body.get("name").and_then(Value::as_str) {
            Some("lock_timeout" | "statement_timeout") => return None,
            Some("role") => ("SET ROLE", "migrations run as harness_migrator; remove it"),
            Some("search_path") => (
                "SET search_path",
                "qualify every object with the crate's schema instead",
            ),
            Some("session_authorization") => (
                "SET SESSION AUTHORIZATION",
                "migrations run as harness_migrator; remove it",
            ),
            _ => (
                "SET of a setting other than lock_timeout and statement_timeout",
                "only the two timeouts may be set",
            ),
        },
        "AlterTableStmt" => {
            let objtype = object_type(body, "objtype");
            if !(is(objtype, ObjectType::ObjectTable)
                || is(objtype, ObjectType::ObjectIndex)
                || is(objtype, ObjectType::ObjectSequence)
                || is(objtype, ObjectType::ObjectView)
                || is(objtype, ObjectType::ObjectMatview)
                || is(objtype, ObjectType::ObjectType))
            {
                return Some((
                    "ALTER of an object kind migrations do not manage",
                    "only tables, indexes, sequences, views, materialized views and composite \
                     types",
                ));
            }
            let subtypes = body
                .get("cmds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|c| c.pointer("/node/AlterTableCmd/subtype"))
                .filter_map(Value::as_i64);
            for subtype in subtypes {
                if subtype == AlterTableType::AtChangeOwner as i64 {
                    return Some(("OWNER TO", "harness_migrator owns every object; remove it"));
                }
                let triggers = [
                    AlterTableType::AtEnableTrig,
                    AlterTableType::AtEnableAlwaysTrig,
                    AlterTableType::AtEnableReplicaTrig,
                    AlterTableType::AtDisableTrig,
                    AlterTableType::AtEnableTrigAll,
                    AlterTableType::AtDisableTrigAll,
                    AlterTableType::AtEnableTrigUser,
                    AlterTableType::AtDisableTrigUser,
                ];
                if triggers.iter().any(|t| *t as i64 == subtype) {
                    return Some((
                        "ENABLE/DISABLE TRIGGER",
                        "triggers hide writes from the lint; keep logic in Rust",
                    ));
                }
            }
            return None;
        }
        "DropStmt" => {
            let t = object_type(body, "remove_type");
            let managed = [
                ObjectType::ObjectTable,
                ObjectType::ObjectIndex,
                ObjectType::ObjectSequence,
                ObjectType::ObjectView,
                ObjectType::ObjectMatview,
                ObjectType::ObjectType,
                ObjectType::ObjectDomain,
            ];
            if managed.iter().any(|m| is(t, *m)) {
                return None;
            }
            let hint = "only tables, indexes, sequences, views, materialized views, composite \
                        and domain types are dropped in migrations";
            if is(t, ObjectType::ObjectSchema) {
                ("DROP SCHEMA", hint)
            } else if is(t, ObjectType::ObjectFunction)
                || is(t, ObjectType::ObjectProcedure)
                || is(t, ObjectType::ObjectRoutine)
            {
                ("DROP FUNCTION/PROCEDURE", hint)
            } else if is(t, ObjectType::ObjectTrigger) {
                ("DROP TRIGGER", hint)
            } else if is(t, ObjectType::ObjectExtension) {
                ("DROP EXTENSION", hint)
            } else {
                ("DROP of an object kind migrations do not manage", hint)
            }
        }
        "RenameStmt" => {
            let t = object_type(body, "rename_type");
            let managed = [
                ObjectType::ObjectTable,
                ObjectType::ObjectColumn,
                ObjectType::ObjectIndex,
                ObjectType::ObjectSequence,
                ObjectType::ObjectView,
                ObjectType::ObjectMatview,
                ObjectType::ObjectTabconstraint,
                ObjectType::ObjectType,
                ObjectType::ObjectDomain,
                ObjectType::ObjectAttribute,
                ObjectType::ObjectDomconstraint,
            ];
            if managed.iter().any(|m| is(t, *m)) {
                return None;
            }
            (
                "RENAME of an object kind migrations do not manage",
                "schemas, roles, functions and triggers are not renamed in migrations",
            )
        }
        "CommentStmt" => {
            let t = object_type(body, "objtype");
            let managed = [
                ObjectType::ObjectTable,
                ObjectType::ObjectColumn,
                ObjectType::ObjectIndex,
                ObjectType::ObjectSequence,
                ObjectType::ObjectView,
                ObjectType::ObjectMatview,
                ObjectType::ObjectTabconstraint,
                ObjectType::ObjectType,
                ObjectType::ObjectDomain,
            ];
            if managed.iter().any(|m| is(t, *m)) {
                return None;
            }
            (
                "COMMENT ON an object kind migrations do not manage",
                "comment only tables, columns, indexes, sequences, views, constraints and types",
            )
        }
        "CreateStmt" | "IndexStmt" | "CreateSeqStmt" | "AlterSeqStmt" | "ViewStmt"
        | "CreateTableAsStmt" | "CompositeTypeStmt" | "CreateDomainStmt" | "AlterDomainStmt"
        | "InsertStmt" | "UpdateStmt" | "DeleteStmt" | "SelectStmt" | "RefreshMatViewStmt" => {
            return None;
        }
        _ => (
            "a statement kind migrations do not use",
            "see the statement list in ADR-0003 and the exception table in xtask/src/sql_lint.rs",
        ),
    })
}

/// The name a `CREATE FUNCTION` (last segment) or `CREATE TRIGGER` gives its object.
fn object_name(kind: &str, body: &Value) -> Option<String> {
    match kind {
        "CreateFunctionStmt" => body
            .get("funcname")?
            .as_array()?
            .last()?
            .pointer("/node/String/sval")?
            .as_str()
            .map(str::to_owned),
        "CreateTrigStmt" => body.get("trigname")?.as_str().map(str::to_owned),
        // `DROP TRIGGER t ON tbl` and `DROP FUNCTION f()`: exactly one object, else no name (so
        // a name-scoped exception never covers a multi-object drop).
        "DropStmt" => {
            let objects = body.get("objects")?.as_array()?;
            let [only] = objects.as_slice() else {
                return None;
            };
            // a trigger is `[schema, table, name]`, a function `[schema, name]`: the last
            // segment is the object's own name
            drop_object_parts(only).last().cloned()
        }
        _ => None,
    }
}

/// The name segments of one `DROP` object: a plain list, or the `objname` of a function.
fn drop_object_parts(obj: &Value) -> Vec<String> {
    match obj.pointer("/node/ObjectWithArgs/objname") {
        Some(names) => names_of(names),
        None => names_of(obj),
    }
}

fn allowed_in_migration(
    kind: &str,
    body: &Value,
    krate: &str,
    exceptions: &[StatementException],
) -> Result<(), String> {
    let Some((label, hint)) = known_forbidden(kind, body) else {
        return Ok(());
    };
    if exceptions.iter().any(|e| {
        e.krate == krate
            && e.kind == label
            && e.object
                .is_none_or(|name| object_name(kind, body).as_deref() == Some(name))
    }) {
        return Ok(());
    }
    let label = if label.starts_with("a statement kind") {
        format!("{kind} ({label})")
    } else {
        label.to_string()
    };
    Err(format!("{label} is not allowed in migrations: {hint}"))
}

// ---- schema ownership (rule 8) ----

fn walk_statement(kind: &str, body: &Value, policy: &Policy, out: &mut BTreeSet<String>) {
    // Statements are `Node`s: wrap the body again so statement-level rules see their kind.
    let mut wrapper = serde_json::Map::new();
    wrapper.insert(kind.to_string(), body.clone());
    let tree = Value::Object(wrapper);
    let mut walker = Walker {
        policy,
        scopes: Vec::new(),
        out,
    };
    walker.walk(&tree);
}

/// The CTE names a `WithClause` defines, in declaration order.
fn cte_names(with_clause: &Value) -> Vec<String> {
    with_clause
        .get("ctes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.pointer("/node/CommonTableExpr/ctename"))
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect()
}

struct Walker<'a> {
    policy: &'a Policy,
    /// Lexical CTE scopes: one per statement node that owns a `WITH` clause.
    scopes: Vec<BTreeSet<String>>,
    out: &'a mut BTreeSet<String>,
}

/// Strings of a `names`-style field: a list of `{"node": {"String": {"sval": ..}}}`, or a
/// `List` node wrapping one.
fn names_of(v: &Value) -> Vec<String> {
    let items = v
        .pointer("/node/List/items")
        .or_else(|| v.pointer("/List/items"))
        .unwrap_or(v);
    items
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.pointer("/node/String/sval").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect()
}

/// Split `a."b.c"` into `["a", "b.c"]` the way a relation name literal is read.
fn split_qualified(lit: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in lit.chars() {
        match c {
            '"' => quoted = !quoted,
            '.' if !quoted => parts.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    parts.push(cur);
    parts
}

/// Strip a chain of `TypeCast`s: the innermost node, and whether any cast on the way targets
/// a `reg*` type (the cast rule validates those).
fn unwrap_casts(node: &Value) -> (Option<&Value>, bool) {
    let mut cur = node;
    let mut through_reg = false;
    while let Some(tc) = cur.pointer("/node/TypeCast") {
        let target = tc
            .pointer("/type_name/names")
            .map(names_of)
            .and_then(|p| p.last().cloned());
        through_reg |= target.is_some_and(|t| REG_TYPES.contains(&t.as_str()));
        match tc.get("arg") {
            Some(inner) => cur = inner,
            None => return (None, through_reg),
        }
    }
    (Some(cur), through_reg)
}

fn const_string(node: &Value) -> Option<&str> {
    node.pointer("/node/AConst/val/Sval/sval")
        .and_then(Value::as_str)
}

impl Walker<'_> {
    fn error(&mut self, msg: String) {
        self.out.insert(msg);
    }

    fn walk(&mut self, v: &Value) {
        let Some(with) = v.get("with_clause").filter(|w| !w.is_null()) else {
            self.walk_node(v, false);
            return;
        };
        // PostgreSQL scoping: a RECURSIVE definition sees its whole list (itself included); a
        // plain one sees only the CTEs declared before it. The statement body sees them all.
        let names: Vec<String> = cte_names(with);
        let recursive = with
            .get("recursive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let defs = with
            .get("ctes")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        for (i, def) in defs.iter().enumerate() {
            let visible = if recursive {
                names.len()
            } else {
                i.min(names.len())
            };
            self.scopes.push(names[..visible].iter().cloned().collect());
            self.walk(def);
            self.scopes.pop();
        }
        self.scopes.push(names.into_iter().collect());
        self.walk_node(v, true);
        self.scopes.pop();
    }

    fn walk_node(&mut self, v: &Value, skip_with: bool) {
        match v {
            Value::Object(map) => {
                // Message fields embedded in another message are bare objects, while `Node`
                // fields wrap them in `{"node": {"Kind": ..}}`, so recognise them by shape.
                let has = |k: &str| map.contains_key(k);
                if has("relname") && has("schemaname") {
                    self.range_var(v);
                } else if has("names") && has("type_oid") {
                    self.type_name(v);
                } else if has("funcname") && has("agg_order") {
                    self.func_call(v);
                } else if map.len() == 3 && has("arg") && has("type_name") && has("location") {
                    self.type_cast(v);
                } else if has("defname") {
                    self.def_elem(v);
                } else if has("contype") {
                    self.constraint(v);
                    return;
                }
                for (k, child) in map {
                    if skip_with && k == "with_clause" {
                        continue;
                    }
                    match k.as_str() {
                        // DML targets are real tables, never CTE references.
                        "InsertStmt" | "UpdateStmt" | "DeleteStmt" | "MergeStmt" => {
                            if let Some(target) = child.get("relation").filter(|r| !r.is_null()) {
                                self.range_var_target(target);
                            }
                        }
                        "CommentStmt" => self.name_list_stmt("COMMENT ON", child, "objtype"),
                        "DropStmt" => self.name_list_stmt("DROP", child, "remove_type"),
                        "RenameStmt" => self.rename(child),
                        "AlterObjectSchemaStmt" => self.set_schema(child),
                        "CreateDomainStmt" => self.domain_name(child, "domainname"),
                        "AlterDomainStmt" => self.domain_name(child, "type_name"),
                        "DefineStmt" => self.define(child),
                        "AlterTsconfigurationStmt" => self.alter_ts_configuration(child),
                        _ => {}
                    }
                    self.walk(child);
                }
            }
            Value::Array(items) => items.iter().for_each(|i| self.walk(i)),
            _ => {}
        }
    }

    fn range_var(&mut self, rv: &Value) {
        self.check_range_var(rv, true);
    }

    /// A target that is never a CTE (DML target): must be qualified with an allowed schema.
    fn range_var_target(&mut self, rv: &Value) {
        self.check_range_var(rv, false);
    }

    fn check_range_var(&mut self, rv: &Value, cte_allowed: bool) {
        let schema = rv.get("schemaname").and_then(Value::as_str).unwrap_or("");
        let rel = rv.get("relname").and_then(Value::as_str).unwrap_or("");
        if schema.is_empty() {
            if !(cte_allowed && self.scopes.iter().any(|s| s.contains(rel))) {
                self.error(format!(
                    "unqualified relation {rel}: qualify it as {}.{rel} (an unqualified name \
                     would land in public)",
                    self.policy.own_hint()
                ));
            }
        } else if !self.policy.allows(schema) {
            self.error(format!(
                "reference to {schema}.{rel} crosses schemas: this crate may use only {}",
                self.policy.describe()
            ));
        }
    }

    /// A name list `[schema, name]` (or longer): the part `depth` from the end is the schema.
    fn qualified(&mut self, what: &str, parts: &[String], depth: usize, allow_catalog: bool) {
        if parts.len() < depth {
            self.error(format!(
                "unqualified {what} {}: qualify it as {}.{}",
                parts.join("."),
                self.policy.own_hint(),
                parts.join(".")
            ));
            return;
        }
        let schema = &parts[parts.len() - depth];
        if !(self.policy.allows(schema) || allow_catalog && schema == "pg_catalog") {
            self.error(format!(
                "{what} {} crosses schemas: this crate may use only {}",
                parts.join("."),
                self.policy.describe()
            ));
        }
    }

    fn type_name(&mut self, tn: &Value) {
        let parts = tn.get("names").map(names_of).unwrap_or_default();
        // One part is a built-in (or a pseudo-type spelled by the parser); qualified ones
        // must be in an allowed schema or pg_catalog.
        if parts.len() >= 2 {
            self.qualified("type", &parts, 2, true);
        }
    }

    fn func_call(&mut self, fc: &Value) {
        let parts = fc.get("funcname").map(names_of).unwrap_or_default();
        let Some(name) = parts.last().map(|n| n.to_lowercase()) else {
            return;
        };
        if parts.len() >= 2 {
            self.qualified("function", &parts, 2, true);
        }
        let banned = BANNED_FUNCTIONS.contains(&name.as_str())
            || BANNED_PREFIXES.iter().any(|p| name.starts_with(p))
            || name.contains("_to_xml");
        if banned {
            self.error(format!(
                "function {name}() runs SQL or changes session or security state and is not \
                 allowed here"
            ));
        }
        if RELATION_NAME_FUNCTIONS.contains(&name.as_str()) {
            let first = fc
                .get("args")
                .and_then(Value::as_array)
                .and_then(|a| a.first());
            let (inner, through_reg) = first.map_or((None, false), unwrap_casts);
            match inner {
                // A literal cast to a reg* type is checked by the cast rule.
                Some(arg) if const_string(arg).is_some() && through_reg => {}
                Some(arg) if const_string(arg).is_some() => {
                    let lit = const_string(arg).unwrap_or_default().to_string();
                    self.relation_literal(&format!("{name}()"), &lit, false);
                }
                _ => self.error(format!(
                    "{name}() must take a string literal naming a relation in {} (the lint \
                     cannot check a computed name)",
                    self.policy.describe()
                )),
            }
        }
    }

    fn relation_literal(&mut self, what: &str, lit: &str, allow_catalog: bool) {
        let parts = split_qualified(lit);
        if parts.len() < 2 {
            self.error(format!(
                "{what} names '{lit}' without a schema: write '{}.{lit}'",
                self.policy.own_hint()
            ));
            return;
        }
        let schema = &parts[parts.len() - 2];
        if !(self.policy.allows(schema) || allow_catalog && schema == "pg_catalog") {
            self.error(format!(
                "{what} names '{lit}' in schema {schema}: this crate may use only {}",
                self.policy.describe()
            ));
        }
    }

    fn type_cast(&mut self, tc: &Value) {
        let parts = tc
            .pointer("/type_name/names")
            .map(names_of)
            .unwrap_or_default();
        let Some(target) = parts.last() else {
            return;
        };
        if !REG_TYPES.contains(&target.as_str()) {
            return;
        }
        let what = format!("cast to {target}");
        if target == "regrole" {
            self.error(format!(
                "{what} names a role, which migrations and queries must not use"
            ));
            return;
        }
        match tc
            .get("arg")
            .and_then(|a| unwrap_casts(a).0)
            .and_then(const_string)
        {
            Some(lit) => {
                if target == "regnamespace" {
                    if !self.policy.allows(lit) {
                        self.error(format!(
                            "{what} names schema {lit}: this crate may use only {}",
                            self.policy.describe()
                        ));
                    }
                } else {
                    self.relation_literal(&what, lit, target != "regclass");
                }
            }
            None => self.error(format!(
                "{what} must take a string literal in {} (the lint cannot check a computed \
                 name)",
                self.policy.describe()
            )),
        }
    }

    fn def_elem(&mut self, de: &Value) {
        if de.get("defname").and_then(Value::as_str) != Some("owned_by") {
            return;
        }
        let parts = de.get("arg").map(names_of).unwrap_or_default();
        if parts.len() == 1 && parts[0].eq_ignore_ascii_case("none") {
            return;
        }
        self.qualified("OWNED BY target", &parts, 3, false);
    }

    /// The names of an object statement: `object`, each of `objects`, as a name list or a
    /// `TypeName`.
    fn object_names(stmt: &Value) -> Vec<Vec<String>> {
        let mut objects: Vec<&Value> = stmt
            .get("objects")
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        if let Some(obj) = stmt.get("object").filter(|o| !o.is_null()) {
            objects.push(obj);
        }
        objects
            .into_iter()
            .map(|obj| match obj.pointer("/node/TypeName/names") {
                Some(names) => names_of(names),
                None => names_of(obj),
            })
            .collect()
    }

    /// Check the object names of a statement against the own schema. `depth` is the position
    /// of the schema from the end of the name list. A statement without any name is itself a
    /// violation: default-deny, nothing may pass unchecked.
    fn check_object_names(&mut self, what: &str, stmt: &Value, depth: usize, catalog: bool) {
        let all = Self::object_names(stmt);
        if all.iter().all(Vec::is_empty) {
            self.error(format!(
                "{what}: the lint found no object name to check against schema {}",
                self.policy.own_hint()
            ));
        }
        for parts in all.into_iter().filter(|p| !p.is_empty()) {
            self.qualified(what, &parts, depth, catalog);
        }
    }

    /// A statement whose target is the `relation` `RangeVar` (checked by the generic walk);
    /// it must be there.
    fn require_relation(&mut self, verb: &str, kind: ObjectType, stmt: &Value) {
        if stmt.get("relation").is_none_or(Value::is_null) {
            self.error(format!(
                "{verb} {kind:?}: the lint found no relation to check against schema {}",
                self.policy.own_hint()
            ));
        }
    }

    /// `CREATE TEXT SEARCH CONFIGURATION`: the name must be in the own schema and the only option
    /// is `COPY = <config>` from `pg_catalog` or an unqualified name. Other `DefineStmt` kinds
    /// are refused by the statement-kind rule.
    fn define(&mut self, stmt: &Value) {
        if !is(object_type(stmt, "kind"), ObjectType::ObjectTsconfiguration) {
            return;
        }
        let name = stmt.get("defnames").map(names_of).unwrap_or_default();
        self.qualified("text search configuration", &name, 2, false);
        let options = stmt
            .get("definition")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let mut copies = 0;
        for option in options {
            let def = option.pointer("/node/DefElem");
            let defname = def.and_then(|d| d.get("defname")).and_then(Value::as_str);
            if defname == Some("copy") {
                copies += 1;
                let parts = def
                    .and_then(|d| d.pointer("/arg/node/TypeName/names"))
                    .map(names_of)
                    .unwrap_or_default();
                self.catalog_or_unqualified("COPY source", &parts);
            } else {
                self.error(format!(
                    "CREATE TEXT SEARCH CONFIGURATION option {} is not allowed: only \
                     COPY = <configuration> is supported",
                    defname.unwrap_or("?")
                ));
            }
        }
        if copies != 1 {
            self.error(
                "CREATE TEXT SEARCH CONFIGURATION needs exactly one COPY = <configuration> option"
                    .to_string(),
            );
        }
    }

    /// `ALTER TEXT SEARCH CONFIGURATION`: the name must be in the own schema, the dictionaries
    /// `pg_catalog.*` or unqualified (the extension's `unaccent`).
    fn alter_ts_configuration(&mut self, stmt: &Value) {
        let name = stmt.get("cfgname").map(names_of).unwrap_or_default();
        self.qualified("text search configuration", &name, 2, false);
        for dict in stmt
            .get("dicts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            self.catalog_or_unqualified("text search dictionary", &names_of(dict));
        }
    }

    /// A name that is `pg_catalog.<x>` or unqualified, nothing else.
    fn catalog_or_unqualified(&mut self, what: &str, parts: &[String]) {
        match parts {
            [_] => {}
            [schema, _] if schema == "pg_catalog" => {}
            _ => self.error(format!(
                "{what} {} must be unqualified or in pg_catalog (it crosses schemas)",
                parts.join(".")
            )),
        }
    }

    /// `COMMENT ON` and `DROP`: objects carried as name lists or type names. Every object
    /// kind is either handled here or a violation.
    fn name_list_stmt(&mut self, verb: &str, stmt: &Value, type_field: &str) {
        let raw = object_type(stmt, type_field);
        let Ok(t) = ObjectType::try_from(raw) else {
            self.error(format!(
                "{verb} an unknown object kind ({raw}) is not allowed"
            ));
            return;
        };
        match t {
            ObjectType::ObjectColumn | ObjectType::ObjectTabconstraint => {
                self.check_object_names("object", stmt, 3, true);
            }
            ObjectType::ObjectTable
            | ObjectType::ObjectIndex
            | ObjectType::ObjectSequence
            | ObjectType::ObjectView
            | ObjectType::ObjectMatview => self.check_object_names("object", stmt, 2, true),
            ObjectType::ObjectType | ObjectType::ObjectDomain => {
                self.check_object_names("type", stmt, 2, true);
            }
            // `DROP TRIGGER name ON schema.table` names `[schema, table, name]`: the table is
            // checked; the statement-kind rule decides which triggers may be dropped.
            ObjectType::ObjectTrigger if verb == "DROP" => {
                self.check_object_names("trigger", stmt, 3, true);
            }
            ObjectType::ObjectFunction if verb == "DROP" => {
                let objects = stmt
                    .get("objects")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice);
                if objects.is_empty() {
                    self.error(format!(
                        "function: the lint found no object name to check against schema {}",
                        self.policy.own_hint()
                    ));
                }
                for obj in objects {
                    let parts = drop_object_parts(obj);
                    self.qualified("function", &parts, 2, false);
                }
            }
            other => self.error(format!(
                "{verb} {other:?} is not checked by the schema-ownership rule and is not \
                 allowed"
            )),
        }
    }

    /// `ALTER ... RENAME`: relation kinds carry a `relation`, types and domains a name list.
    /// Every `rename_type` is either handled here or a violation.
    fn rename(&mut self, stmt: &Value) {
        let raw = object_type(stmt, "rename_type");
        let Ok(t) = ObjectType::try_from(raw) else {
            self.error(format!(
                "RENAME of an unknown object kind ({raw}) is not allowed"
            ));
            return;
        };
        match t {
            ObjectType::ObjectTable
            | ObjectType::ObjectColumn
            | ObjectType::ObjectIndex
            | ObjectType::ObjectSequence
            | ObjectType::ObjectView
            | ObjectType::ObjectMatview
            | ObjectType::ObjectTabconstraint
            | ObjectType::ObjectAttribute => self.require_relation("RENAME", t, stmt),
            ObjectType::ObjectType | ObjectType::ObjectDomain => {
                self.check_object_names("type", stmt, 2, false);
            }
            ObjectType::ObjectDomconstraint => self.check_object_names("domain", stmt, 2, false),
            other => self.error(format!(
                "RENAME of {other:?} is not checked by the schema-ownership rule and is not \
                 allowed"
            )),
        }
    }

    /// `ALTER ... SET SCHEMA` (only reachable through the exception table): the object and
    /// the new schema must both be the own schema.
    fn set_schema(&mut self, stmt: &Value) {
        let raw = object_type(stmt, "object_type");
        let Ok(t) = ObjectType::try_from(raw) else {
            self.error(format!(
                "SET SCHEMA of an unknown object kind ({raw}) is not allowed"
            ));
            return;
        };
        match t {
            ObjectType::ObjectTable
            | ObjectType::ObjectIndex
            | ObjectType::ObjectSequence
            | ObjectType::ObjectView
            | ObjectType::ObjectMatview => self.require_relation("SET SCHEMA", t, stmt),
            ObjectType::ObjectType | ObjectType::ObjectDomain => {
                self.check_object_names("type", stmt, 2, false);
            }
            other => self.error(format!(
                "SET SCHEMA of {other:?} is not checked by the schema-ownership rule and is not \
                 allowed"
            )),
        }
        let new = stmt.get("newschema").and_then(Value::as_str).unwrap_or("");
        if !self.policy.allows(new) {
            self.error(format!(
                "SET SCHEMA {new} crosses schemas: this crate may use only {}",
                self.policy.describe()
            ));
        }
    }

    fn domain_name(&mut self, stmt: &Value, field: &str) {
        let parts = stmt.get(field).map(names_of).unwrap_or_default();
        self.qualified("domain", &parts, 2, false);
    }

    /// Foreign keys may reference `identity."user"(id)` and `graph.entity(id)` and nothing
    /// outside the own schema otherwise; the exception applies only to this field.
    fn constraint(&mut self, c: &Value) {
        let foreign =
            c.get("contype").and_then(Value::as_i64) == Some(ConstrType::ConstrForeign as i64);
        if let Some(map) = c.as_object() {
            for (k, child) in map {
                if k != "pktable" {
                    self.walk(child);
                }
            }
        }
        let Some(pk) = c.get("pktable").filter(|p| !p.is_null()) else {
            return;
        };
        if !foreign {
            self.range_var(pk);
            return;
        }
        let schema = pk.get("schemaname").and_then(Value::as_str).unwrap_or("");
        let rel = pk.get("relname").and_then(Value::as_str).unwrap_or("");
        if self.policy.fk_exception && FK_TARGETS.contains(&(schema, rel)) {
            let attrs = c.get("pk_attrs").map(names_of).unwrap_or_default();
            if attrs != ["id"] {
                let quoted = if rel == "user" { "\"user\"" } else { rel };
                self.error(format!(
                    "foreign key to {schema}.{rel} must reference exactly (id): write \
                     REFERENCES {schema}.{quoted} (id)"
                ));
            }
        } else if !schema.is_empty() && !self.policy.allows(schema) {
            self.error(format!(
                "foreign key to {schema}.{rel} crosses schemas: only identity.\"user\"(id) and \
                 graph.entity(id) may be referenced across schemas; store the id without a \
                 foreign key and resolve it through the owning crate's -api"
            ));
        } else {
            self.range_var(pk);
        }
    }
}

#[cfg(test)]
mod literal_exception_tests {
    use super::LITERAL_SQL_EXCEPTIONS;

    #[test]
    fn every_literal_sql_exception_names_a_reason_and_an_adr() {
        for e in LITERAL_SQL_EXCEPTIONS {
            assert!(!e.reason.is_empty() && e.adr.starts_with("ADR-"));
            assert!(!e.schemas.is_empty() && e.file.ends_with(".rs"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    const HEADER: &str = "SET lock_timeout = '5s';\n";

    fn lint(sql: &str) -> Vec<String> {
        lint_migration(sql, "wrapt-tasks", "tasks", &[])
    }

    fn lint_body(body: &str) -> Vec<String> {
        lint(&format!("{HEADER}{body}"))
    }

    fn one(sql: &str) -> String {
        let v = lint(sql);
        assert_eq!(v.len(), 1, "{sql:?} -> {v:?}");
        v[0].clone()
    }

    #[test]
    fn a_valid_transactional_migration_passes() {
        let sql = "-- create\nSET lock_timeout = '5s';\nSET statement_timeout = '60s';\n\n\
                   CREATE TABLE tasks.task (id uuid PRIMARY KEY, n int DEFAULT 1,\n\
                   owner_id uuid REFERENCES identity.\"user\" (id),\n\
                   e uuid REFERENCES graph.entity (id));\n\
                   CREATE INDEX task_n_idx ON tasks.task (n);\n\
                   COMMENT ON COLUMN tasks.task.n IS 'count';\n\
                   WITH c AS (SELECT 1 AS x) INSERT INTO tasks.task (id, n) SELECT gen_random_uuid(), x FROM c;";
        assert_eq!(lint(sql), Vec::<String>::new());
    }

    #[test]
    fn set_local_lock_timeout_is_accepted() {
        assert_eq!(
            lint("SET LOCAL lock_timeout = '5s';\nCREATE TABLE tasks.t (id int);"),
            Vec::<String>::new()
        );
    }

    #[rstest]
    #[case("CREATE TABLE tasks.t (id int);", "the first statement is CREATE")]
    #[case("", "the file contains no statement")]
    #[case("-- just a comment\n", "the file contains no statement")]
    #[case(
        "CREATE TABLE tasks.t (id int);\nSET lock_timeout = '5s';",
        "the first statement is CREATE"
    )]
    #[case(
        "SET statement_timeout = '60s';\nSET lock_timeout = '5s';",
        "the first statement is SET statement_timeout"
    )]
    fn header_problems(#[case] sql: &str, #[case] expected: &str) {
        let v = lint(sql);
        assert!(v.iter().any(|m| m.contains(expected)), "{v:?}");
        assert!(
            v.iter().any(|m| m.contains("SET lock_timeout = '5s';")),
            "{v:?}"
        );
    }

    fn no_tx(body: &str) -> String {
        format!("{NO_TRANSACTION}\n{SQUAWK_ASSUME_LINE}\n{SQUAWK_IGNORE_LINE}\n{body}")
    }

    #[test]
    fn a_valid_no_transaction_migration_passes() {
        assert_eq!(
            lint(&no_tx(
                "CREATE INDEX CONCURRENTLY t_idx ON tasks.task (title);\n"
            )),
            Vec::<String>::new()
        );
    }

    #[rstest]
    #[case(
        "-- no-transaction\n-- squawk-disable-assume-in-transaction\n\
         -- squawk-ignore-file require-lock-timeout, require-statement-timeout\n\
         SET lock_timeout = '5s';\nCREATE INDEX CONCURRENTLY i ON tasks.task (title);",
        "must not contain SET"
    )]
    #[case(
        "-- no-transaction\n-- squawk-disable-assume-in-transaction\n\
         -- squawk-ignore-file require-lock-timeout, require-statement-timeout\n\
         CREATE INDEX CONCURRENTLY i ON tasks.task (title);\n\
         CREATE INDEX CONCURRENTLY j ON tasks.task (id);",
        "exactly one statement, found 2"
    )]
    #[case(
        "\n-- no-transaction\n-- squawk-disable-assume-in-transaction\n\
         -- squawk-ignore-file require-lock-timeout, require-statement-timeout\n\
         CREATE INDEX CONCURRENTLY i ON tasks.task (title);",
        "must be at byte 0"
    )]
    #[case(
        "\u{feff}-- no-transaction\nCREATE INDEX CONCURRENTLY i ON tasks.task (title);",
        "must be at byte 0"
    )]
    #[case(
        "SET lock_timeout = '5s';\n-- no-transaction\nCREATE TABLE tasks.t (id int);",
        "must be at byte 0"
    )]
    #[case(
        "-- no-transaction\n-- squawk-ignore-file require-lock-timeout, require-statement-timeout\n\
         CREATE INDEX CONCURRENTLY i ON tasks.task (title);",
        "needs the comment line `-- squawk-disable-assume-in-transaction`"
    )]
    #[case(
        "-- no-transaction\n-- squawk-disable-assume-in-transaction\n\
         CREATE INDEX CONCURRENTLY i ON tasks.task (title);",
        "needs the comment line `-- squawk-ignore-file"
    )]
    fn no_transaction_problems(#[case] sql: &str, #[case] expected: &str) {
        let v = lint(sql);
        assert!(v.iter().any(|m| m.contains(expected)), "{v:?}");
    }

    #[test]
    fn a_parse_error_is_reported_with_the_parser_message() {
        let msg = one("SET lock_timeout = '5s';\nCREATE TABEL tasks.t (id int);");
        assert!(msg.starts_with("SQL does not parse: "), "{msg}");
        assert!(msg.contains("syntax error"), "{msg}");
    }

    #[rstest]
    #[case(
        "CREATE TYPE tasks.st AS ENUM ('a');",
        "CREATE TYPE ... AS ENUM",
        "text + CHECK"
    )]
    #[case(
        "ALTER TYPE tasks.st ADD VALUE 'b';",
        "ALTER TYPE ... ADD VALUE",
        "text + CHECK"
    )]
    #[case("CREATE SCHEMA tasks;", "CREATE SCHEMA", "run_all creates")]
    #[case("CREATE ROLE bob;", "role or membership statement", "run_all")]
    #[case(
        "GRANT harness_tasks TO bob;",
        "role or membership statement",
        "run_all"
    )]
    #[case("GRANT SELECT ON tasks.t TO bob;", "GRANT/REVOKE", "new-grants")]
    #[case("REVOKE SELECT ON tasks.t FROM bob;", "GRANT/REVOKE", "new-grants")]
    #[case("CREATE EXTENSION pgcrypto;", "extension statement", "platform")]
    #[case(
        "ALTER DEFAULT PRIVILEGES IN SCHEMA tasks GRANT SELECT ON TABLES TO bob;",
        "ALTER DEFAULT PRIVILEGES",
        "run_all"
    )]
    #[case("ALTER TABLE tasks.t OWNER TO bob;", "OWNER TO", "harness_migrator")]
    #[case("ALTER TABLE tasks.t SET SCHEMA other;", "SET SCHEMA", "stay in")]
    #[case("SET search_path = tasks;", "SET search_path", "qualify")]
    #[case("SET ROLE bob;", "SET ROLE", "harness_migrator")]
    #[case("DO $$ BEGIN END $$;", "DO", "cannot see inside")]
    #[case(
        "CREATE FUNCTION tasks.f() RETURNS int LANGUAGE sql AS 'select 1';",
        "CREATE FUNCTION/PROCEDURE",
        "function bodies"
    )]
    #[case(
        "CREATE TRIGGER t BEFORE INSERT ON tasks.t FOR EACH ROW EXECUTE FUNCTION tasks.f();",
        "CREATE TRIGGER",
        "triggers"
    )]
    #[case("COPY tasks.t FROM STDIN;", "COPY", "INSERT")]
    #[case("BEGIN;", "transaction control", "wraps")]
    #[case("DROP SCHEMA tasks;", "DROP SCHEMA", "only tables")]
    #[case("DROP FUNCTION tasks.f();", "DROP FUNCTION/PROCEDURE", "only tables")]
    #[case(
        "SET work_mem = '1MB';",
        "SET of a setting other than lock_timeout and statement_timeout",
        "only the two"
    )]
    fn forbidden_statements(#[case] stmt: &str, #[case] label: &str, #[case] hint: &str) {
        let v = lint_body(stmt);
        assert!(
            v.iter().any(
                |m| m.starts_with(&format!("{label} is not allowed in migrations: "))
                    && m.contains(hint)
            ),
            "{stmt}: {v:?}"
        );
    }

    #[rstest]
    #[case("CREATE TABLE tasks.t (id int);")]
    #[case("CREATE UNLOGGED TABLE tasks.t (id int);")]
    #[case("ALTER TABLE tasks.t ADD COLUMN x int;")]
    #[case("ALTER TABLE tasks.t RENAME COLUMN a TO b;")]
    #[case("ALTER TABLE tasks.t RENAME TO u;")]
    #[case("DROP TABLE IF EXISTS tasks.t, tasks.u;")]
    #[case("DROP INDEX tasks.i;")]
    #[case("CREATE SEQUENCE tasks.s;")]
    #[case("ALTER SEQUENCE tasks.s RESTART 5;")]
    #[case("CREATE VIEW tasks.v AS SELECT 1 AS x;")]
    #[case("CREATE MATERIALIZED VIEW tasks.mv AS SELECT 1 AS x;")]
    #[case("REFRESH MATERIALIZED VIEW tasks.mv;")]
    #[case("CREATE TYPE tasks.pair AS (a int, b int);")]
    #[case("ALTER TYPE tasks.pair ADD ATTRIBUTE c int;")]
    #[case("CREATE DOMAIN tasks.d AS text CHECK (VALUE <> '');")]
    #[case("DROP TYPE tasks.pair;")]
    #[case("DROP DOMAIN tasks.d;")]
    #[case("COMMENT ON TABLE tasks.t IS 'x';")]
    #[case("COMMENT ON TYPE tasks.pair IS 'x';")]
    #[case("INSERT INTO tasks.t (id) VALUES (1);")]
    #[case("UPDATE tasks.t SET id = 2 WHERE id = 1;")]
    #[case("DELETE FROM tasks.t;")]
    #[case("SELECT count(*) FROM tasks.t;")]
    #[case("SET statement_timeout = '60s';")]
    fn allowed_statements(#[case] stmt: &str) {
        assert_eq!(lint_body(stmt), Vec::<String>::new(), "{stmt}");
    }

    #[test]
    fn exception_table_allows_a_statement_for_one_crate_only() {
        let exceptions = [StatementException {
            krate: "wrapt-tasks",
            kind: "GRANT/REVOKE",
            object: None,
            reason: "test",
            adr: "ADR-0003",
        }];
        let sql = format!("{HEADER}GRANT SELECT ON tasks.t TO bob;");
        assert_eq!(
            lint_migration(&sql, "wrapt-tasks", "tasks", &exceptions),
            Vec::<String>::new()
        );
        assert!(
            !lint_migration(&sql, "wrapt-notes", "tasks", &exceptions).is_empty(),
            "other crates stay forbidden"
        );
    }

    #[test]
    fn every_statement_exception_names_a_crate_a_known_label_a_reason_and_an_adr() {
        assert!(!STATEMENT_EXCEPTIONS.is_empty());
        let labels = [
            "CREATE TEXT SEARCH CONFIGURATION",
            "ALTER TEXT SEARCH CONFIGURATION",
        ];
        for e in STATEMENT_EXCEPTIONS {
            assert!(e.krate.starts_with("wrapt-"), "{e:?}");
            assert!(
                labels.contains(&e.kind)
                    || matches!(
                        e.kind,
                        "GRANT/REVOKE" | "CREATE FUNCTION/PROCEDURE" | "CREATE TRIGGER"
                    ),
                "unknown label in {e:?}"
            );
            assert!(!e.reason.trim().is_empty(), "{e:?}");
            assert!(e.adr.starts_with("ADR-"), "{e:?}");
        }
        for label in labels {
            let e: Vec<_> = STATEMENT_EXCEPTIONS
                .iter()
                .filter(|e| e.kind == label)
                .collect();
            assert_eq!(e.len(), 1, "{label}");
            assert_eq!(e[0].krate, "wrapt-search");
            assert_eq!(e[0].adr, "ADR-0011");
            assert_eq!(
                e[0].reason,
                "accent-insensitive full text (unaccent dictionary)"
            );
        }
    }

    fn lint_threads(body: &str) -> Vec<String> {
        lint_migration(
            &format!("{HEADER}{body}"),
            "wrapt-threads",
            "threads",
            STATEMENT_EXCEPTIONS,
        )
    }

    const THREADS_FUNCTION: &str = "CREATE FUNCTION threads.thread_platform_project_default() \
        RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN \
        NEW.platform_project_id := COALESCE(NEW.platform_project_id, \
        '01930000-0000-7000-8000-00000000de01'::uuid); RETURN NEW; END $f$;";
    const THREADS_TRIGGER: &str = "CREATE TRIGGER thread_platform_project_default \
        BEFORE INSERT ON threads.thread FOR EACH ROW \
        EXECUTE FUNCTION threads.thread_platform_project_default();";

    #[test]
    fn the_warehouse_id_trigger_function_and_trigger_pass_for_revenue_only() {
        let function = "CREATE FUNCTION revenue.source_warehouse_id_default() \
            RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN \
            NEW.warehouse_id := NEW.key; RETURN NEW; END $f$;";
        let trigger = "CREATE TRIGGER source_warehouse_id_default \
            BEFORE INSERT ON revenue.source FOR EACH ROW \
            EXECUTE FUNCTION revenue.source_warehouse_id_default();";
        for stmt in [function, trigger] {
            let own = lint_migration(
                &format!("{HEADER}{stmt}"),
                "wrapt-revenue",
                "revenue",
                STATEMENT_EXCEPTIONS,
            );
            assert_eq!(own, Vec::<String>::new());
            // Another function name stays refused, and so does another crate.
            let other_name = lint_migration(
                &format!(
                    "{HEADER}{}",
                    stmt.replace("source_warehouse_id_default", "other_default")
                ),
                "wrapt-revenue",
                "revenue",
                STATEMENT_EXCEPTIONS,
            );
            assert!(
                other_name
                    .iter()
                    .any(|m| m.contains("is not allowed in migrations")),
                "{other_name:?}"
            );
            let other_crate = lint_migration(
                &format!("{HEADER}{}", stmt.replace("revenue", "tasks")),
                "wrapt-tasks",
                "tasks",
                STATEMENT_EXCEPTIONS,
            );
            assert!(
                other_crate
                    .iter()
                    .any(|m| m.contains("is not allowed in migrations")),
                "{other_crate:?}"
            );
        }
    }

    #[test]
    fn the_platform_project_trigger_function_and_trigger_pass_for_threads_only() {
        assert_eq!(lint_threads(THREADS_FUNCTION), Vec::<String>::new());
        assert_eq!(lint_threads(THREADS_TRIGGER), Vec::<String>::new());
        // Another crate stays refused, with the same names.
        for stmt in [THREADS_FUNCTION, THREADS_TRIGGER] {
            let v = lint_migration(
                &format!("{HEADER}{}", stmt.replace("threads", "tasks")),
                "wrapt-tasks",
                "tasks",
                STATEMENT_EXCEPTIONS,
            );
            assert!(
                v.iter().any(|m| m.contains("is not allowed in migrations")),
                "{v:?}"
            );
        }
    }

    #[test]
    fn any_other_function_or_trigger_of_threads_is_still_refused() {
        let other_function = "CREATE FUNCTION threads.other() RETURNS trigger LANGUAGE plpgsql \
            AS $f$ BEGIN RETURN NEW; END $f$;";
        let other_trigger = "CREATE TRIGGER other BEFORE INSERT ON threads.thread \
            FOR EACH ROW EXECUTE FUNCTION threads.thread_platform_project_default();";
        for (stmt, label) in [
            (other_function, "CREATE FUNCTION/PROCEDURE"),
            (other_trigger, "CREATE TRIGGER"),
        ] {
            let v = lint_threads(stmt);
            assert!(
                v.iter()
                    .any(|m| m.starts_with(&format!("{label} is not allowed in migrations: "))),
                "{stmt}: {v:?}"
            );
        }
    }

    #[test]
    fn triggers_are_allowed_only_in_the_named_compatibility_migrations() {
        const FUNC: &str = "CREATE FUNCTION tasks.stamp() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;";
        const TRIG: &str = "CREATE TRIGGER stamp BEFORE INSERT ON tasks.task FOR EACH ROW EXECUTE FUNCTION tasks.stamp();";
        let named = "20261113130020_task_project_compat_trigger.sql";
        for stmt in [FUNC, TRIG] {
            let sql = format!("{HEADER}{stmt}");
            let ok = exceptions_for_file("wrapt-tasks", named);
            assert_eq!(
                lint_migration(&sql, "wrapt-tasks", "tasks", &ok),
                Vec::<String>::new(),
                "{stmt}"
            );
            // another file of the same crate, the same file name in another crate, and the
            // plain table all stay rejected
            for (krate, file) in [
                ("wrapt-tasks", "20261113130021_other_trigger.sql"),
                ("wrapt-meetings", named),
            ] {
                let ex = exceptions_for_file(krate, file);
                assert!(
                    !lint_migration(&sql, krate, "tasks", &ex).is_empty(),
                    "{krate} {file} {stmt}"
                );
            }
            assert!(!lint_migration(&sql, "wrapt-tasks", "tasks", STATEMENT_EXCEPTIONS).is_empty());
        }
        // the exception never widens to other statement kinds
        let ex = exceptions_for_file("wrapt-tasks", named);
        let sql = format!("{HEADER}DO $$ BEGIN END $$;");
        assert!(!lint_migration(&sql, "wrapt-tasks", "tasks", &ex).is_empty());
    }

    #[test]
    fn functions_for_other_plugins_are_allowed_only_in_the_named_migrations() {
        const FUNC: &str =
            "CREATE FUNCTION directory_api_v1.touch() RETURNS void LANGUAGE sql AS $$ SELECT $$;";
        let named = "20261231104758_directory_api_writes.sql";
        let ex = exceptions_for_file("wrapt-directory", named);
        let lint = |stmt: &str, ex: &[StatementException]| {
            lint_migration(
                &format!("{HEADER}{stmt}"),
                "wrapt-directory",
                "directory",
                ex,
            )
        };
        assert_eq!(lint(FUNC, &ex), Vec::<String>::new());
        let other = exceptions_for_file("wrapt-directory", "20261231104759_other.sql");
        assert!(!lint(FUNC, &other).is_empty());
        // The file still changes no table of another plugin.
        assert!(!lint("ALTER TABLE crm.person ADD COLUMN x int;", &ex).is_empty());
    }

    #[test]
    fn the_pj8e_drop_migrations_pass_and_no_other_drop_trigger_or_function_does() {
        let tasks_file = "20261118000002_task_drop_project_triggers.sql";
        let threads_file = "20261118000011_thread_drop_project_trigger.sql";
        let tasks_sql = std::fs::read_to_string(format!(
            "{}/../crates/modules/tasks/impl/migrations/{tasks_file}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let threads_sql = std::fs::read_to_string(format!(
            "{}/../crates/modules/threads/impl/migrations/{threads_file}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        for (krate, schema, file, sql) in [
            ("wrapt-tasks", "tasks", tasks_file, &tasks_sql),
            ("wrapt-threads", "threads", threads_file, &threads_sql),
        ] {
            let ex = exceptions_for_file(krate, file);
            assert_eq!(
                lint_migration(sql, krate, schema, &ex),
                Vec::<String>::new(),
                "{file}"
            );
            // the same statements elsewhere stay rejected
            let other = exceptions_for_file(krate, "20261118000099_other.sql");
            let v = lint_migration(sql, krate, schema, &other);
            assert!(
                v.iter()
                    .any(|m| m.starts_with("DROP TRIGGER is not allowed")),
                "{file}: {v:?}"
            );
            assert!(
                v.iter()
                    .any(|m| m.starts_with("DROP FUNCTION/PROCEDURE is not allowed")),
                "{file}: {v:?}"
            );
        }
        // in the named file, an object that is not on the list is refused
        let ex = exceptions_for_file("wrapt-tasks", tasks_file);
        for stmt in [
            "DROP TRIGGER other_trigger ON tasks.task;",
            "DROP TRIGGER task_stamp_project ON tasks.task, tasks.label;",
            "DROP FUNCTION tasks.other_function();",
            "DROP TRIGGER task_stamp_project ON threads.thread;",
        ] {
            let sql = format!("{HEADER}{stmt}");
            assert!(
                !lint_migration(&sql, "wrapt-tasks", "tasks", &ex).is_empty(),
                "{stmt}"
            );
        }
        // never widened to a CREATE or to the same file name in another crate
        let sql = format!("{HEADER}DROP TRIGGER task_stamp_project ON tasks.task;");
        let ex = exceptions_for_file("wrapt-meetings", tasks_file);
        assert!(!lint_migration(&sql, "wrapt-meetings", "tasks", &ex).is_empty());
        let ex = exceptions_for_file("wrapt-tasks", tasks_file);
        let create = format!(
            "{HEADER}CREATE TRIGGER task_stamp_project BEFORE INSERT ON tasks.task \
             FOR EACH ROW EXECUTE FUNCTION tasks.stamp_project();"
        );
        assert!(!lint_migration(&create, "wrapt-tasks", "tasks", &ex).is_empty());
    }

    fn lint_search(body: &str) -> Vec<String> {
        lint_migration(
            &format!("{HEADER}{body}"),
            "wrapt-search",
            "search",
            STATEMENT_EXCEPTIONS,
        )
    }

    const CREATE_CONFIG: &str =
        "CREATE TEXT SEARCH CONFIGURATION search.simple (COPY = pg_catalog.simple);";
    const ALTER_CONFIG: &str = "ALTER TEXT SEARCH CONFIGURATION search.simple ALTER MAPPING FOR asciiword, asciihword, hword_asciipart, word, hword, hword_part WITH unaccent, simple;";
    const ALTER_ENGLISH: &str = "ALTER TEXT SEARCH CONFIGURATION search.english ALTER MAPPING FOR asciiword, asciihword, hword_asciipart, word, hword, hword_part WITH unaccent, english_stem;";

    #[rstest]
    #[case(CREATE_CONFIG, "CREATE TEXT SEARCH CONFIGURATION")]
    #[case(ALTER_CONFIG, "ALTER TEXT SEARCH CONFIGURATION")]
    #[case(ALTER_ENGLISH, "ALTER TEXT SEARCH CONFIGURATION")]
    fn text_search_configurations_are_refused_for_other_crates(
        #[case] stmt: &str,
        #[case] label: &str,
    ) {
        let v = lint_body(stmt);
        assert!(
            v.iter()
                .any(|m| m.starts_with(&format!("{label} is not allowed in migrations: "))),
            "{stmt}: {v:?}"
        );
    }

    #[rstest]
    #[case(CREATE_CONFIG)]
    #[case(ALTER_CONFIG)]
    #[case(ALTER_ENGLISH)]
    #[case("CREATE TEXT SEARCH CONFIGURATION search.english (COPY = pg_catalog.english);")]
    #[case(
        "ALTER TEXT SEARCH CONFIGURATION search.german ALTER MAPPING FOR word WITH pg_catalog.simple, german_stem;"
    )]
    fn text_search_configurations_are_admitted_for_harness_search(#[case] stmt: &str) {
        assert_eq!(lint_search(stmt), Vec::<String>::new(), "{stmt}");
    }

    #[rstest]
    #[case(
        "CREATE TEXT SEARCH CONFIGURATION other.x (COPY = pg_catalog.simple);",
        "crosses schemas"
    )]
    #[case(
        "CREATE TEXT SEARCH CONFIGURATION x (COPY = pg_catalog.simple);",
        "unqualified"
    )]
    #[case(
        "CREATE TEXT SEARCH CONFIGURATION search.x (COPY = other.simple);",
        "crosses schemas"
    )]
    #[case(
        "CREATE TEXT SEARCH CONFIGURATION search.x (PARSER = pg_catalog.default);",
        "COPY"
    )]
    #[case(
        "ALTER TEXT SEARCH CONFIGURATION other.x ALTER MAPPING FOR word WITH simple;",
        "crosses schemas"
    )]
    #[case(
        "ALTER TEXT SEARCH CONFIGURATION x ALTER MAPPING FOR word WITH simple;",
        "unqualified"
    )]
    #[case(
        "ALTER TEXT SEARCH CONFIGURATION search.x ALTER MAPPING FOR word WITH public.unaccent, simple;",
        "crosses schemas"
    )]
    #[case(
        "ALTER TEXT SEARCH CONFIGURATION search.x ALTER MAPPING FOR word WITH other.d;",
        "crosses schemas"
    )]
    #[case("DROP TEXT SEARCH CONFIGURATION search.simple;", "DROP")]
    #[case(
        "CREATE TEXT SEARCH DICTIONARY search.d (TEMPLATE = simple);",
        "not allowed in migrations"
    )]
    #[case(
        "CREATE TEXT SEARCH PARSER search.p (START = a, GETTOKEN = b, END = c, LEXTYPES = d);",
        "not allowed in migrations"
    )]
    fn text_search_statements_stay_inside_the_schema_of_harness_search(
        #[case] stmt: &str,
        #[case] expected: &str,
    ) {
        let v = lint_search(stmt);
        assert!(v.iter().any(|m| m.contains(expected)), "{stmt}: {v:?}");
    }

    #[rstest]
    #[case(
        "CREATE TABLE tasks.t AS SELECT * FROM notes.note;",
        "reference to notes.note crosses schemas: this crate may use only schema tasks"
    )]
    #[case(
        "INSERT INTO tasks.t SELECT * FROM notes.note;",
        "reference to notes.note crosses schemas"
    )]
    #[case(
        "CREATE INDEX i ON notes.note (id);",
        "reference to notes.note crosses schemas"
    )]
    #[case("CREATE SEQUENCE notes.s;", "reference to notes.s crosses schemas")]
    #[case(
        "CREATE TYPE notes.pair AS (a int);",
        "reference to notes.pair crosses schemas"
    )]
    #[case("CREATE DOMAIN notes.d AS text;", "domain notes.d crosses schemas")]
    #[case("CREATE TABLE tasks.t (c notes.d);", "type notes.d crosses schemas")]
    #[case(
        "COMMENT ON COLUMN notes.note.id IS 'x';",
        "object notes.note.id crosses schemas"
    )]
    #[case(
        "COMMENT ON TABLE notes.note IS 'x';",
        "object notes.note crosses schemas"
    )]
    #[case("COMMENT ON TYPE notes.d IS 'x';", "type notes.d crosses schemas")]
    #[case(
        "CREATE SEQUENCE tasks.s OWNED BY notes.note.id;",
        "OWNED BY target notes.note.id crosses schemas"
    )]
    #[case(
        "CREATE SEQUENCE tasks.s OWNED BY note.id;",
        "unqualified OWNED BY target note.id"
    )]
    #[case("DROP TABLE notes.note;", "object notes.note crosses schemas")]
    #[case("DROP INDEX notes.i;", "object notes.i crosses schemas")]
    #[case("DROP TYPE notes.d;", "type notes.d crosses schemas")]
    #[case("DROP TYPE d;", "unqualified type d")]
    #[case("ALTER TYPE notes.d RENAME TO e;", "type notes.d crosses schemas")]
    #[case(
        "ALTER TABLE tasks.t ADD COLUMN x notes.d;",
        "type notes.d crosses schemas"
    )]
    #[case(
        "UPDATE notes.note SET id = 1;",
        "reference to notes.note crosses schemas"
    )]
    #[case("DELETE FROM notes.note;", "reference to notes.note crosses schemas")]
    #[case(
        "INSERT INTO identity.\"user\" (id) VALUES (1);",
        "reference to identity.user crosses schemas"
    )]
    #[case(
        "CREATE TABLE t (id int);",
        "unqualified relation t: qualify it as tasks.t"
    )]
    #[case(
        "SELECT * FROM task;",
        "unqualified relation task: qualify it as tasks.task"
    )]
    #[case(
        "SELECT * FROM tasks.t WHERE id IN (SELECT id FROM notes.note);",
        "reference to notes.note crosses schemas"
    )]
    #[case(
        "SELECT * FROM tasks.t WHERE id = notes.f(1);",
        "function notes.f crosses schemas"
    )]
    #[case(
        "SELECT setval('notes.counter'::regclass, 1);",
        "cast to regclass names 'notes.counter' in schema notes"
    )]
    #[case(
        "SELECT nextval('notes.seq');",
        "nextval() names 'notes.seq' in schema notes"
    )]
    #[case(
        "SELECT nextval('seq');",
        "nextval() names 'seq' without a schema: write 'tasks.seq'"
    )]
    #[case(
        "SELECT nextval(some_column) FROM tasks.t;",
        "nextval() must take a string literal"
    )]
    #[case("SELECT 'x'::regclass;", "cast to regclass names 'x' without a schema")]
    #[case(
        "SELECT id::regclass FROM tasks.t;",
        "cast to regclass must take a string literal"
    )]
    #[case(
        "SELECT pg_get_serial_sequence('notes.note', 'id');",
        "pg_get_serial_sequence() names 'notes.note' in schema notes"
    )]
    #[case("SELECT 'bob'::regrole;", "cast to regrole names a role")]
    #[case(
        "SELECT 'notes'::regnamespace;",
        "cast to regnamespace names schema notes"
    )]
    #[case(
        "SELECT set_config('role', 'x', false);",
        "function set_config() runs SQL"
    )]
    #[case("SELECT pg_advisory_lock(1);", "function pg_advisory_lock() runs SQL")]
    #[case(
        "SELECT pg_advisory_xact_lock(1);",
        "function pg_advisory_xact_lock() runs SQL"
    )]
    #[case("SELECT dblink('x', 'select 1');", "function dblink() runs SQL")]
    #[case(
        "SELECT query_to_xml('select 1', true, true, '');",
        "function query_to_xml() runs SQL"
    )]
    #[case(
        "SELECT table_to_xml('tasks.t'::regclass, true, true, '');",
        "function table_to_xml() runs SQL"
    )]
    #[case("SELECT lo_import('/etc/passwd');", "function lo_import() runs SQL")]
    #[case("SELECT pg_read_file('x');", "function pg_read_file() runs SQL")]
    #[case(
        "SELECT pg_terminate_backend(1);",
        "function pg_terminate_backend() runs SQL"
    )]
    #[case("SELECT pg_reload_conf();", "function pg_reload_conf() runs SQL")]
    fn ownership_violations(#[case] body: &str, #[case] expected: &str) {
        let v = lint_body(body);
        assert!(v.iter().any(|m| m.contains(expected)), "{body}: {v:?}");
    }

    #[rstest]
    #[case("SELECT nextval('tasks.seq');")]
    #[case("SELECT nextval('tasks.seq'::regclass);")]
    #[case("SELECT nextval('\"tasks\".\"seq\"');")]
    #[case("SELECT setval('tasks.seq', 1);")]
    #[case("SELECT pg_get_serial_sequence('tasks.t', 'id');")]
    #[case("SELECT 'tasks.t'::regclass;")]
    #[case("SELECT 'pg_catalog.uuid'::regtype;")]
    #[case("SELECT 'tasks'::regnamespace;")]
    #[case("WITH c AS (SELECT 1 AS x) SELECT x FROM c;")]
    #[case(
        "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 3) SELECT n FROM c;"
    )]
    #[case("SELECT pg_catalog.now(), now(), gen_random_uuid(), lower('A');")]
    #[case("CREATE TABLE tasks.t (a text, b pg_catalog.int4, c tasks.pair, d uuid, e int[]);")]
    #[case(
        "CREATE TABLE tasks.t (id int, CONSTRAINT t_fk FOREIGN KEY (id) REFERENCES tasks.u (id));"
    )]
    #[case("CREATE SEQUENCE tasks.s OWNED BY tasks.t.id;")]
    #[case("CREATE SEQUENCE tasks.s OWNED BY NONE;")]
    #[case("ALTER TABLE tasks.t ADD COLUMN u uuid REFERENCES identity.\"user\" (id);")]
    #[case("ALTER TABLE tasks.t ADD FOREIGN KEY (e) REFERENCES graph.entity (id);")]
    fn ownership_passes(#[case] body: &str) {
        assert_eq!(lint_body(body), Vec::<String>::new(), "{body}");
    }

    #[rstest]
    #[case(
        "CREATE TABLE tasks.t (u uuid REFERENCES identity.\"user\" (email));",
        "foreign key to identity.user must reference exactly (id)"
    )]
    #[case(
        "CREATE TABLE tasks.t (u uuid REFERENCES identity.\"user\");",
        "foreign key to identity.user must reference exactly (id)"
    )]
    #[case(
        "CREATE TABLE tasks.t (u uuid REFERENCES graph.entity (id, kind));",
        "foreign key to graph.entity must reference exactly (id)"
    )]
    #[case(
        "CREATE TABLE tasks.t (u uuid REFERENCES notes.note (id));",
        "foreign key to notes.note crosses schemas"
    )]
    #[case(
        "CREATE TABLE tasks.t (u uuid REFERENCES identity.session (id));",
        "foreign key to identity.session crosses schemas"
    )]
    #[case(
        "ALTER TABLE tasks.t ADD FOREIGN KEY (u) REFERENCES notes.note (id);",
        "foreign key to notes.note crosses schemas"
    )]
    fn foreign_key_violations(#[case] body: &str, #[case] expected: &str) {
        let v = lint_body(body);
        assert!(v.iter().any(|m| m.contains(expected)), "{body}: {v:?}");
    }

    #[test]
    fn queries_may_select_insert_update_delete_in_the_allowed_schemas() {
        let ok = [
            "select id, title from tasks.task where id = $1",
            "insert into tasks.task (id) values ($1) returning id",
            "update tasks.task set title = $2 where id = $1 returning version",
            "delete from tasks.task where id = $1",
            "with c as (select 1 as x) select x from c",
        ];
        for q in ok {
            assert_eq!(lint_query(q, &["tasks"]), Vec::<String>::new(), "{q}");
        }
        let v = lint_query("select * from notes.note", &["tasks"]);
        assert!(
            v[0].contains("reference to notes.note crosses schemas"),
            "{v:?}"
        );
        assert!(
            lint_query(
                "select * from tasks.a, identity.account",
                &["tasks", "identity"]
            )
            .is_empty()
        );
    }

    #[test]
    fn queries_reject_ddl_unparsable_sql_and_fk_exception_does_not_apply() {
        let v = lint_query("create table tasks.t (id int)", &["tasks"]);
        assert!(
            v[0].contains("query must be a SELECT, INSERT, UPDATE, DELETE or MERGE, found CREATE"),
            "{v:?}"
        );
        let v = lint_query("selec 1", &["tasks"]);
        assert!(v[0].starts_with("query does not parse: "), "{v:?}");
        let v = lint_query("select * from tasks.t where u = nextval(col)", &["tasks"]);
        assert!(
            v[0].contains("nextval() must take a string literal"),
            "{v:?}"
        );
    }

    // ---- sequence functions through casts ----

    #[rstest]
    #[case(
        "SELECT setval('notes.seq'::text, 1);",
        "setval() names 'notes.seq' in schema notes"
    )]
    #[case(
        "SELECT nextval('notes.seq'::varchar::regclass);",
        "cast to regclass names 'notes.seq' in schema notes"
    )]
    #[case(
        "SELECT nextval(('notes.' || 'seq')::regclass);",
        "must take a string literal"
    )]
    #[case(
        "SELECT currval(('notes.' || 'seq')::text);",
        "currval() must take a string literal"
    )]
    #[case(
        "SELECT 'notes.t'::text::regclass;",
        "cast to regclass names 'notes.t' in schema notes"
    )]
    fn casts_do_not_hide_relation_names(#[case] body: &str, #[case] expected: &str) {
        let v = lint_body(body);
        assert!(v.iter().any(|m| m.contains(expected)), "{body}: {v:?}");
    }

    #[rstest]
    #[case("SELECT nextval('tasks.seq'::text);")]
    #[case("SELECT nextval('tasks.seq'::varchar::regclass);")]
    fn casts_of_own_schema_names_pass(#[case] body: &str) {
        assert_eq!(lint_body(body), Vec::<String>::new(), "{body}");
    }

    // ---- CTE scope ----

    #[rstest]
    #[case(
        "WITH x AS (SELECT 1) INSERT INTO x VALUES (2);",
        "unqualified relation x"
    )]
    #[case("WITH x AS (SELECT 1) UPDATE x SET a = 1;", "unqualified relation x")]
    #[case("WITH x AS (SELECT 1) DELETE FROM x;", "unqualified relation x")]
    #[case(
        "WITH x AS (SELECT 1) SELECT * FROM (SELECT * FROM y) s;",
        "unqualified relation y"
    )]
    #[case(
        "SELECT * FROM y WHERE EXISTS (WITH y AS (SELECT 1) SELECT 1 FROM y);",
        "unqualified relation y"
    )]
    #[case(
        "SELECT * FROM (WITH z AS (SELECT 1) SELECT * FROM z) a, z;",
        "unqualified relation z"
    )]
    #[case(
        "WITH review_cte AS (SELECT value FROM review_cte) SELECT value FROM review_cte;",
        "unqualified relation review_cte"
    )]
    #[case(
        "WITH a AS (SELECT * FROM b), b AS (SELECT 1) SELECT * FROM a;",
        "unqualified relation b"
    )]
    fn cte_names_exempt_only_their_own_scope(#[case] body: &str, #[case] expected: &str) {
        let v = lint_body(body);
        assert!(v.iter().any(|m| m.contains(expected)), "{body}: {v:?}");
    }

    #[rstest]
    #[case("WITH x AS (SELECT id FROM tasks.task) SELECT * FROM x;")]
    #[case("WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n FROM r) SELECT * FROM r;")]
    #[case("SELECT * FROM (WITH z AS (SELECT 1) SELECT * FROM z) a;")]
    #[case("WITH a AS (SELECT 1), b AS (SELECT * FROM a) SELECT * FROM b;")]
    #[case("WITH x AS (SELECT 1 AS n) INSERT INTO tasks.task (n) SELECT n FROM x;")]
    fn cte_references_in_scope_pass(#[case] body: &str) {
        assert_eq!(lint_body(body), Vec::<String>::new(), "{body}");
    }

    // ---- lock_timeout stays on ----

    #[rstest]
    #[case("SET lock_timeout = '0';")]
    #[case("SET lock_timeout = 0;")]
    #[case("SET lock_timeout = '0ms';")]
    #[case("SET lock_timeout = '0s';")]
    #[case("SET lock_timeout TO DEFAULT;")]
    #[case("RESET lock_timeout;")]
    #[case("RESET ALL;")]
    fn a_disabled_header_lock_timeout_fails(#[case] header: &str) {
        let v = lint(&format!("{header}\nCREATE TABLE tasks.t (id int);"));
        assert!(
            v.iter()
                .any(|m| m.contains("lock_timeout") && m.contains("at least 1ms")),
            "{header}: {v:?}"
        );
    }

    #[rstest]
    #[case("SET lock_timeout = '0';")]
    #[case("SET LOCAL lock_timeout = 0;")]
    #[case("SET lock_timeout TO DEFAULT;")]
    #[case("RESET lock_timeout;")]
    #[case("RESET ALL;")]
    fn disabling_lock_timeout_after_the_header_fails(#[case] later: &str) {
        let v = lint_body(&format!("CREATE TABLE tasks.t (id int);\n{later}"));
        assert!(
            v.iter()
                .any(|m| m.contains("lock_timeout") || m.contains("RESET ALL")),
            "{later}: {v:?}"
        );
    }

    #[rstest]
    #[case("SET lock_timeout = '2s';")]
    #[case("SET LOCAL lock_timeout = '5s';")]
    #[case("SET lock_timeout = 500;")]
    #[case("SET lock_timeout = 5000;")]
    #[case("SET lock_timeout = '500ms';")]
    #[case("SET lock_timeout = '1ms';")]
    #[case("SET lock_timeout = '1000us';")]
    #[case("SET lock_timeout = 1;")]
    fn positive_lock_timeouts_pass(#[case] header: &str) {
        assert_eq!(
            lint(&format!("{header}\nCREATE TABLE tasks.t (id int);")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_later_positive_lock_timeout_and_statement_timeout_reset_are_fine() {
        assert_eq!(
            lint_body("SET lock_timeout = '4s';\nRESET statement_timeout;"),
            Vec::<String>::new()
        );
    }

    #[rstest]
    #[case("SET lock_timeout = '1h';")]
    #[case("SET lock_timeout = '6s';")]
    #[case("SET lock_timeout = '5001ms';")]
    #[case("SET lock_timeout = '1min';")]
    #[case("SET lock_timeout = 5001;")]
    #[case("SET lock_timeout = '0.5ms';")]
    #[case("SET lock_timeout = '0.9ms';")]
    #[case("SET lock_timeout = '500us';")]
    #[case("SET lock_timeout = '999us';")]
    fn an_unbounded_header_lock_timeout_fails(#[case] header: &str) {
        let v = lint(&format!("{header}\nCREATE TABLE tasks.t (id int);"));
        assert!(
            v.iter().any(|m| m.contains("at least 1ms and at most 5s")),
            "{header}: {v:?}"
        );
    }

    #[rstest]
    #[case("SET lock_timeout = '1h';")]
    #[case("SET LOCAL lock_timeout = '6s';")]
    #[case("SET lock_timeout = '5001ms';")]
    #[case("SET lock_timeout = '0.5ms';")]
    #[case("SET lock_timeout = '999us';")]
    fn an_unbounded_later_lock_timeout_fails(#[case] later: &str) {
        let v = lint_body(&format!("CREATE TABLE tasks.t (id int);\n{later}"));
        assert!(
            v.iter().any(|m| m.contains("at least 1ms and at most 5s")),
            "{later}: {v:?}"
        );
    }

    // ---- default-deny for names carried outside RangeVar ----

    #[rstest]
    #[case(
        "ALTER DOMAIN notes.d RENAME CONSTRAINT c TO c2;",
        "domain notes.d crosses schemas"
    )]
    #[case("ALTER DOMAIN d RENAME CONSTRAINT c TO c2;", "unqualified domain d")]
    #[case("ALTER DOMAIN notes.d RENAME TO e;", "crosses schemas")]
    fn domain_renames_are_ownership_checked(#[case] body: &str, #[case] expected: &str) {
        let v = lint_body(body);
        assert!(v.iter().any(|m| m.contains(expected)), "{body}: {v:?}");
    }

    #[test]
    fn a_domain_constraint_rename_in_the_own_schema_passes() {
        assert_eq!(
            lint_body("ALTER DOMAIN tasks.d RENAME CONSTRAINT c TO c2;"),
            Vec::<String>::new()
        );
    }

    fn name_list(parts: &[&str]) -> Value {
        let items: Vec<Value> = parts
            .iter()
            .map(|p| serde_json::json!({"node": {"String": {"sval": p}}}))
            .collect();
        serde_json::json!({"node": {"List": {"items": items}}})
    }

    fn range_var(schema: &str) -> Value {
        serde_json::json!({"schemaname": schema, "relname": "x", "inh": true})
    }

    /// Violations for a synthetic statement body: the statement-kind rule plus the ownership
    /// walk, both of which `lint_migration` runs.
    fn synthetic(kind: &str, body: &Value) -> Vec<String> {
        let mut out = BTreeSet::new();
        if let Err(m) = allowed_in_migration(kind, body, "wrapt-tasks", &[]) {
            out.insert(m);
        }
        let policy = Policy {
            allowed: vec!["tasks".to_string()],
            fk_exception: true,
        };
        walk_statement(kind, body, &policy, &mut out);
        out.into_iter().collect()
    }

    /// `SET SCHEMA` is only reachable through the exception table, so `lint_migration` never
    /// shows it; the walk itself must still reject a foreign object or target schema.
    #[rstest]
    #[case(
        "ALTER TABLE tasks.t SET SCHEMA notes;",
        "SET SCHEMA notes crosses schemas"
    )]
    #[case("ALTER TYPE notes.t SET SCHEMA tasks;", "notes")]
    fn set_schema_with_a_foreign_object_or_target_is_reported(
        #[case] sql: &str,
        #[case] expected: &str,
    ) {
        let (_, stmts) = parse(sql).expect("parses");
        let [(kind, body)] = stmts.as_slice() else {
            panic!("one statement: {stmts:?}");
        };
        assert_eq!(kind, "AlterObjectSchemaStmt");
        let policy = Policy {
            allowed: vec!["tasks".to_string()],
            fk_exception: false,
        };
        let mut out = BTreeSet::new();
        walk_statement(kind, body, &policy, &mut out);
        assert!(out.iter().any(|m| m.contains(expected)), "{sql}: {out:?}");
    }

    /// Every object kind pg_query can put in a `RenameStmt`, `DropStmt`, `CommentStmt` or
    /// `AlterObjectSchemaStmt`, with every way a name can be carried (relation, name list,
    /// name lists, type name) pointing at a foreign schema: each must produce a violation,
    /// either because the kind is rejected or because the name is checked.
    #[test]
    fn no_object_kind_passes_with_a_foreign_name() {
        let carriers = |field: &str, t: i32| -> Vec<Value> {
            let mut out = Vec::new();
            for parts in [&["notes", "x"][..], &["notes", "x", "y"][..]] {
                let mut b = serde_json::Map::new();
                b.insert(field.to_string(), serde_json::json!(t));
                b.insert("object".to_string(), name_list(parts));
                out.push(Value::Object(b.clone()));
                b.remove("object");
                b.insert("objects".to_string(), serde_json::json!([name_list(parts)]));
                out.push(Value::Object(b.clone()));
                b.remove("objects");
                b.insert(
                    "object".to_string(),
                    serde_json::json!({"node": {"TypeName": {"names": name_list(parts)
                        .pointer("/node/List/items").cloned().unwrap_or_default(),
                        "type_oid": 0}}}),
                );
                out.push(Value::Object(b.clone()));
                b.remove("object");
                b.insert("relation".to_string(), range_var("notes"));
                out.push(Value::Object(b));
            }
            out
        };
        let stmts = [
            ("RenameStmt", "rename_type"),
            ("DropStmt", "remove_type"),
            ("CommentStmt", "objtype"),
            ("AlterObjectSchemaStmt", "object_type"),
        ];
        let mut checked = 0;
        for t in 0..=i32::MAX {
            if ObjectType::try_from(t).is_err() {
                if t > 200 {
                    break;
                }
                continue;
            }
            for (kind, field) in stmts {
                for body in carriers(field, t) {
                    checked += 1;
                    assert!(
                        !synthetic(kind, &body).is_empty(),
                        "{kind} with {:?} and a foreign name passes: {body}",
                        ObjectType::try_from(t)
                    );
                }
            }
        }
        assert!(checked > 400, "only {checked} cases");
    }

    // ---- concurrent index without a trace of failure ----

    #[test]
    fn concurrent_index_if_not_exists_fails() {
        let v = lint(&no_tx(
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS t_idx ON tasks.task (title);\n",
        ));
        assert!(
            v.iter().any(|m| m.contains(
                "IF NOT EXISTS hides an invalid index left by a failed concurrent build; drop \
                 IF NOT EXISTS"
            )),
            "{v:?}"
        );
        assert_eq!(
            lint_body("CREATE INDEX IF NOT EXISTS t_idx ON tasks.task (title);"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn helper_functions() {
        assert_eq!(split_qualified("a.b"), ["a", "b"]);
        assert_eq!(split_qualified("\"a.b\".c"), ["a.b", "c"]);
        assert_eq!(split_qualified("c"), ["c"]);
    }
}
