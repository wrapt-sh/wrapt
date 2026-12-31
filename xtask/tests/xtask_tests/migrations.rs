//! The migration rules of arch-check (KR2 plan, section 5.4), one mutation per rule against the
//! fixture workspace, each with a variant that passes.

use crate::support;

use rstest::rstest;
use support::Fixture;

const MIGRATORS: &str = "crates/platform/db/migrators.toml";
const TASKS: &str = "crates/modules/tasks/impl";
const NOTES: &str = "crates/modules/notes/impl";
const TASKS_SQLX: &str = "crates/modules/tasks/impl/sqlx.toml";
const SECOND: &str = "crates/modules/tasks/impl/migrations/20261021000002_more.sql";
const QUERY: &str = "crates/modules/tasks/impl/.sqlx/query-0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9.json";

const NOTES_ENTRY: &str = "\n[[migrator]]\nschema = \"notes\"\ncrate = \"wrapt-notes\"\n\
                           path = \"crates/modules/notes/impl\"\n";
const TASKS_ENTRY: &str = "[[migrator]]\nschema = \"tasks\"\ncrate = \"wrapt-tasks\"\n\
                           path = \"crates/modules/tasks/impl\"\n";

const EVENTS_ENTRY: &str = "[[migrator]]\nschema = \"events\"\ncrate = \"wrapt-events\"\n\
                            path = \"crates/platform/events\"\n";
const AUDIT_ENTRY: &str = "[[migrator]]\nschema = \"audit\"\ncrate = \"wrapt-events\"\n\
                           path = \"crates/platform/events\"\nmigrations = \"migrations-audit\"\n\
                           privileges = \"append-only\"\n";

fn entry(schema: &str, krate: &str, path: &str) -> String {
    format!("[[migrator]]\nschema = \"{schema}\"\ncrate = \"{krate}\"\npath = \"{path}\"\n")
}

fn sqlx_toml(schema: &str) -> String {
    format!(
        "[migrate]\ntable-name = \"{schema}._sqlx_migrations\"\nmigrations-dir = \"migrations\"\n\n\
         [migrate.defaults]\nmigration-type = \"simple\"\nmigration-versioning = \"timestamp\"\n\n\
         [macros.type-overrides]\n'TIMESTAMPTZ' = \"wrapt_core::time::Timestamp\"\n\
         'DATE' = \"wrapt_core::time::Date\"\n"
    )
}

fn violations(f: &Fixture) -> Vec<String> {
    f.arch().violations
}

/// Assert that exactly one violation exists and that it contains `needle`.
fn assert_one(f: &Fixture, needle: &str) {
    let v = violations(f);
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(v[0].starts_with("error: "), "{}", v[0]);
    assert!(v[0].contains(needle), "{needle:?} not in {}", v[0]);
}

/// Assert that some violation contains `needle`.
fn assert_has(f: &Fixture, needle: &str) {
    let v = violations(f);
    assert!(
        v.iter().any(|l| l.contains(needle)),
        "{needle:?} not in {v:?}"
    );
}

fn assert_clean(f: &Fixture) {
    assert_eq!(violations(f), Vec::<String>::new());
}

/// Add a stub platform crate `wrapt-<name>` that owns `schema`.
fn add_platform(f: &Fixture, name: &str, schema: &str) {
    let dir = format!("crates/platform/{name}");
    f.add_crate(&dir, &format!("wrapt-{name}"), "");
    f.add_member(&dir);
    f.write(&format!("{dir}/sqlx.toml"), &sqlx_toml(schema));
    f.write(&format!("{dir}/build.rs"), &build_script(&["migrations"]));
    f.write(
        &format!("{dir}/migrations/20261021000001_init.sql"),
        &format!("SET lock_timeout = '5s';\nCREATE TABLE {schema}.t (id uuid PRIMARY KEY);\n"),
    );
}

fn add_fixture_crate(f: &Fixture, schema: &str) {
    f.add_crate("crates/fixtures/foo", "wrapt-fixture-foo", "");
    f.add_member("crates/fixtures/foo");
    f.write("crates/fixtures/foo/sqlx.toml", &sqlx_toml(schema));
    f.write(
        "crates/fixtures/foo/build.rs",
        &build_script(&["migrations"]),
    );
    f.write(
        "crates/fixtures/foo/migrations/20261021000001_init.sql",
        &format!("SET lock_timeout = '5s';\nCREATE TABLE {schema}.t (id uuid PRIMARY KEY);\n"),
    );
}

/// Write the declared order; the fixture's graph stub is listed first unless `entries` does.
fn set_migrators(f: &Fixture, entries: &[String]) {
    let mut all = entries.to_vec();
    if !all.iter().any(|e| e.contains("crate = \"wrapt-graph\"")) {
        let at = all
            .iter()
            .position(|e| !e.contains("path = \"crates/platform/"))
            .unwrap_or(all.len());
        all.insert(at, entry("graph", "wrapt-graph", "crates/platform/graph"));
    }
    if !all.iter().any(|e| e.contains("crate = \"wrapt-events\"")) {
        let at = all
            .iter()
            .rposition(|e| e.contains("path = \"crates/platform/"))
            .map_or(all.len(), |i| i + 1);
        all.insert(at, EVENTS_ENTRY.to_string());
        all.insert(at + 1, AUDIT_ENTRY.to_string());
    }
    f.write(MIGRATORS, &all.join("\n"));
}

// ---- the fixture itself ----

#[test]
fn the_fixture_workspace_passes_every_migration_rule() {
    assert_clean(&Fixture::new());
}

#[test]
fn no_migrators_file_is_fine_when_no_crate_has_migrations() {
    let f = Fixture::new();
    for dir in [TASKS, NOTES] {
        f.remove_file(&format!("{dir}/sqlx.toml"));
        f.remove_dir(&format!("{dir}/migrations"));
    }
    f.remove_dir(&format!("{TASKS}/.sqlx"));
    f.remove_file("crates/platform/graph/sqlx.toml");
    f.remove_dir("crates/platform/graph/migrations");
    f.remove_file("crates/platform/events/sqlx.toml");
    f.remove_dir("crates/platform/events/migrations");
    f.remove_dir("crates/platform/events/migrations-audit");
    f.remove_file(MIGRATORS);
    assert_clean(&f);
}

// ---- rule 1: listing ----

#[test]
fn a_migrating_crate_missing_from_the_file_fails() {
    let f = Fixture::new();
    f.replace(MIGRATORS, NOTES_ENTRY, "");
    assert_one(
        &f,
        "wrapt-notes has sqlx.toml or migrations/ but is not listed in \
         crates/platform/db/migrators.toml",
    );
}

#[test]
fn a_missing_migrators_file_fails_for_each_migrating_crate() {
    let f = Fixture::new();
    f.remove_file(MIGRATORS);
    let v = violations(&f);
    assert_eq!(v.len(), 4, "{v:?}");
    assert!(v.iter().all(|l| l.contains("does not exist")), "{v:?}");
}

#[test]
fn an_entry_for_an_unknown_crate_fails() {
    let f = Fixture::new();
    f.replace(
        MIGRATORS,
        "crate = \"wrapt-notes\"",
        "crate = \"wrapt-nope\"",
    );
    assert_has(
        &f,
        "migrators.toml entry wrapt-nope is not a workspace member",
    );
}

#[test]
fn an_entry_with_the_wrong_path_fails() {
    let f = Fixture::new();
    f.replace(
        MIGRATORS,
        "path = \"crates/modules/notes/impl\"",
        "path = \"crates/modules/notes/api\"",
    );
    assert_one(
        &f,
        "migrators.toml entry wrapt-notes has path crates/modules/notes/api but the crate \
         lives in crates/modules/notes/impl",
    );
}

#[test]
fn a_repeated_schema_or_crate_fails() {
    let f = Fixture::new();
    f.replace(MIGRATORS, "schema = \"notes\"", "schema = \"tasks\"");
    assert_has(&f, "lists schema tasks more than once");

    let f = Fixture::new();
    f.replace(
        MIGRATORS,
        "crate = \"wrapt-notes\"",
        "crate = \"wrapt-tasks\"",
    );
    assert_has(
        &f,
        "lists crate wrapt-tasks with 2 entries that use the default",
    );
}

#[test]
fn unknown_keys_and_unparsable_files_fail() {
    let f = Fixture::new();
    f.replace(
        MIGRATORS,
        "path = \"crates/modules/notes/impl\"",
        "path = \"crates/modules/notes/impl\"\nextra = 1",
    );
    assert_has(&f, "unknown key extra");
    let f = Fixture::new();
    f.write(MIGRATORS, "[[migrator]\n");
    assert_has(&f, "migrators.toml does not parse");
}

#[test]
fn delegates_is_a_known_key() {
    // `cargo xtask plugin-migrations` writes it on a foundation's entry (ADR-0126 section 2);
    // plugin-check judges its value, this check only knows the key.
    let f = Fixture::new();
    f.replace(
        MIGRATORS,
        "path = \"crates/modules/notes/impl\"",
        "path = \"crates/modules/notes/impl\"\ndelegates = [\"tasks\"]",
    );
    assert!(
        violations(&f).iter().all(|l| !l.contains("unknown key")),
        "{:?}",
        violations(&f)
    );
}

// ---- retired schemas (ADR-0003, "Retiring a schema") ----

const NOTES_PATH_LINE: &str = "path = \"crates/modules/notes/impl\"";

fn with_retired(f: &Fixture, retired: &str) {
    f.replace(
        MIGRATORS,
        NOTES_PATH_LINE,
        &format!("{NOTES_PATH_LINE}\n\n{retired}"),
    );
}

fn retired(schema: &str, extra: &str) -> String {
    format!("[[retired]]\nschema = \"{schema}\"\n{extra}")
}

#[test]
fn a_retired_schema_with_a_reason_passes() {
    let f = Fixture::new();
    with_retired(&f, &retired("fx_gone", "reason = \"Removed in a test.\"\n"));
    assert_clean(&f);
}

#[test]
fn a_retired_schema_that_is_also_live_fails() {
    let f = Fixture::new();
    with_retired(&f, &retired("notes", "reason = \"x\"\n"));
    assert_has(&f, "schema notes is both a live [[migrator]] and retired");
}

#[test]
fn a_retired_entry_needs_a_reason_and_known_keys() {
    let f = Fixture::new();
    with_retired(&f, &retired("fx_gone", ""));
    assert_has(&f, "needs string keys schema and reason");
    let f = Fixture::new();
    with_retired(&f, &retired("fx_gone", "reason = \"  \"\n"));
    assert_has(&f, "retired schema fx_gone needs a non-empty reason");
    let f = Fixture::new();
    with_retired(&f, &retired("fx_gone", "reason = \"x\"\nextra = 1\n"));
    assert_has(&f, "unknown key extra");
}

#[test]
fn a_retired_schema_must_be_valid_and_listed_once() {
    let f = Fixture::new();
    with_retired(&f, &retired("Bad-Name", "reason = \"x\"\n"));
    assert_has(&f, "retired schema Bad-Name is invalid");
    let f = Fixture::new();
    let twice = format!(
        "{}\n{}",
        retired("fx_gone", "reason = \"x\"\n"),
        retired("fx_gone", "reason = \"y\"\n")
    );
    with_retired(&f, &twice);
    assert_has(&f, "lists retired schema fx_gone more than once");
}

#[test]
fn a_crate_that_still_declares_a_retired_schema_fails() {
    let f = Fixture::new();
    with_retired(&f, &retired("fx_foo", "reason = \"x\"\n"));
    add_fixture_crate(&f, "fx_foo");
    assert_has(&f, "still declares retired schema fx_foo");
}

// ---- rule 2: schema names ----

#[test]
fn fx_prefix_is_reserved_for_fixture_crates_both_ways() {
    let f = Fixture::new();
    f.replace(MIGRATORS, "schema = \"tasks\"", "schema = \"fx_tasks\"");
    assert_has(
        &f,
        "wrapt-tasks schema fx_tasks starts with fx_, which is reserved for fixture crates",
    );

    let f = Fixture::new();
    add_fixture_crate(&f, "widgets");
    f.append(
        MIGRATORS,
        &format!(
            "\n{}",
            entry("widgets", "wrapt-fixture-foo", "crates/fixtures/foo")
        ),
    );
    assert_has(&f, "wrapt-fixture-foo schema widgets must start with fx_");

    let f = Fixture::new();
    add_fixture_crate(&f, "fx_widgets");
    f.append(
        MIGRATORS,
        &format!(
            "\n{}",
            entry("fx_widgets", "wrapt-fixture-foo", "crates/fixtures/foo")
        ),
    );
    assert_clean(&f);
}

#[rstest]
#[case("migrator")]
#[case("app")]
#[case("public")]
#[case("pg_thing")]
#[case("Notes")]
#[case("1notes")]
#[case("no-tes")]
fn invalid_or_reserved_schema_names_fail(#[case] schema: &str) {
    let f = Fixture::new();
    f.replace(
        MIGRATORS,
        "schema = \"notes\"",
        &format!("schema = \"{schema}\""),
    );
    assert_has(&f, &format!("wrapt-notes schema {schema} is invalid"));
}

#[test]
fn a_schema_name_of_56_bytes_is_too_long() {
    let f = Fixture::new();
    let long = "a".repeat(56);
    f.replace(
        MIGRATORS,
        "schema = \"notes\"",
        &format!("schema = \"{long}\""),
    );
    assert_has(&f, "is invalid: longer than 55 bytes");
}

#[test]
fn platform_crates_must_use_a_schema_from_the_adr_list() {
    let f = Fixture::new();
    add_platform(&f, "identity", "ident");
    set_migrators(
        &f,
        &[
            entry("ident", "wrapt-identity", "crates/platform/identity"),
            TASKS_ENTRY.to_string(),
            NOTES_ENTRY.trim_start().to_string(),
        ],
    );
    assert_has(
        &f,
        "wrapt-identity schema ident is not a platform schema; platform crates own one of: \
         identity, graph, events, audit, jobs, settings, api",
    );

    let f = Fixture::new();
    add_platform(&f, "identity", "identity");
    set_migrators(
        &f,
        &[
            entry("identity", "wrapt-identity", "crates/platform/identity"),
            TASKS_ENTRY.to_string(),
            NOTES_ENTRY.trim_start().to_string(),
        ],
    );
    assert_clean(&f);
}

// ---- rule 3: order ----

fn swap_tasks_and_notes(f: &Fixture) {
    set_migrators(
        f,
        &[
            NOTES_ENTRY.trim_start().to_string(),
            TASKS_ENTRY.to_string(),
        ],
    );
}

#[test]
fn a_module_listed_before_one_its_api_depends_on_fails() {
    let f = Fixture::new();
    swap_tasks_and_notes(&f);
    assert_clean(&f); // notes-api does not depend on tasks-api yet
    f.replace(
        "crates/modules/notes/api/Cargo.toml",
        "[lints]",
        "wrapt-tasks-api = { path = \"../../tasks/api\" }\n\n[lints]",
    );
    assert_one(
        &f,
        "migrators.toml lists wrapt-notes before wrapt-tasks, but wrapt-notes-api depends \
         on wrapt-tasks-api. List wrapt-tasks first",
    );
    // The declared order tasks, notes is the valid one.
    let f2 = Fixture::new();
    f2.replace(
        "crates/modules/notes/api/Cargo.toml",
        "[lints]",
        "wrapt-tasks-api = { path = \"../../tasks/api\" }\n\n[lints]",
    );
    assert_clean(&f2);
}

#[test]
fn a_transitive_api_dependency_counts() {
    let f = Fixture::new();
    f.add_crate(
        "crates/modules/meetings/api",
        "wrapt-meetings-api",
        "\n[dependencies]\nwrapt-notes-api = { path = \"../../notes/api\" }\n",
    );
    f.add_crate("crates/modules/meetings/impl", "wrapt-meetings", "");
    f.add_member("crates/modules/meetings/api");
    f.add_member("crates/modules/meetings/impl");
    f.write(
        "crates/modules/meetings/impl/sqlx.toml",
        &sqlx_toml("meetings"),
    );
    f.write(
        "crates/modules/meetings/impl/migrations/20261021000001_init.sql",
        "SET lock_timeout = '5s';\nCREATE TABLE meetings.m (id uuid PRIMARY KEY);\n",
    );
    f.replace(
        "crates/modules/notes/api/Cargo.toml",
        "[lints]",
        "wrapt-tasks-api = { path = \"../../tasks/api\" }\n\n[lints]",
    );
    // meetings-api -> notes-api -> tasks-api; meetings listed first.
    set_migrators(
        &f,
        &[
            entry("meetings", "wrapt-meetings", "crates/modules/meetings/impl"),
            TASKS_ENTRY.to_string(),
            NOTES_ENTRY.trim_start().to_string(),
        ],
    );
    assert_has(
        &f,
        "lists wrapt-meetings before wrapt-tasks, but wrapt-meetings-api depends on wrapt-tasks-api",
    );
}

#[test]
fn a_fixture_listed_before_a_module_fails() {
    let f = Fixture::new();
    add_fixture_crate(&f, "fx_foo");
    set_migrators(
        &f,
        &[
            entry("fx_foo", "wrapt-fixture-foo", "crates/fixtures/foo"),
            TASKS_ENTRY.to_string(),
            NOTES_ENTRY.trim_start().to_string(),
        ],
    );
    assert_has(
        &f,
        "migrators.toml lists wrapt-tasks (module) after wrapt-fixture-foo (fixture); the \
         order is platform, service, module, fixture",
    );
}

#[test]
fn platform_crates_run_before_modules_in_adr_order() {
    let ident = entry("identity", "wrapt-identity", "crates/platform/identity");
    let graph = entry("graph", "wrapt-graph", "crates/platform/graph");
    let modules = [
        TASKS_ENTRY.to_string(),
        NOTES_ENTRY.trim_start().to_string(),
    ];

    let f = Fixture::new();
    add_platform(&f, "identity", "identity");
    set_migrators(
        &f,
        &[vec![ident.clone(), graph.clone()], modules.to_vec()].concat(),
    );
    assert_clean(&f);

    set_migrators(
        &f,
        &[vec![graph.clone(), ident.clone()], modules.to_vec()].concat(),
    );
    assert_one(
        &f,
        "migrators.toml lists wrapt-identity (schema identity) after wrapt-graph (schema \
         graph); platform schemas run in ADR-0003 order: identity, graph, events, audit, jobs, \
         settings, api",
    );

    set_migrators(&f, &[modules.to_vec(), vec![ident, graph]].concat());
    assert_has(&f, "(platform) after wrapt-tasks (module)");
}

// ---- rule 4: sqlx.toml ----

#[rstest]
#[case(
    "table-name = \"tasks._sqlx_migrations\"",
    "table-name = \"tasks.migrations\"",
    "table-name must be \"tasks._sqlx_migrations\""
)]
#[case(
    "table-name = \"tasks._sqlx_migrations\"\n",
    "",
    "table-name must be \"tasks._sqlx_migrations\""
)]
#[case(
    "migrations-dir = \"migrations\"",
    "migrations-dir = \"sql\"",
    "migrations-dir must be \"migrations\""
)]
#[case(
    "migration-type = \"simple\"",
    "migration-type = \"reversible\"",
    "[migrate.defaults] migration-type must be \"simple\""
)]
#[case(
    "migration-versioning = \"timestamp\"",
    "migration-versioning = \"sequential\"",
    "[migrate.defaults] migration-versioning must be \"timestamp\""
)]
#[case(
    "'TIMESTAMPTZ' = \"wrapt_core::time::Timestamp\"",
    "'TIMESTAMPTZ' = \"chrono::DateTime\"",
    "[macros.type-overrides] 'TIMESTAMPTZ' must be \"wrapt_core::time::Timestamp\""
)]
#[case(
    "'DATE' = \"wrapt_core::time::Date\"\n",
    "",
    "[macros.type-overrides] 'DATE' must be \"wrapt_core::time::Date\""
)]
#[case(
    "migrations-dir = \"migrations\"",
    "migrations-dir = \"migrations\"\ncreate-schemas = true",
    "create-schemas is not allowed"
)]
#[case(
    "migrations-dir = \"migrations\"",
    "migrations-dir = \"migrations\"\nignored-chars = [\"\\r\"]",
    "ignored-chars is not allowed"
)]
fn sqlx_toml_rules(#[case] from: &str, #[case] to: &str, #[case] expected: &str) {
    let f = Fixture::new();
    f.replace(TASKS_SQLX, from, to);
    assert_one(&f, &format!("wrapt-tasks sqlx.toml: {expected}"));
}

#[test]
fn extra_macros_tables_are_allowed() {
    let f = Fixture::new();
    f.append(
        TASKS_SQLX,
        "\n[macros.table-overrides.'tasks.task']\n'id' = \"wrapt_core::id::UserId\"\n",
    );
    assert_clean(&f);
}

#[test]
fn a_missing_or_broken_sqlx_toml_fails() {
    let f = Fixture::new();
    f.remove_file(TASKS_SQLX);
    assert_one(
        &f,
        "wrapt-tasks is listed in migrators.toml but has no sqlx.toml",
    );
    let f = Fixture::new();
    f.write(TASKS_SQLX, "[migrate\n");
    assert_one(&f, "wrapt-tasks sqlx.toml: does not parse: ");
}

// ---- rule 5: files ----

#[rstest]
#[case("20261021000002_Bad.sql", "name must match")]
#[case("2026102100002_short.sql", "name must match")]
#[case("20261021000002.sql", "name must match")]
#[case("20261021000002_more.txt", "name must match")]
#[case(
    "20261021000002_more.up.sql",
    "reversible migrations (.up.sql/.down.sql) are not used"
)]
#[case(
    "20261021000002_more.down.sql",
    "reversible migrations (.up.sql/.down.sql) are not used"
)]
fn migration_file_names(#[case] name: &str, #[case] expected: &str) {
    let f = Fixture::new();
    f.write(
        &format!("{TASKS}/migrations/{name}"),
        "SET lock_timeout = '5s';\nCREATE TABLE tasks.x (id int);\n",
    );
    assert_has(&f, &format!("wrapt-tasks migrations/{name}: {expected}"));
}

#[test]
fn a_duplicate_version_fails_and_a_distinct_one_passes() {
    let f = Fixture::new();
    f.write(
        &format!("{TASKS}/migrations/20261021000001_other.sql"),
        "SET lock_timeout = '5s';\nCREATE TABLE tasks.x (id int);\n",
    );
    assert_one(
        &f,
        "wrapt-tasks migrations/: version 20261021000001 is used by \
         20261021000001_create_task.sql and 20261021000001_other.sql",
    );
    let f = Fixture::new();
    f.write(
        SECOND,
        "SET lock_timeout = '5s';\nCREATE TABLE tasks.x (id int);\n",
    );
    assert_clean(&f);
}

// ---- rules 6 to 8: migration contents ----

const NO_TX_HEADER: &str = "-- no-transaction\n-- squawk-disable-assume-in-transaction\n\
                            -- squawk-ignore-file require-lock-timeout, require-statement-timeout\n";

fn migration_error(sql: &str, needle: &str) {
    let f = Fixture::new();
    f.write(SECOND, sql);
    let prefix = "error: wrapt-tasks migrations/20261021000002_more.sql: ";
    let v = violations(&f);
    assert!(
        v.iter()
            .any(|l| l.starts_with(prefix) && l.contains(needle)),
        "{needle:?} not in {v:?}"
    );
}

fn migration_ok(sql: &str) {
    let f = Fixture::new();
    f.write(SECOND, sql);
    assert_clean(&f);
}

#[rstest]
#[case(
    "CREATE TABLE tasks.x (id int);",
    "the first statement is CREATE TABLE, not SET lock_timeout"
)]
#[case(
    "CREATE TABLE tasks.x (id int);\nSET lock_timeout = '5s';",
    "the first statement is CREATE TABLE"
)]
#[case("-- only a comment\n", "the file contains no statement")]
fn header_violations(#[case] sql: &str, #[case] expected: &str) {
    migration_error(sql, expected);
}

#[test]
fn valid_headers_pass() {
    migration_ok("SET LOCAL lock_timeout = '5s';\nCREATE TABLE tasks.x (id int);\n");
    migration_ok(&format!(
        "{NO_TX_HEADER}CREATE INDEX CONCURRENTLY x_idx ON tasks.task (title);\n"
    ));
}

#[rstest]
#[case(&format!("{NO_TX_HEADER}SET lock_timeout = '5s';\nCREATE INDEX CONCURRENTLY i ON tasks.task (title);"), "must not contain SET")]
#[case(&format!("{NO_TX_HEADER}CREATE INDEX CONCURRENTLY i ON tasks.task (title);\nCREATE INDEX CONCURRENTLY j ON tasks.task (id);"), "exactly one statement, found 2")]
#[case(&format!("\n{NO_TX_HEADER}CREATE INDEX CONCURRENTLY i ON tasks.task (title);"), "must be at byte 0")]
#[case(
    "SET lock_timeout = '5s';\n-- no-transaction\nCREATE TABLE tasks.x (id int);",
    "must be at byte 0"
)]
#[case(
    "-- no-transaction\nCREATE INDEX CONCURRENTLY i ON tasks.task (title);",
    "needs the comment line `-- squawk-disable-assume-in-transaction`"
)]
#[case(
    "-- no-transaction\n-- squawk-disable-assume-in-transaction\nCREATE INDEX CONCURRENTLY i ON tasks.task (title);",
    "needs the comment line `-- squawk-ignore-file"
)]
fn no_transaction_violations(#[case] sql: &str, #[case] expected: &str) {
    migration_error(sql, expected);
}

#[rstest]
#[case(
    "CREATE TYPE tasks.st AS ENUM ('a');",
    "CREATE TYPE ... AS ENUM is not allowed in migrations: ADR-0003 requires text + CHECK"
)]
#[case(
    "ALTER TYPE tasks.st ADD VALUE 'b';",
    "ALTER TYPE ... ADD VALUE is not allowed in migrations"
)]
#[case("CREATE SCHEMA tasks;", "CREATE SCHEMA is not allowed in migrations")]
#[case(
    "CREATE ROLE bob;",
    "role or membership statement is not allowed in migrations"
)]
#[case(
    "GRANT SELECT ON tasks.task TO bob;",
    "GRANT/REVOKE is not allowed in migrations"
)]
#[case(
    "CREATE EXTENSION pgcrypto;",
    "extension statement is not allowed in migrations"
)]
#[case(
    "ALTER DEFAULT PRIVILEGES IN SCHEMA tasks GRANT SELECT ON TABLES TO bob;",
    "ALTER DEFAULT PRIVILEGES is not allowed in migrations"
)]
#[case(
    "ALTER TABLE tasks.task OWNER TO bob;",
    "OWNER TO is not allowed in migrations"
)]
#[case(
    "SET search_path = tasks;",
    "SET search_path is not allowed in migrations"
)]
#[case("DO $$ BEGIN END $$;", "DO is not allowed in migrations")]
#[case(
    "CREATE FUNCTION tasks.f() RETURNS int LANGUAGE sql AS 'select 1';",
    "CREATE FUNCTION/PROCEDURE is not allowed in migrations"
)]
#[case(
    "CREATE TRIGGER t BEFORE INSERT ON tasks.task FOR EACH ROW EXECUTE FUNCTION tasks.f();",
    "CREATE TRIGGER is not allowed in migrations"
)]
#[case("COPY tasks.task FROM STDIN;", "COPY is not allowed in migrations")]
fn forbidden_statement_kinds(#[case] stmt: &str, #[case] expected: &str) {
    migration_error(&format!("SET lock_timeout = '5s';\n{stmt}\n"), expected);
}

#[rstest]
#[case(
    "CREATE TABLE tasks.x AS SELECT * FROM notes.note;",
    "reference to notes.note crosses schemas: this crate may use only schema tasks"
)]
#[case(
    "INSERT INTO tasks.task (id, title) SELECT id, title FROM notes.note;",
    "reference to notes.note crosses schemas"
)]
#[case(
    "CREATE INDEX x_idx ON notes.note (title);",
    "reference to notes.note crosses schemas"
)]
#[case("CREATE SEQUENCE notes.s;", "reference to notes.s crosses schemas")]
#[case("CREATE DOMAIN notes.d AS text;", "domain notes.d crosses schemas")]
#[case(
    "CREATE TYPE notes.pair AS (a int);",
    "reference to notes.pair crosses schemas"
)]
#[case(
    "ALTER TABLE tasks.task ADD COLUMN c notes.d;",
    "type notes.d crosses schemas"
)]
#[case(
    "COMMENT ON COLUMN notes.note.title IS 'x';",
    "object notes.note.title crosses schemas"
)]
#[case(
    "CREATE SEQUENCE tasks.s OWNED BY notes.note.id;",
    "OWNED BY target notes.note.id crosses schemas"
)]
#[case(
    "CREATE TABLE x (id int);",
    "unqualified relation x: qualify it as tasks.x"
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
    "SELECT nextval(title) FROM tasks.task;",
    "nextval() must take a string literal"
)]
#[case(
    "SELECT set_config('role', 'x', false);",
    "function set_config() runs SQL or changes session or security state"
)]
#[case("SELECT pg_advisory_lock(1);", "function pg_advisory_lock() runs SQL")]
fn ownership_violations(#[case] stmt: &str, #[case] expected: &str) {
    migration_error(&format!("SET lock_timeout = '5s';\n{stmt}\n"), expected);
}

#[rstest]
#[case(
    "WITH c AS (SELECT 1 AS n) INSERT INTO tasks.task (id, title) SELECT gen_random_uuid(), n::text FROM c;"
)]
#[case("SELECT nextval('tasks.seq');")]
#[case(
    "CREATE TABLE tasks.x (id uuid PRIMARY KEY, u uuid REFERENCES identity.\"user\" (id), e uuid REFERENCES graph.entity (id));"
)]
#[case("CREATE SEQUENCE tasks.s OWNED BY tasks.task.id;")]
fn ownership_passes(#[case] stmt: &str) {
    migration_ok(&format!("SET lock_timeout = '5s';\n{stmt}\n"));
}

#[rstest]
#[case(
    "CREATE TABLE tasks.x (u uuid REFERENCES identity.\"user\" (email));",
    "foreign key to identity.user must reference exactly (id)"
)]
#[case(
    "CREATE TABLE tasks.x (u uuid REFERENCES notes.note (id));",
    "foreign key to notes.note crosses schemas"
)]
#[case(
    "INSERT INTO identity.\"user\" (id) VALUES (gen_random_uuid());",
    "reference to identity.user crosses schemas"
)]
fn foreign_key_violations(#[case] stmt: &str, #[case] expected: &str) {
    migration_error(&format!("SET lock_timeout = '5s';\n{stmt}\n"), expected);
}

#[test]
fn a_parse_error_names_the_parser_message() {
    migration_error(
        "SET lock_timeout = '5s';\nCREATE TABEL tasks.x (id int);\n",
        "SQL does not parse: ",
    );
}

// ---- rule 9: .sqlx ----

fn write_query(f: &Fixture, query: &str) {
    f.write(
        QUERY,
        &format!(
            "{{\"db_name\":\"PostgreSQL\",\"query\":{query:?},\"describe\":{{}},\"hash\":\"0a1b\"}}"
        ),
    );
}

#[test]
fn sqlx_queries_may_use_the_own_schema_only() {
    let f = Fixture::new();
    write_query(&f, "select id from notes.note where id = $1");
    assert_one(
        &f,
        "wrapt-tasks .sqlx/query-0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9.json: \
         reference to notes.note crosses schemas: this crate may use only schema tasks",
    );
    write_query(
        &f,
        "update tasks.task set title = $2 where id = $1 returning version",
    );
    assert_clean(&f);
}

#[test]
fn sqlx_queries_must_parse_and_be_dml() {
    let f = Fixture::new();
    write_query(&f, "selec id from tasks.task");
    assert_has(&f, "query does not parse: ");
    write_query(&f, "create table tasks.t (id int)");
    assert_has(
        &f,
        "query must be a SELECT, INSERT, UPDATE, DELETE or MERGE, found CREATE",
    );
    f.write(QUERY, "not json");
    assert_has(&f, "is not valid JSON");
    f.write(QUERY, "{\"db_name\":\"PostgreSQL\"}");
    assert_has(&f, "has no \"query\" string");
}

#[test]
fn platform_crates_may_query_any_platform_schema() {
    let f = Fixture::new();
    add_platform(&f, "identity", "identity");
    set_migrators(
        &f,
        &[
            entry("identity", "wrapt-identity", "crates/platform/identity"),
            TASKS_ENTRY.to_string(),
            NOTES_ENTRY.trim_start().to_string(),
        ],
    );
    f.write(
        "crates/platform/identity/.sqlx/query-ab.json",
        "{\"query\":\"select * from graph.entity e, identity.t\"}",
    );
    assert_clean(&f);
    f.write(
        "crates/platform/identity/.sqlx/query-ab.json",
        "{\"query\":\"select * from tasks.task\"}",
    );
    assert_has(
        &f,
        "reference to tasks.task crosses schemas: this crate may use only schemas",
    );
}

#[test]
fn committed_queries_of_a_crate_that_owns_no_schema_fail() {
    let f = Fixture::new();
    f.remove_file(&format!("{TASKS}/sqlx.toml"));
    f.remove_dir(&format!("{TASKS}/migrations"));
    f.replace(MIGRATORS, TASKS_ENTRY, "");
    write_query(&f, "select id from notes.note where id = $1");
    assert_one(
        &f,
        "wrapt-tasks has committed sqlx queries but owns no schema: list it in \
         crates/platform/db/migrators.toml with its schema, or remove the queries",
    );
    // Without queries the crate is simply not a migrating crate.
    f.remove_dir(&format!("{TASKS}/.sqlx"));
    assert_clean(&f);
}

#[test]
fn a_platform_crate_without_migrations_may_query_platform_schemas() {
    let f = Fixture::new();
    f.add_crate("crates/platform/identity", "wrapt-identity", "");
    f.add_member("crates/platform/identity");
    f.write(
        "crates/platform/identity/.sqlx/query-ab.json",
        "{\"query\":\"select * from graph.entity\"}",
    );
    assert_clean(&f);
    f.write(
        "crates/platform/identity/.sqlx/query-ab.json",
        "{\"query\":\"select * from tasks.task\"}",
    );
    assert_has(&f, "reference to tasks.task crosses schemas");
}

// ---- derived grants (KR4 plan D4): admissibility and completeness ----

const GRAPH_GRANTS: &str = "crates/platform/graph/grants.toml";
const GRAPH_MIGRATION: &str = "crates/platform/graph/migrations/20261021000001_create_graph.sql";
const TASKS_GRANTS: &str = "crates/modules/tasks/impl/migrations/20261021000050_graph_grants.sql";
const EXTRA: &str = "crates/modules/tasks/impl/migrations/20261021000060_extra_grant.sql";

/// A tasks migration holding one extra statement after the header.
fn extra(f: &Fixture, stmt: &str) {
    f.write(
        EXTRA,
        &format!("SET lock_timeout = '5s';\nSET statement_timeout = '60s';\n\n{stmt}\n"),
    );
}

#[test]
fn the_fixture_grants_are_complete_and_graph_has_a_grants_file() {
    let f = Fixture::new();
    assert!(f.read(GRAPH_GRANTS).contains("graph.key_seq_*"));
    assert_clean(&f);
}

#[rstest]
#[case("GRANT USAGE ON SCHEMA graph TO harness_tasks;")]
#[case("GRANT SELECT, INSERT ON graph.entity TO harness_tasks;")]
#[case("GRANT SELECT ON TABLE graph.entity TO harness_tasks;")]
#[case("GRANT USAGE ON SEQUENCE graph.key_seq_t TO harness_tasks;")]
#[case("GRANT USAGE ON SEQUENCE graph.key_seq_th TO harness_tasks;")]
fn admissible_grants_pass_both_the_statement_list_and_the_ownership_walk(#[case] stmt: &str) {
    let f = Fixture::new();
    extra(&f, stmt);
    assert_clean(&f);
}

#[rstest]
#[case(
    "GRANT CREATE ON SCHEMA graph TO harness_tasks;",
    "CREATE on schema graph is not in"
)]
#[case(
    "GRANT USAGE ON SCHEMA notes TO harness_tasks;",
    "schema notes is not listed in any platform grants.toml (listed: graph)"
)]
#[case(
    "GRANT DELETE ON graph.entity TO harness_tasks;",
    "DELETE on graph.entity is not in crates/platform/graph/grants.toml, which lists only SELECT, INSERT, UPDATE"
)]
#[case(
    "GRANT SELECT ON graph.entity TO harness_notes;",
    "the only grantee is harness_tasks (this crate's own role), not harness_notes"
)]
#[case(
    "GRANT SELECT ON graph.entity TO harness_tasks, bob;",
    "not harness_tasks, bob"
)]
#[case(
    "GRANT SELECT ON graph.entity TO harness_tasks WITH GRANT OPTION;",
    "WITH GRANT OPTION"
)]
#[case(
    "GRANT ALL ON graph.link TO harness_tasks;",
    "GRANT ALL [PRIVILEGES] is not allowed"
)]
#[case(
    "GRANT ALL PRIVILEGES ON graph.link TO harness_tasks;",
    "GRANT ALL [PRIVILEGES] is not allowed"
)]
#[case(
    "GRANT SELECT (id) ON graph.entity TO harness_tasks;",
    "GRANT on columns is not allowed"
)]
#[case(
    "GRANT SELECT ON ALL TABLES IN SCHEMA graph TO harness_tasks;",
    "ON ALL ... IN SCHEMA"
)]
#[case(
    "GRANT USAGE ON ALL SEQUENCES IN SCHEMA graph TO harness_tasks;",
    "ON ALL ... IN SCHEMA"
)]
#[case(
    "GRANT SELECT ON graph.unlisted TO harness_tasks;",
    "table graph.unlisted is not listed in any platform grants.toml"
)]
#[case(
    "GRANT SELECT ON notes.note TO harness_tasks;",
    "table notes.note is not listed in any platform grants.toml"
)]
#[case(
    "GRANT SELECT ON tasks.task TO harness_tasks;",
    "table tasks.task is not listed in any platform grants.toml"
)]
#[case(
    "GRANT UPDATE ON SEQUENCE graph.key_seq_t TO harness_tasks;",
    "UPDATE on graph.key_seq_t is not in"
)]
#[case(
    "GRANT USAGE ON SEQUENCE graph.other TO harness_tasks;",
    "no platform grants.toml has a sequence pattern matching graph.other"
)]
#[case(
    "REVOKE SELECT ON graph.entity FROM harness_tasks;",
    "REVOKE is never allowed"
)]
#[case(
    "GRANT harness_tasks TO bob;",
    "role or membership statement is not allowed in migrations"
)]
#[case(
    "ALTER DEFAULT PRIVILEGES IN SCHEMA tasks GRANT SELECT ON TABLES TO bob;",
    "ALTER DEFAULT PRIVILEGES is not allowed in migrations"
)]
fn inadmissible_grants_fail_with_the_reason(#[case] stmt: &str, #[case] needle: &str) {
    let f = Fixture::new();
    extra(&f, stmt);
    assert_has(&f, needle);
    if !stmt.starts_with("GRANT harness") && !stmt.starts_with("ALTER") {
        assert_has(&f, "GRANT/REVOKE is not allowed in migrations");
        assert_has(&f, "cargo xtask new-grants");
    }
}

#[test]
fn a_no_transaction_file_may_not_hold_even_an_admissible_grant() {
    migration_error(
        &format!("{NO_TX_HEADER}GRANT SELECT ON graph.entity TO harness_tasks;\n"),
        "GRANT/REVOKE is not allowed in migrations",
    );
}

#[test]
fn a_platform_crate_may_not_grant_even_a_listed_object() {
    let f = Fixture::new();
    f.append(
        GRAPH_MIGRATION,
        "GRANT SELECT ON graph.entity TO harness_graph;\n",
    );
    assert_has(
        &f,
        "wrapt-graph migrations/20261021000001_create_graph.sql: GRANT/REVOKE is not allowed in migrations",
    );
    assert_has(&f, "cargo xtask new-grants");
}

#[test]
fn a_grant_with_a_listed_object_still_goes_through_the_ownership_walk() {
    let f = Fixture::new();
    // The granted object may cross schemas; nothing else in the statement or file may.
    extra(
        &f,
        "GRANT SELECT ON graph.entity TO harness_tasks;\nCREATE TABLE notes.x (id int);",
    );
    let v = violations(&f);
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].contains("reference to notes.x crosses schemas"),
        "{v:?}"
    );
}

#[test]
fn a_malformed_grants_file_is_a_violation_naming_the_file() {
    let f = Fixture::new();
    f.write(GRAPH_GRANTS, "[[schema\n");
    assert_has(
        &f,
        "error: crates/platform/graph/grants.toml: does not parse",
    );
    f.write(
        GRAPH_GRANTS,
        "[[schema]]\nname = \"graph\"\nprivileges = [\"CREATE\"]\n",
    );
    assert_has(
        &f,
        "error: crates/platform/graph/grants.toml: [[schema]] graph has privilege CREATE",
    );
    f.write(GRAPH_GRANTS, "[bogus]\nx = 1\n");
    assert_has(
        &f,
        "error: crates/platform/graph/grants.toml: the file has unknown key bogus",
    );
}

#[test]
fn a_workspace_without_a_grants_file_requires_nothing_and_admits_no_grant() {
    let f = Fixture::new();
    f.remove_file(GRAPH_GRANTS);
    f.remove_file(TASKS_GRANTS);
    f.remove_file("crates/modules/notes/impl/migrations/20261021000050_graph_grants.sql");
    assert_clean(&f);
    extra(&f, "GRANT USAGE ON SCHEMA graph TO harness_tasks;");
    assert_has(
        &f,
        "schema graph is not listed in any platform grants.toml (listed: none)",
    );
}

#[test]
fn tasks_missing_the_schema_entry_fails_naming_it() {
    let f = Fixture::new();
    f.replace(
        TASKS_GRANTS,
        "GRANT USAGE ON SCHEMA graph TO harness_tasks;\n",
        "",
    );
    assert_one(
        &f,
        "wrapt-tasks migrations grant only part of crates/platform/graph/grants.toml; \
         missing: USAGE on schema graph.",
    );
}

#[test]
fn tasks_missing_one_table_fails_naming_it() {
    let f = Fixture::new();
    f.replace(
        TASKS_GRANTS,
        "GRANT SELECT, INSERT, UPDATE, DELETE ON graph.link TO harness_tasks;\n",
        "",
    );
    assert_one(
        &f,
        "missing: DELETE on graph.link, INSERT on graph.link, SELECT on graph.link, \
         UPDATE on graph.link.",
    );
}

#[test]
fn tasks_missing_one_privilege_fails_naming_it() {
    let f = Fixture::new();
    f.replace(
        TASKS_GRANTS,
        "GRANT SELECT, INSERT, UPDATE ON graph.entity",
        "GRANT SELECT, INSERT ON graph.entity",
    );
    assert_one(&f, "missing: UPDATE on graph.entity.");
}

#[test]
fn a_module_crate_with_migrations_and_no_graph_grants_fails() {
    let f = Fixture::new();
    f.remove_file(TASKS_GRANTS);
    assert_one(
        &f,
        "wrapt-tasks migrations grant nothing from crates/platform/graph/grants.toml; every \
         module crate needs those grants to call the platform crate. Run `cargo xtask new-grants \
         --package wrapt-tasks`.",
    );
}

#[test]
fn a_module_crate_granting_only_a_sequence_still_has_to_grant_the_rest() {
    let f = Fixture::new();
    f.remove_file(TASKS_GRANTS);
    extra(
        &f,
        "GRANT USAGE ON SEQUENCE graph.key_seq_t TO harness_tasks;",
    );
    assert_has(
        &f,
        "wrapt-tasks migrations grant nothing from crates/platform/graph/grants.toml",
    );
}

#[test]
fn a_fixture_crate_with_no_graph_grants_passes_and_with_part_of_them_fails() {
    let f = Fixture::new();
    add_fixture_crate(&f, "fx_foo");
    f.append(
        MIGRATORS,
        &format!(
            "\n{}",
            entry("fx_foo", "wrapt-fixture-foo", "crates/fixtures/foo")
        ),
    );
    assert_clean(&f);
    f.write(
        "crates/fixtures/foo/migrations/20261021000002_grants.sql",
        "SET lock_timeout = '5s';\nGRANT USAGE ON SCHEMA graph TO harness_fx_foo;\n",
    );
    assert_has(
        &f,
        "wrapt-fixture-foo migrations grant only part of crates/platform/graph/grants.toml; missing: INSERT on graph.entity, SELECT on graph.entity",
    );
}

#[test]
fn grants_split_over_two_migrations_are_complete() {
    let f = Fixture::new();
    f.replace(
        TASKS_GRANTS,
        "GRANT SELECT, INSERT, UPDATE, DELETE ON graph.link TO harness_tasks;\n",
        "",
    );
    assert_has(&f, "missing: DELETE on graph.link");
    extra(
        &f,
        "GRANT SELECT, INSERT, UPDATE, DELETE ON graph.link TO harness_tasks;",
    );
    assert_clean(&f);
}

// ---- a crate that owns two schemas (ADR-0006 plan D1) ----

const EVENTS: &str = "crates/platform/events";
const EVENTS_FILE: &str = "crates/platform/events/migrations/20261021000001_create_events.sql";
const AUDIT_FILE: &str = "crates/platform/events/migrations-audit/20261021000002_create_audit.sql";
const EVENTS_QUERY: &str = "crates/platform/events/.sqlx/query-ab.json";

#[test]
fn the_two_schema_stub_passes_and_is_listed_with_its_keys() {
    let f = Fixture::new();
    assert_clean(&f);
    let entries = xtask::migrations::load_entries(f.root())
        .expect("loads")
        .expect("exists");
    let mine: Vec<_> = entries
        .iter()
        .filter(|e| e.krate == "wrapt-events")
        .map(|e| {
            (
                e.schema.as_str(),
                e.migrations.as_str(),
                e.privileges.as_str(),
            )
        })
        .collect();
    assert_eq!(
        mine,
        [
            ("events", "migrations", "dml"),
            ("audit", "migrations-audit", "append-only")
        ]
    );
}

#[test]
fn a_file_may_reference_only_the_schema_of_its_own_directory() {
    // migrations-audit/ is audit's: events.outbox is another schema.
    let f = Fixture::new();
    f.append(
        AUDIT_FILE,
        "\nALTER TABLE events.outbox ADD COLUMN x int;\n",
    );
    assert_has(
        &f,
        "wrapt-events migrations-audit/20261021000002_create_audit.sql: reference to \
         events.outbox crosses schemas: this crate may use only schema audit",
    );
    // migrations/ is events': audit.entry is another schema.
    let f = Fixture::new();
    f.append(EVENTS_FILE, "\nALTER TABLE audit.entry ADD COLUMN x int;\n");
    assert_has(
        &f,
        "wrapt-events migrations/20261021000001_create_events.sql: reference to audit.entry \
         crosses schemas: this crate may use only schema events",
    );
    // The foreign-key exception (graph.entity) is the same in every directory.
    let f = Fixture::new();
    f.append(
        AUDIT_FILE,
        "\nALTER TABLE audit.entry ADD COLUMN entity_id uuid REFERENCES graph.entity (id);\n",
    );
    assert_clean(&f);
}

#[test]
fn file_names_and_headers_are_checked_in_every_declared_directory() {
    let f = Fixture::new();
    f.write(
        &format!("{EVENTS}/migrations-audit/Create_More.sql"),
        "SET lock_timeout = '5s';\n",
    );
    assert_has(
        &f,
        "wrapt-events migrations-audit/Create_More.sql: name must match <14-digit UTC timestamp>_<slug>.sql",
    );
    let f = Fixture::new();
    f.write(
        &format!("{EVENTS}/migrations-audit/20261021000003_more.sql"),
        "CREATE TABLE audit.more (id uuid PRIMARY KEY);\n",
    );
    assert_has(
        &f,
        "wrapt-events migrations-audit/20261021000003_more.sql: ",
    );
    assert!(
        violations(&f)
            .iter()
            .any(|l| l.contains("lock_timeout") && l.contains("migrations-audit")),
        "{:?}",
        violations(&f)
    );
    // Reversible files too, and a duplicate version inside the directory.
    let f = Fixture::new();
    f.write(
        &format!("{EVENTS}/migrations-audit/20261021000002_dup.sql"),
        "SET lock_timeout = '5s';\n",
    );
    assert_has(
        &f,
        "wrapt-events migrations-audit/: version 20261021000002 is used by",
    );
}

#[test]
fn a_missing_second_directory_names_the_command_that_creates_it() {
    let f = Fixture::new();
    f.remove_dir(&format!("{EVENTS}/migrations-audit"));
    assert_one(
        &f,
        "wrapt-events is listed in migrators.toml for schema audit but has no \
         migrations-audit/ directory. Add the first migration with `cargo xtask new-migration \
         --package wrapt-events --schema audit <slug>`",
    );
}

#[test]
fn the_second_entry_follows_the_platform_order() {
    // audit before events
    let f = Fixture::new();
    set_migrators(
        &f,
        &[
            AUDIT_ENTRY.to_string(),
            EVENTS_ENTRY.to_string(),
            TASKS_ENTRY.to_string(),
            NOTES_ENTRY.trim_start().to_string(),
        ],
    );
    assert_has(
        &f,
        "migrators.toml lists wrapt-events (schema events) after wrapt-events (schema audit); \
         platform schemas run in ADR-0003 order",
    );
    // after the module crates
    let f = Fixture::new();
    set_migrators(
        &f,
        &[
            TASKS_ENTRY.to_string(),
            NOTES_ENTRY.trim_start().to_string(),
            EVENTS_ENTRY.to_string(),
            AUDIT_ENTRY.to_string(),
        ],
    );
    assert_has(&f, "(platform) after wrapt-tasks (module)");
}

#[test]
fn sqlx_toml_names_the_default_entrys_schema() {
    let f = Fixture::new();
    f.replace(
        &format!("{EVENTS}/sqlx.toml"),
        "events._sqlx_migrations",
        "audit._sqlx_migrations",
    );
    assert_one(
        &f,
        "wrapt-events sqlx.toml: table-name must be \"events._sqlx_migrations\"",
    );
}

#[rstest]
#[case::two_defaults(
    "migrations = \"migrations-audit\"\n",
    "",
    "with 2 entries that use the default"
)]
#[case::wrong_directory(
    "migrations = \"migrations-audit\"\n",
    "migrations = \"migrations-other\"\n",
    "uses migrations = \"migrations-other\"; a crate's second schema uses \"migrations-audit\""
)]
fn the_directory_rules_for_a_crate_listed_twice(
    #[case] from: &str,
    #[case] to: &str,
    #[case] expected: &str,
) {
    let f = Fixture::new();
    f.replace(MIGRATORS, from, to);
    assert_has(&f, expected);
}

#[test]
fn a_directory_used_twice_and_a_missing_default_fail() {
    let f = Fixture::new();
    // events moves to migrations-audit too: no default entry, and the directory repeats
    f.replace(
        MIGRATORS,
        "schema = \"events\"\ncrate = \"wrapt-events\"\npath = \"crates/platform/events\"\n",
        "schema = \"events\"\ncrate = \"wrapt-events\"\npath = \"crates/platform/events\"\n\
         migrations = \"migrations-audit\"\n",
    );
    assert_has(
        &f,
        "lists crate wrapt-events with 0 entries that use the default",
    );
    assert_has(
        &f,
        "lists crate wrapt-events twice with directory migrations-audit",
    );
}

#[test]
fn privileges_are_dml_or_append_only() {
    // append-only on a module crate is allowed
    let f = Fixture::new();
    f.replace(
        MIGRATORS,
        "path = \"crates/modules/notes/impl\"",
        "path = \"crates/modules/notes/impl\"\nprivileges = \"append-only\"",
    );
    assert_clean(&f);
    // an unknown value is not
    let f = Fixture::new();
    f.replace(
        MIGRATORS,
        "privileges = \"append-only\"",
        "privileges = \"read-only\"",
    );
    assert_has(
        &f,
        "privileges must be one of dml, append-only (found \"read-only\")",
    );
    // nor is a non-string
    let f = Fixture::new();
    f.replace(MIGRATORS, "privileges = \"append-only\"", "privileges = 1");
    assert_has(&f, "privileges must be a string");
}

fn write_events_query(f: &Fixture, query: &str) {
    f.write(EVENTS_QUERY, &format!("{{\"query\":{query:?}}}"));
}

#[test]
fn sqlx_queries_of_a_two_schema_crate_may_use_both_schemas() {
    let f = Fixture::new();
    write_events_query(
        &f,
        "insert into events.outbox (id) select id from audit.entry",
    );
    assert_clean(&f);
    // Another module's schema is still foreign. (A platform crate may use every platform
    // schema, so graph is allowed, as for any other platform crate.)
    write_events_query(&f, "select * from events.outbox o, tasks.task t");
    assert_has(&f, "reference to tasks.task crosses schemas");
}

// ---- grants.toml with several [[schema]] entries (ADR-0006 plan D4) ----

const EVENTS_GRANTS: &str = "[[schema]]\nname = \"events\"\nprivileges = [\"USAGE\"]\n\n\
    [[schema]]\nname = \"audit\"\nprivileges = [\"USAGE\"]\n\n\
    [[table]]\nname = \"events.outbox\"\nprivileges = [\"INSERT\"]\n\n\
    [[table]]\nname = \"audit.entry\"\nprivileges = [\"INSERT\"]\n";

const EVENTS_GRANT_SQL: &str = "GRANT USAGE ON SCHEMA events TO harness_tasks;\n\
    GRANT USAGE ON SCHEMA audit TO harness_tasks;\n\
    GRANT INSERT ON events.outbox TO harness_tasks;\n\
    GRANT INSERT ON audit.entry TO harness_tasks;\n";

#[test]
fn a_grants_file_with_two_schema_entries_parses_and_its_grants_are_admissible() {
    let f = Fixture::new();
    f.write(&format!("{EVENTS}/grants.toml"), EVENTS_GRANTS);
    for (dir, role) in [
        ("crates/modules/tasks/impl", "harness_tasks"),
        ("crates/modules/notes/impl", "harness_notes"),
    ] {
        f.append(
            &format!("{dir}/migrations/20261021000050_graph_grants.sql"),
            &EVENTS_GRANT_SQL.replace("harness_tasks", role),
        );
    }
    assert_clean(&f);

    // A module that grants only one of the two schemas is incomplete.
    f.replace(
        "crates/modules/tasks/impl/migrations/20261021000050_graph_grants.sql",
        "GRANT USAGE ON SCHEMA audit TO harness_tasks;\n",
        "",
    );
    assert_has(
        &f,
        "wrapt-tasks migrations grant only part of crates/platform/events/grants.toml; \
         missing: USAGE on schema audit",
    );
    // A table the file does not list is not admissible.
    let f = Fixture::new();
    f.write(&format!("{EVENTS}/grants.toml"), EVENTS_GRANTS);
    f.append(
        "crates/modules/tasks/impl/migrations/20261021000050_graph_grants.sql",
        &format!("{EVENTS_GRANT_SQL}GRANT SELECT ON events.outbox TO harness_tasks;\n"),
    );
    f.append(
        "crates/modules/notes/impl/migrations/20261021000050_graph_grants.sql",
        &EVENTS_GRANT_SQL.replace("harness_tasks", "harness_notes"),
    );
    assert_has(&f, "SELECT on events.outbox");
    // A schema entry without its table is rejected when the table names an unlisted schema.
    let f = Fixture::new();
    f.write(
        &format!("{EVENTS}/grants.toml"),
        "[[schema]]\nname = \"events\"\nprivileges = [\"USAGE\"]\n\n\
         [[table]]\nname = \"audit.entry\"\nprivileges = [\"INSERT\"]\n",
    );
    assert_has(&f, "is in schema audit, which has no [[schema]] entry");
}

// ---- rule 10: build script tracks the migrations directory ----

const TASKS_BUILD: &str = "crates/modules/tasks/impl/build.rs";
const EVENTS_BUILD: &str = "crates/platform/events/build.rs";

/// A build script that prints the given `rerun-if-changed` directives.
fn build_script(dirs: &[&str]) -> String {
    let mut s = String::from("fn main() {\n");
    for d in dirs {
        s.push_str(&format!("    println!(\"cargo:rerun-if-changed={d}\");\n"));
    }
    s.push_str("}\n");
    s
}

#[test]
fn a_listed_crate_without_a_build_script_fails() {
    let f = Fixture::new();
    f.remove_file(TASKS_BUILD);
    let v = violations(&f);
    assert_eq!(v.len(), 1, "{v:?}");
    for needle in [
        "wrapt-tasks",
        "has no build.rs",
        "cargo:rerun-if-changed=migrations",
    ] {
        assert!(v[0].contains(needle), "{needle:?} not in {}", v[0]);
    }
}

#[test]
fn a_build_script_with_the_line_passes() {
    let f = Fixture::new();
    f.write(TASKS_BUILD, &build_script(&["migrations"]));
    assert_clean(&f);
}

#[test]
fn a_build_script_without_the_line_fails() {
    let f = Fixture::new();
    f.write(TASKS_BUILD, "fn main() {}\n");
    assert_one(&f, "wrapt-tasks");
    assert_one(&f, TASKS_BUILD);
    assert_one(&f, "does not print cargo:rerun-if-changed=migrations");
}

#[test]
fn a_commented_out_line_does_not_count() {
    let f = Fixture::new();
    f.write(
        TASKS_BUILD,
        "fn main() {\n    // println!(\"cargo:rerun-if-changed=migrations\");\n}\n",
    );
    assert_one(&f, "wrapt-tasks");
}

#[test]
fn the_second_schema_directory_needs_its_own_line() {
    let f = Fixture::new();
    f.write(EVENTS_BUILD, &build_script(&["migrations"]));
    assert_one(&f, "cargo:rerun-if-changed=migrations-audit");
    assert_one(&f, "wrapt-events");
}

#[test]
fn a_line_for_the_audit_directory_does_not_satisfy_the_default_one() {
    let f = Fixture::new();
    f.write(EVENTS_BUILD, &build_script(&["migrations-audit"]));
    let v = violations(&f);
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(
        v[0].contains("does not print cargo:rerun-if-changed=migrations,"),
        "{}",
        v[0]
    );
}

#[test]
fn both_lines_in_either_order_pass() {
    let f = Fixture::new();
    f.write(
        EVENTS_BUILD,
        &build_script(&["migrations-audit", "migrations"]),
    );
    assert_clean(&f);
}

#[test]
fn the_double_colon_form_passes() {
    let f = Fixture::new();
    f.write(
        TASKS_BUILD,
        "fn main() {\n    println!(\"cargo::rerun-if-changed=migrations\");\n}\n",
    );
    assert_clean(&f);
}

#[test]
fn a_custom_build_path_is_honoured_and_named() {
    let f = Fixture::new();
    f.remove_file(TASKS_BUILD);
    f.replace(
        &format!("{TASKS}/Cargo.toml"),
        "publish = false\n",
        "publish = false\nbuild = \"build/main.rs\"\n",
    );
    f.write(&format!("{TASKS}/build/main.rs"), "fn main() {}\n");
    assert_one(&f, "crates/modules/tasks/impl/build/main.rs");
    f.write(
        &format!("{TASKS}/build/main.rs"),
        &build_script(&["migrations"]),
    );
    assert_clean(&f);
}

// ---- rule 10: only a real string literal counts, never a comment ----

#[rstest]
#[case::block_comment(
    "fn main() {\n    /* println!(\"cargo:rerun-if-changed=migrations\"); */\n}\n"
)]
#[case::trailing_comment(
    "fn main() {\n    run(); // println!(\"cargo:rerun-if-changed=migrations\");\n}\n"
)]
#[case::doc_comment("/// println!(\"cargo:rerun-if-changed=migrations\");\nfn main() {}\n")]
#[case::string_with_other_text(
    "fn main() {\n    run(\"x cargo:rerun-if-changed=migrations y\");\n}\n"
)]
fn a_comment_never_satisfies_the_directive(#[case] script: &str) {
    let f = Fixture::new();
    f.write(TASKS_BUILD, script);
    assert_one(&f, "does not print cargo:rerun-if-changed=migrations");
}

#[test]
fn a_raw_string_directive_passes() {
    let f = Fixture::new();
    f.write(
        TASKS_BUILD,
        "fn main() {\n    println!(r\"cargo:rerun-if-changed=migrations\");\n}\n",
    );
    assert_clean(&f);
}

#[test]
fn a_build_script_that_does_not_tokenize_reports_the_parse_error() {
    let f = Fixture::new();
    f.write(TASKS_BUILD, "fn main() { \"unterminated\n");
    assert_one(&f, "wrapt-tasks build script");
    assert_one(&f, "does not parse as Rust tokens");
}

// ---- rule 11: literal SQL outside the sqlx macros ----

const TASKS_SRC: &str = "crates/modules/tasks/impl/src/lib.rs";
const GRAPH_SRC: &str = "crates/platform/graph/src/lib.rs";

fn raw_sql_error(file: &str, table: &str, krate: &str, owned: &str) -> String {
    format!(
        "wrapt-{krate} {file}: SQL string touches {table}, which is not in a schema this \
         crate may use ({owned}). Reach another crate's tables only through the primitive its \
         owner exports (ADR-0002, Calls between modules)."
    )
}

#[rstest]
#[case::query_scalar(
    "pub async fn lock() { sqlx::query_scalar::<_, Uuid>(\"SELECT id FROM graph.entity WHERE id = $1 FOR UPDATE\").bind(1); }"
)]
#[case::query(
    "pub async fn lock() { sqlx::query(\"UPDATE graph.entity SET title = $1\").bind(1); }"
)]
#[case::query_as("pub async fn lock() { query_as::<_, Row>(r#\"select * from graph.entity\"#); }")]
#[case::query_builder(
    "pub fn lock() { let mut qb = QueryBuilder::<Postgres>::new(\"SELECT id FROM graph.entity WHERE id IN \"); }"
)]
fn non_macro_sql_on_another_schema_is_rejected(#[case] source: &str) {
    let f = Fixture::new();
    f.write(TASKS_SRC, source);
    assert_one(
        &f,
        &raw_sql_error("src/lib.rs", "graph.entity", "tasks", "tasks"),
    );
}

#[test]
fn the_exported_primitive_and_own_schema_literals_are_accepted() {
    let f = Fixture::new();
    f.write(
        TASKS_SRC,
        "pub async fn lock(tx: &mut Tx, id: Uuid) {\n\
         // graph.entity in a comment is not SQL\n\
         let _ = wrapt_graph::lock_entity(tx, id).await;\n\
         sqlx::query(\"UPDATE tasks.task SET title = $2 WHERE id = $1\").bind(id);\n\
         let _ = \"graph.entity\";\n}\n",
    );
    assert_clean(&f);
}

#[test]
fn platform_crates_may_use_platform_schema_literals_but_not_module_ones() {
    let f = Fixture::new();
    f.write(
        GRAPH_SRC,
        "pub fn a() { sqlx::query(\"SELECT 1 FROM graph.entity JOIN events.outbox ON true\"); }",
    );
    assert_clean(&f);
    f.write(
        GRAPH_SRC,
        "pub fn a() { sqlx::query(\"SELECT 1 FROM tasks.task\"); }",
    );
    assert_one(
        &f,
        &raw_sql_error(
            "src/lib.rs",
            "tasks.task",
            "graph",
            "platform schemas: identity, graph, events, audit, jobs, settings, api, \
             wrapt_foundation_v1, wrapt_api_v1",
        ),
    );
}

#[rstest]
#[case::quoted_both(
    "SELECT id FROM \\\"graph\\\".\\\"entity\\\" WHERE id = $1",
    "graph.entity"
)]
#[case::quoted_table("SELECT id FROM identity.\\\"user\\\"", "identity.user")]
#[case::comma_list("SELECT 1 FROM tasks.task t, graph.entity e", "graph.entity")]
#[case::insert("INSERT INTO graph.entity (id) VALUES ($1)", "graph.entity")]
fn quoted_and_listed_relations_are_found(#[case] sql: &str, #[case] table: &str) {
    let f = Fixture::new();
    f.write(
        TASKS_SRC,
        &format!("pub async fn a() {{ sqlx::query(\"{sql}\"); }}"),
    );
    assert_one(&f, &format!("SQL string touches {table},"));
}

#[test]
fn an_alias_named_like_a_schema_is_not_a_relation() {
    let f = Fixture::new();
    f.write(
        TASKS_SRC,
        "pub async fn a() { sqlx::query(\"SELECT graph.id FROM tasks.task AS graph WHERE graph.id = $1\"); }",
    );
    assert_clean(&f);
}

// ---- rule 11: SQL assembled with `format!` and `QueryBuilder::push` ----

#[rstest]
#[case::format(
    "pub fn q(n: &str) -> String { format!(\"SELECT id FROM graph.entity WHERE kind = '{n}'\") }"
)]
#[case::push(
    "pub fn q(qb: &mut QueryBuilder<Postgres>) { qb.push(\" AND EXISTS (SELECT 1 FROM graph.entity e WHERE e.id = t.id)\"); }"
)]
#[case::push_format(
    "pub fn q(qb: &mut QueryBuilder<Postgres>, c: &str) { qb.push(format!(\" JOIN graph.entity e ON e.id = {c}\")); }"
)]
#[case::push_str(
    "pub fn q(sql: &mut String) { sql.push_str(\" LEFT JOIN graph.entity e ON e.id = t.id\"); }"
)]
fn assembled_sql_on_another_schema_is_rejected(#[case] source: &str) {
    let f = Fixture::new();
    f.write(TASKS_SRC, source);
    assert_one(
        &f,
        &raw_sql_error("src/lib.rs", "graph.entity", "tasks", "tasks"),
    );
}

#[test]
fn assembled_sql_on_the_crates_own_schema_and_plain_text_is_accepted() {
    let f = Fixture::new();
    f.write(
        TASKS_SRC,
        "pub fn q(qb: &mut QueryBuilder<Postgres>, n: u32) {\n\
         qb.push(\" AND t.id = \");\n\
         qb.push(format!(\" JOIN tasks.label l ON l.task_id = t.id AND l.n = {n}\"));\n\
         let _ = format!(\"task {n} was moved\");\n\
         let mut s = String::new();\n\
         s.push_str(\"hello\");\n\
         s.push('x');\n}\n",
    );
    assert_clean(&f);
}

#[test]
fn assembled_sql_inside_cfg_test_code_is_ignored() {
    let f = Fixture::new();
    f.write(
        TASKS_SRC,
        "#[cfg(test)]\nmod tests { fn q() -> String { format!(\"SELECT 1 FROM graph.entity\") } }\n",
    );
    assert_clean(&f);
}

// ---- rule 11: SQL held in `const` and `static` items and `concat!` ----

#[rstest]
#[case::constant("const Q: &str = \"SELECT id FROM graph.entity WHERE id = $1\";")]
#[case::pub_static("pub(crate) static Q: &str = \"SELECT id FROM graph.entity\";")]
#[case::concatenated(
    "const Q: &str = concat!(\"SELECT id \", \"FROM graph.entity WHERE id = $1\");"
)]
#[case::inside_fn("pub fn f() { const Q: &str = \"UPDATE graph.entity SET title = $1\"; }")]
#[case::in_impl("struct S; impl S { const Q: &str = \"SELECT 1 FROM graph.entity\"; }")]
#[case::concat_split_before_the_table(
    "const Q: &str = concat!(\"SELECT id FROM \", \"graph.entity\");"
)]
#[case::concat_split_inside_the_name(
    "static Q: &str = concat!(\"SELECT id FROM gra\", \"ph.\", \"entity WHERE id = $1\");"
)]
#[case::concat_split_in_a_call(
    "pub fn f() { sqlx::query(concat!(\"SELECT 1 FROM \", \"graph.\", \"entity\")); }"
)]
#[case::concat_with_a_macro_argument(
    "const Q: &str = concat!(\"SELECT 1 FROM \", \"graph.entity \", env!(\"X\"));"
)]
#[case::const_generic_then_binding(
    "struct X<const N: usize>; impl<const N: usize> Iterator<Item = u8> for X<N> { type Item = u8; fn next(&mut self) -> Option<u8> { None } }\n\
     const Q: &str = \"SELECT 1 FROM graph.entity\";"
)]
#[case::concat_in_call(
    "pub fn f() { sqlx::query(concat!(\"SELECT 1 \", \"FROM graph.entity\")); }"
)]
fn sql_held_in_a_const_or_static_on_another_schema_is_rejected(#[case] source: &str) {
    let f = Fixture::new();
    f.write(TASKS_SRC, source);
    assert_one(
        &f,
        &raw_sql_error("src/lib.rs", "graph.entity", "tasks", "tasks"),
    );
}

#[test]
fn consts_with_own_schema_plain_text_or_cfg_test_are_accepted() {
    let f = Fixture::new();
    f.write(
        TASKS_SRC,
        "const A: &str = \"SELECT id FROM tasks.task\";\n\
         const B: &str = \"graph.entity\";\n\
         const C: &str = \"the task moved to another column\";\n\
         #[cfg(test)]\nmod tests { const Q: &str = \"SELECT 1 FROM graph.entity\"; }\n",
    );
    assert_clean(&f);
}

#[test]
fn a_const_generic_impl_with_an_associated_type_binding_does_not_swallow_the_body() {
    let f = Fixture::new();
    f.write(
        TASKS_SRC,
        "struct X<const N: usize>;\n\
         impl<const N: usize> Iterator<Item = u8> for X<N> {\n\
             type Item = u8;\n\
             fn next(&mut self) -> Option<u8> { let _ = \"graph.entity\"; None }\n\
         }\n",
    );
    assert_clean(&f);
}
