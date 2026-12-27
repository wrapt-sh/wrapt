//! `new-migration`, `squawk`, `db migrate` and `sqlx-prepare` (KR2 plan, section 5.5): argument
//! parsing, the scaffold in a copy of the fixture workspace, and the command builders. No test
//! needs squawk, sqlx-cli or a database.

// Helpers outside `#[test]` fns: panicking on setup failure is the point.
#![allow(clippy::expect_used)]

use crate::support;

use std::path::{Path, PathBuf};

use clap::Parser;
use support::Fixture;
use xtask::db::{self, Invocation};
use xtask::scaffold::{self, NewGrants, NewMigration, NewPrefix};
use xtask::{Cli, Command, DbCommand};

const MIGRATORS: &str = "crates/platform/db/migrators.toml";
const VERSION: &str = "20261022101500";

fn parse(args: &[&str]) -> Command {
    let mut full = vec!["xtask"];
    full.extend_from_slice(args);
    Cli::try_parse_from(full).expect("parses").command
}

fn opts(package: &str, schema: Option<&str>, no_transaction: bool, slug: &str) -> NewMigration {
    NewMigration {
        package: package.to_string(),
        schema: schema.map(str::to_string),
        no_transaction,
        slug: slug.to_string(),
    }
}

// ---- argument parsing ----

#[test]
fn new_migration_arguments() {
    let Command::NewMigration {
        package,
        schema,
        no_transaction,
        slug,
        manifest_path,
    } = parse(&["new-migration", "--package", "wrapt-tasks", "add_index"])
    else {
        panic!("not new-migration");
    };
    assert_eq!(package, "wrapt-tasks");
    assert_eq!(schema, None);
    assert!(!no_transaction);
    assert_eq!(slug, "add_index");
    assert_eq!(manifest_path, None);

    let Command::NewMigration {
        schema,
        no_transaction,
        ..
    } = parse(&[
        "new-migration",
        "--package",
        "wrapt-tasks",
        "--schema",
        "tasks",
        "--no-transaction",
        "add_index",
    ])
    else {
        panic!("not new-migration");
    };
    assert_eq!(schema.as_deref(), Some("tasks"));
    assert!(no_transaction);
}

#[test]
fn new_migration_requires_package_and_slug() {
    assert!(Cli::try_parse_from(["xtask", "new-migration", "slug"]).is_err());
    assert!(Cli::try_parse_from(["xtask", "new-migration", "--package", "wrapt-tasks"]).is_err());
}

#[test]
fn other_command_arguments() {
    assert!(matches!(
        parse(&["squawk"]),
        Command::Squawk {
            manifest_path: None
        }
    ));
    assert!(matches!(
        parse(&["db", "migrate"]),
        Command::Db {
            action: DbCommand::Migrate {
                create_database: false
            }
        }
    ));
    assert!(matches!(
        parse(&["db", "migrate", "--create-database"]),
        Command::Db {
            action: DbCommand::Migrate {
                create_database: true
            }
        }
    ));
    assert!(matches!(
        parse(&["sqlx-prepare"]),
        Command::SqlxPrepare {
            check: false,
            manifest_path: None
        }
    ));
    assert!(matches!(
        parse(&["sqlx-prepare", "--check"]),
        Command::SqlxPrepare {
            check: true,
            manifest_path: None
        }
    ));
}

#[test]
fn a_database_url_flag_does_not_exist() {
    assert!(Cli::try_parse_from(["xtask", "db", "migrate", "--database-url", "x"]).is_err());
    assert!(Cli::try_parse_from(["xtask", "db", "migrate", "--url", "x"]).is_err());
    assert!(Cli::try_parse_from(["xtask", "sqlx-prepare", "--database-url", "x"]).is_err());
}

// ---- the migration templates ----

#[test]
fn the_transactional_template_has_comments_then_the_two_timeouts() {
    let text = scaffold::transactional_template("add_index", Some("tasks"));
    let lines: Vec<&str> = text.lines().collect();
    let first_stmt = lines
        .iter()
        .position(|l| !l.starts_with("--"))
        .expect("a statement");
    assert!(first_stmt >= 1, "needs a comment line first: {text}");
    assert_eq!(lines[first_stmt], "SET lock_timeout = '5s';");
    assert_eq!(lines[first_stmt + 1], "SET statement_timeout = '60s';");
    assert!(text.ends_with('\n'));
    assert!(text.contains("tasks."), "mentions the schema: {text}");
}

#[test]
fn the_no_transaction_template_starts_at_byte_zero_with_the_squawk_lines() {
    let text = scaffold::no_transaction_template("add_index", Some("tasks"));
    assert!(text.starts_with("-- no-transaction\n"));
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[1], "-- squawk-disable-assume-in-transaction");
    assert_eq!(
        lines[2],
        "-- squawk-ignore-file require-lock-timeout, require-statement-timeout"
    );
    assert!(lines[3..].iter().all(|l| l.starts_with("--")), "{text}");
    assert_eq!(text.matches("-- no-transaction").count(), 1, "{text}");
    assert!(!text.contains("SET "), "{text}");
}

// ---- the scaffold ----

#[test]
fn scaffolding_in_a_crate_with_migrations_writes_a_transactional_file_that_passes_arch_check() {
    let f = Fixture::new();
    let out = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", None, false, "add_due"),
        VERSION,
    )
    .expect("scaffolds");
    let rel = format!("crates/modules/tasks/impl/migrations/{VERSION}_add_due.sql");
    assert_eq!(out.created, vec![rel.clone()]);
    assert_eq!(
        f.read(&rel),
        scaffold::transactional_template("add_due", Some("tasks"))
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
    assert_eq!(out.exports, None, "the crate already exports its migrator");
}

#[test]
fn scaffolding_the_no_transaction_form_writes_the_squawk_header() {
    let f = Fixture::new();
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", None, true, "index_title"),
        VERSION,
    )
    .expect("scaffolds");
    let text = f.read(&format!(
        "crates/modules/tasks/impl/migrations/{VERSION}_index_title.sql"
    ));
    assert_eq!(
        text,
        scaffold::no_transaction_template("index_title", Some("tasks"))
    );
    // The placeholder has no statement yet, so arch-check asks for the one statement.
    let v = f.arch().violations;
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(v[0].contains("exactly one statement, found 0"), "{}", v[0]);
    // Filling it in makes it pass.
    f.write(
        &format!("crates/modules/tasks/impl/migrations/{VERSION}_index_title.sql"),
        &format!("{text}CREATE INDEX CONCURRENTLY task_title_idx ON tasks.task (title);\n"),
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn a_bad_slug_is_rejected_and_nothing_is_written() {
    let f = Fixture::new();
    for slug in ["", "Add-Due", "add due", "../x", "add.due", "ADD"] {
        let err =
            scaffold::new_migration(&f.load(), &opts("wrapt-tasks", None, false, slug), VERSION)
                .expect_err(slug);
        assert!(
            err.to_string()
                .contains("slug must be lowercase letters, digits and underscores"),
            "{err}"
        );
    }
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn an_unknown_package_and_an_existing_file_are_errors() {
    let f = Fixture::new();
    let err = scaffold::new_migration(&f.load(), &opts("wrapt-nope", None, false, "x"), VERSION)
        .expect_err("unknown package");
    assert!(
        err.to_string()
            .contains("wrapt-nope is not a workspace member"),
        "{err}"
    );
    scaffold::new_migration(&f.load(), &opts("wrapt-tasks", None, false, "x"), VERSION)
        .expect("first");
    let err = scaffold::new_migration(&f.load(), &opts("wrapt-tasks", None, false, "x"), VERSION)
        .expect_err("same version and slug");
    assert!(err.to_string().contains("already exists"), "{err}");
    let err = scaffold::new_migration(&f.load(), &opts("wrapt-tasks", None, true, "y"), VERSION)
        .expect_err("same version, other slug");
    assert!(err.to_string().contains("already exists"), "{err}");
}

#[test]
fn a_crate_that_cannot_own_a_schema_is_rejected() {
    let f = Fixture::new();
    let err = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks-api", Some("tasks"), false, "x"),
        VERSION,
    )
    .expect_err("api crate");
    assert!(err.to_string().contains("cannot own a schema"), "{err}");
}

fn add_module(f: &Fixture, name: &str) {
    let api = format!("crates/modules/{name}/api");
    let imp = format!("crates/modules/{name}/impl");
    f.add_crate(&api, &format!("wrapt-{name}-api"), "");
    f.add_crate(&imp, &format!("wrapt-{name}"), "");
    f.add_member(&api);
    f.add_member(&imp);
}

/// Give a freshly scaffolded module crate the derived grants every module needs.
fn grant_module(f: &Fixture, package: &str) {
    scaffold::new_grants(
        &f.load(),
        &NewGrants {
            package: package.to_string(),
        },
        "20261022101600",
    )
    .expect("grants");
}

fn schemas_in_order(f: &Fixture) -> Vec<String> {
    xtask::migrations::load_entries(f.root())
        .expect("loads")
        .expect("exists")
        .into_iter()
        .map(|e| e.schema)
        .collect()
}

#[test]
fn a_crate_without_sqlx_toml_needs_a_schema() {
    let f = Fixture::new();
    add_module(&f, "meetings");
    let err = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-meetings", None, false, "init"),
        VERSION,
    )
    .expect_err("needs --schema");
    assert!(err.to_string().contains("pass --schema <schema>"), "{err}");
}

#[test]
fn scaffolding_a_new_module_writes_sqlx_toml_inserts_the_entry_and_passes_arch_check() {
    let f = Fixture::new();
    add_module(&f, "meetings");
    let out = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-meetings", Some("meetings"), false, "create_meeting"),
        VERSION,
    )
    .expect("scaffolds");
    grant_module(&f, "wrapt-meetings");
    assert_eq!(
        out.created,
        vec![
            format!("crates/modules/meetings/impl/migrations/{VERSION}_create_meeting.sql"),
            "crates/modules/meetings/impl/sqlx.toml".to_string(),
            "crates/modules/meetings/impl/build.rs".to_string(),
            MIGRATORS.to_string()
        ]
    );
    assert_eq!(
        f.read("crates/modules/meetings/impl/build.rs"),
        xtask::migrations::build_rs_text("migrations")
    );
    assert_eq!(
        f.read("crates/modules/meetings/impl/sqlx.toml"),
        xtask::migrations::sqlx_toml_text("meetings")
    );
    assert_eq!(
        schemas_in_order(&f),
        ["graph", "events", "audit", "tasks", "notes", "meetings"]
    );
    let exports = out.exports.expect("prints the exports");
    assert!(
        exports.contains("pub const SCHEMA: Schema = Schema::new(\"meetings\");"),
        "{exports}"
    );
    assert!(exports.contains(
        "pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!(\"./migrations\");"
    ));
    assert!(exports.contains(
        "pub fn migrator_spec() -> MigratorSpec { MigratorSpec::new(SCHEMA, env!(\"CARGO_PKG_NAME\"), &MIGRATOR) }"
    ));
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

fn add_platform(f: &Fixture, name: &str) {
    let dir = format!("crates/platform/{name}");
    f.add_crate(&dir, &format!("wrapt-{name}"), "");
    f.add_member(&dir);
}

fn add_fixture_entry(f: &Fixture) {
    f.add_crate("crates/fixtures/foo", "wrapt-fixture-foo", "");
    f.add_member("crates/fixtures/foo");
    f.write(
        "crates/fixtures/foo/sqlx.toml",
        &xtask::migrations::sqlx_toml_text("fx_foo"),
    );
    f.write(
        "crates/fixtures/foo/build.rs",
        &xtask::migrations::build_rs_text("migrations"),
    );
    f.write(
        "crates/fixtures/foo/migrations/20261021000001_init.sql",
        "SET lock_timeout = '5s';\nCREATE TABLE fx_foo.t (id uuid PRIMARY KEY);\n",
    );
    f.append(
        MIGRATORS,
        "\n[[migrator]]\nschema = \"fx_foo\"\ncrate = \"wrapt-fixture-foo\"\npath = \"crates/fixtures/foo\"\n",
    );
}

#[test]
fn scaffolding_platform_and_module_crates_into_a_file_that_lists_a_fixture() {
    let f = Fixture::new();
    add_fixture_entry(&f);
    assert_eq!(f.arch().violations, Vec::<String>::new());
    assert_eq!(
        schemas_in_order(&f),
        ["graph", "events", "audit", "tasks", "notes", "fx_foo"]
    );

    // A module goes before the fixture, at the end of the module group.
    add_module(&f, "meetings");
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-meetings", Some("meetings"), false, "init"),
        VERSION,
    )
    .expect("module");
    grant_module(&f, "wrapt-meetings");
    assert_eq!(
        schemas_in_order(&f),
        [
            "graph", "events", "audit", "tasks", "notes", "meetings", "fx_foo"
        ]
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());

    // Platform crates go to the front, in ADR-0003 order, whatever order they are added in.
    add_platform(&f, "jobs");
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-jobs", Some("jobs"), false, "init"),
        VERSION,
    )
    .expect("events");
    add_platform(&f, "identity");
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-identity", Some("identity"), false, "init"),
        VERSION,
    )
    .expect("identity");
    assert_eq!(
        schemas_in_order(&f),
        [
            "identity", "graph", "events", "audit", "jobs", "tasks", "notes", "meetings", "fx_foo"
        ]
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn a_platform_crate_lands_between_its_neighbours_in_adr_order() {
    let f = Fixture::new();
    for (name, schema) in [
        ("settings", "settings"),
        ("identity", "identity"),
        ("jobs", "jobs"),
    ] {
        add_platform(&f, name);
        scaffold::new_migration(
            &f.load(),
            &opts(&format!("wrapt-{name}"), Some(schema), false, "init"),
            VERSION,
        )
        .expect(name);
    }
    assert_eq!(
        schemas_in_order(&f),
        [
            "identity", "graph", "events", "audit", "jobs", "settings", "tasks", "notes"
        ]
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn a_fixture_crate_lands_at_the_end_and_needs_an_fx_schema() {
    let f = Fixture::new();
    f.add_crate("crates/fixtures/foo", "wrapt-fixture-foo", "");
    f.add_member("crates/fixtures/foo");
    let err = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-fixture-foo", Some("foo"), false, "init"),
        VERSION,
    )
    .expect_err("schema without fx_");
    assert!(err.to_string().contains("must start with fx_"), "{err}");
    assert!(
        !f.path("crates/fixtures/foo/sqlx.toml").exists(),
        "nothing written on error"
    );
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-fixture-foo", Some("fx_foo"), false, "init"),
        VERSION,
    )
    .expect("fixture");
    assert_eq!(
        schemas_in_order(&f),
        ["graph", "events", "audit", "tasks", "notes", "fx_foo"]
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn an_invalid_or_taken_schema_is_rejected() {
    let f = Fixture::new();
    add_module(&f, "meetings");
    for schema in ["migrator", "Meetings", "fx_meetings", "tasks"] {
        let err = scaffold::new_migration(
            &f.load(),
            &opts("wrapt-meetings", Some(schema), false, "init"),
            VERSION,
        )
        .expect_err(schema);
        let msg = err.to_string();
        assert!(
            msg.contains("is invalid") || msg.contains("fx_") || msg.contains("already owned"),
            "{schema}: {msg}"
        );
    }
}

#[test]
fn a_missing_migrators_file_is_created_with_a_header() {
    let f = Fixture::new();
    for dir in ["crates/modules/tasks/impl", "crates/modules/notes/impl"] {
        f.remove_file(&format!("{dir}/sqlx.toml"));
        f.remove_dir(&format!("{dir}/migrations"));
    }
    f.remove_dir("crates/modules/tasks/impl/.sqlx");
    // No graph either: the module crates below then have no grants to complete.
    f.remove_file("crates/platform/graph/sqlx.toml");
    f.remove_file("crates/platform/graph/grants.toml");
    f.remove_dir("crates/platform/graph/migrations");
    f.remove_file("crates/platform/events/sqlx.toml");
    f.remove_dir("crates/platform/events/migrations");
    f.remove_dir("crates/platform/events/migrations-audit");
    f.remove_file(MIGRATORS);
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", Some("tasks"), false, "init"),
        VERSION,
    )
    .expect("creates the file");
    let text = f.read(MIGRATORS);
    assert!(text.starts_with("# Declared migrator order"), "{text}");
    assert_eq!(schemas_in_order(&f), ["tasks"]);
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-notes", Some("notes"), false, "init"),
        VERSION,
    )
    .expect("appends");
    assert_eq!(schemas_in_order(&f), ["tasks", "notes"]);
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn inserting_keeps_the_header_and_the_other_entries_byte_for_byte() {
    let f = Fixture::new();
    add_module(&f, "meetings");
    let before = f.read(MIGRATORS);
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-meetings", Some("meetings"), false, "init"),
        VERSION,
    )
    .expect("module");
    let after = f.read(MIGRATORS);
    assert!(after.starts_with(before.trim_end()), "{after}");
    assert!(after.ends_with(
        "[[migrator]]\nschema = \"meetings\"\ncrate = \"wrapt-meetings\"\npath = \"crates/modules/meetings/impl\"\n"
    ));
}

#[test]
fn a_schema_that_disagrees_with_an_existing_sqlx_toml_is_rejected() {
    let f = Fixture::new();
    let err = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", Some("other"), false, "x"),
        VERSION,
    )
    .expect_err("mismatch");
    assert!(err.to_string().contains("owns schema tasks"), "{err}");
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", Some("tasks"), false, "x"),
        VERSION,
    )
    .expect("same schema is fine");
}

#[test]
fn version_now_is_fourteen_utc_digits() {
    let v = scaffold::version_now();
    assert_eq!(v.len(), 14, "{v}");
    assert!(v.bytes().all(|b| b.is_ascii_digit()), "{v}");
    assert!(v.starts_with("20"), "{v}");
}

#[test]
fn version_format_is_utc_yyyymmddhhmmss() {
    let ts: wrapt_core::time::Timestamp = "2026-10-22T10:15:00Z".parse().expect("timestamp");
    assert_eq!(scaffold::format_version(ts), "20261022101500");
    let ts: wrapt_core::time::Timestamp = "2026-10-22T23:59:59.999999+02:00"
        .parse()
        .expect("timestamp");
    assert_eq!(scaffold::format_version(ts), "20261022215959");
}

// ---- squawk ----

fn inv(program: &str, args: &[&str], dir: &Path) -> Invocation {
    Invocation {
        program: program.to_string(),
        args: args.iter().map(|a| (*a).to_string()).collect(),
        dir: dir.to_path_buf(),
    }
}

#[test]
fn squawk_files_are_every_migration_sorted_and_relative() {
    let f = Fixture::new();
    f.write(
        "crates/modules/tasks/impl/migrations/20261021000009_z.sql",
        "-- x\n",
    );
    f.write("crates/modules/tasks/impl/migrations/notes.txt", "x");
    f.write("crates/other/migrations/not_a_crate_file.sql", "x");
    let files = db::squawk_files(f.root());
    assert_eq!(
        files,
        vec![
            "crates/modules/notes/impl/migrations/20261021000001_create_note.sql",
            "crates/modules/notes/impl/migrations/20261021000050_graph_grants.sql",
            "crates/modules/tasks/impl/migrations/20261021000001_create_task.sql",
            "crates/modules/tasks/impl/migrations/20261021000009_z.sql",
            "crates/modules/tasks/impl/migrations/20261021000050_graph_grants.sql",
            "crates/other/migrations/not_a_crate_file.sql",
            "crates/platform/events/migrations-audit/20261021000002_create_audit.sql",
            "crates/platform/events/migrations/20261021000001_create_events.sql",
            "crates/platform/graph/migrations/20261021000001_create_graph.sql",
        ]
    );
}

#[test]
fn the_squawk_command_passes_the_config_and_the_files() {
    let root = PathBuf::from("/some/root");
    let files = vec![
        "crates/a/migrations/1_x.sql".to_string(),
        "crates/b/migrations/2_y.sql".to_string(),
    ];
    assert_eq!(
        db::squawk_invocation(&root, &files),
        inv(
            "squawk",
            &[
                "--config",
                ".squawk.toml",
                "crates/a/migrations/1_x.sql",
                "crates/b/migrations/2_y.sql"
            ],
            &root
        )
    );
}

#[test]
fn squawk_without_a_config_is_an_error_that_names_the_file() {
    let f = Fixture::new();
    let err = db::squawk_plan(f.root()).expect_err("no .squawk.toml");
    assert!(err.to_string().contains(".squawk.toml"), "{err}");
    f.write(".squawk.toml", "pg_version = \"17.0\"\n");
    let plan = db::squawk_plan(f.root()).expect("plan").expect("has files");
    assert_eq!(plan.program, "squawk");
    assert_eq!(plan.args[..2], ["--config", ".squawk.toml"]);
    assert_eq!(plan.args.len(), 9);
}

#[test]
fn squawk_with_no_migrations_has_nothing_to_run() {
    let f = Fixture::new();
    f.write(".squawk.toml", "pg_version = \"17.0\"\n");
    f.remove_dir("crates/modules/tasks/impl/migrations");
    f.remove_dir("crates/modules/notes/impl/migrations");
    f.remove_dir("crates/platform/graph/migrations");
    f.remove_dir("crates/platform/events/migrations");
    f.remove_dir("crates/platform/events/migrations-audit");
    assert_eq!(db::squawk_plan(f.root()).expect("plan"), None);
}

#[test]
fn the_squawk_install_hint_names_the_version_and_the_release() {
    let hint = db::squawk_install_hint();
    assert!(hint.contains("squawk is not installed"), "{hint}");
    assert!(hint.contains("2.70.0"), "{hint}");
    assert!(hint.contains("github.com/sbdchd/squawk/releases"), "{hint}");
}

// ---- db migrate ----

#[test]
fn db_migrate_runs_the_testkit_binary_and_reads_the_url_from_the_environment() {
    let root = PathBuf::from("/some/root");
    let got = db::db_migrate_invocation(
        &root,
        false,
        Some("postgres://u:secret@127.0.0.1/db"),
        "cargo",
    )
    .expect("builds");
    assert_eq!(
        got,
        inv(
            "cargo",
            &[
                "run",
                "-q",
                "--locked",
                "-p",
                "wrapt-testkit",
                "--",
                "migrate"
            ],
            &root
        )
    );
    let got =
        db::db_migrate_invocation(&root, true, Some("postgres://x"), "cargo").expect("builds");
    assert_eq!(
        got.args,
        [
            "run",
            "-q",
            "--locked",
            "-p",
            "wrapt-testkit",
            "--",
            "migrate",
            "--create-database"
        ]
    );
    assert!(
        !got.args.iter().any(|a| a.contains("postgres://")),
        "the URL never goes on a command line"
    );
}

#[test]
fn db_migrate_without_database_url_is_a_clear_error() {
    let root = PathBuf::from("/some/root");
    for missing in [None, Some(""), Some("  ")] {
        let err = db::db_migrate_invocation(&root, false, missing, "cargo").expect_err("needs URL");
        let msg = err.to_string();
        assert!(msg.contains("DATABASE_URL is not set"), "{msg}");
        assert!(msg.contains("environment"), "{msg}");
        assert!(msg.contains("never"), "{msg}");
    }
}

// ---- sqlx-prepare ----

const URL: Option<&str> = Some("postgres://u:secret@127.0.0.1/db");

#[test]
fn query_macro_detection() {
    let f = Fixture::new();
    f.write(
        "crates/modules/tasks/impl/src/lib.rs",
        "pub fn a() { let _ = sqlx::query!(\"select 1\"); }\n",
    );
    f.write(
        "crates/modules/notes/impl/src/lib.rs",
        "pub fn a() { let _ = my_query!(1); /* query_as */ }\n",
    );
    assert!(db::uses_query_macros(&f.path("crates/modules/tasks/impl")));
    assert!(!db::uses_query_macros(&f.path("crates/modules/notes/impl")));
    f.write(
        "crates/modules/notes/impl/src/deep/mod.rs",
        "use sqlx::query_as;\nfn x() { query_as!(T, \"select 1\"); }\n",
    );
    assert!(db::uses_query_macros(&f.path("crates/modules/notes/impl")));
    // Macros in tests, benches and examples need a .sqlx entry too (`--all-targets`).
    for dir in ["tests", "benches", "examples"] {
        let f = Fixture::new();
        f.write("crates/modules/notes/impl/src/lib.rs", "pub fn a() {}\n");
        assert!(!db::uses_query_macros(&f.path("crates/modules/notes/impl")));
        f.write(
            &format!("crates/modules/notes/impl/{dir}/it.rs"),
            "fn x() { sqlx::query!(\"select 1\"); }\n",
        );
        assert!(
            db::uses_query_macros(&f.path("crates/modules/notes/impl")),
            "{dir}"
        );
    }
    for m in [
        "query_scalar!",
        "query_file!",
        "query_file_as!",
        "query_unchecked!",
        "query_as_unchecked!",
    ] {
        f.write(
            "crates/modules/notes/impl/src/deep/mod.rs",
            &format!("fn x() {{ {m}(\"a\"); }}\n"),
        );
        assert!(
            db::uses_query_macros(&f.path("crates/modules/notes/impl")),
            "{m}"
        );
    }
}

const TASKS_IMPL_MANIFEST: &str = "crates/modules/tasks/impl/Cargo.toml";

const QUERY_SRC: &str = "pub fn a() { sqlx::query!(\"select 1\"); }\n";

/// Declare `sqlx` (a registry dependency, which `cargo metadata --no-deps` never resolves)
/// in the manifest of a fixture member, in its `[dependencies]` table.
fn declare_sqlx(f: &Fixture, manifest: &str) {
    declare(f, manifest, "sqlx = \"0\"");
}

fn declare(f: &Fixture, manifest: &str, line: &str) {
    if f.read(manifest).contains("[dependencies]") {
        f.replace(
            manifest,
            "[dependencies]\n",
            &format!("[dependencies]\n{line}\n"),
        );
    } else {
        f.replace(
            manifest,
            "[lints]",
            &format!("[dependencies]\n{line}\n\n[lints]"),
        );
    }
}

fn prepared_dirs(f: &Fixture) -> Vec<std::path::PathBuf> {
    db::sqlx_prepare_plan(f.root(), false, URL, true, "cargo")
        .expect("plan")
        .into_iter()
        .map(|i| i.dir)
        .collect()
}

#[test]
fn sqlx_prepare_skips_a_member_with_query_macros_that_declares_no_sqlx() {
    let f = Fixture::new();
    f.write("crates/modules/tasks/impl/src/lib.rs", QUERY_SRC);
    assert_eq!(prepared_dirs(&f), Vec::<std::path::PathBuf>::new());
}

#[test]
fn sqlx_prepare_selects_a_member_that_renames_sqlx() {
    let f = Fixture::new();
    declare(
        &f,
        TASKS_IMPL_MANIFEST,
        "db = { package = \"sqlx\", version = \"0\" }",
    );
    f.write("crates/modules/tasks/impl/src/lib.rs", QUERY_SRC);
    assert_eq!(prepared_dirs(&f), vec![f.path("crates/modules/tasks/impl")]);
}

#[test]
fn sqlx_prepare_selects_a_member_with_sqlx_only_as_a_dev_dependency() {
    let f = Fixture::new();
    f.replace(
        TASKS_IMPL_MANIFEST,
        "[lints]",
        "[dev-dependencies]\nsqlx = \"0\"\n\n[lints]",
    );
    f.write("crates/modules/tasks/impl/src/lib.rs", "pub fn a() {}\n");
    f.write(
        "crates/modules/tasks/impl/tests/it.rs",
        "fn x() { sqlx::query!(\"select 1\"); }\n",
    );
    assert_eq!(prepared_dirs(&f), vec![f.path("crates/modules/tasks/impl")]);
}

#[test]
fn sqlx_prepare_runs_in_each_crate_that_uses_query_macros() {
    let f = Fixture::new();
    declare_sqlx(&f, TASKS_IMPL_MANIFEST);
    f.write(
        "crates/modules/tasks/impl/src/lib.rs",
        "pub fn a() { sqlx::query!(\"select 1\"); }\n",
    );
    let plan = db::sqlx_prepare_plan(f.root(), false, URL, true, "cargo").expect("plan");
    assert_eq!(
        plan,
        vec![inv(
            "cargo",
            &["sqlx", "prepare", "--", "--lib"],
            &f.path("crates/modules/tasks/impl")
        )]
    );
    let plan = db::sqlx_prepare_plan(f.root(), true, URL, true, "cargo").expect("plan");
    assert_eq!(
        plan,
        vec![inv(
            "cargo",
            &["sqlx", "prepare", "--check", "--", "--lib"],
            &f.path("crates/modules/tasks/impl")
        )]
    );
    assert!(
        !plan[0].args.iter().any(|a| a.contains("postgres://")),
        "the URL never goes on a command line"
    );
}

#[test]
fn sqlx_prepare_warms_up_with_the_same_cargo_check_first() {
    let f = Fixture::new();
    declare_sqlx(&f, TASKS_IMPL_MANIFEST);
    f.write(
        "crates/modules/tasks/impl/src/lib.rs",
        "pub fn a() { sqlx::query!(\"select 1\"); }\n",
    );
    for check in [false, true] {
        let plan = db::sqlx_prepare_plan(f.root(), check, URL, true, "cargo").expect("plan");
        assert_eq!(
            db::warm_up_invocation(&plan[0]),
            inv(
                "cargo",
                &["check", "--lib"],
                &f.path("crates/modules/tasks/impl")
            )
        );
    }
}

#[test]
fn sqlx_prepare_checks_all_targets_when_tests_examples_or_binaries_use_the_macros() {
    let tasks = "crates/modules/tasks/impl";
    let targets = |f: &Fixture| {
        db::sqlx_prepare_plan(f.root(), false, URL, true, "cargo").expect("plan")[0]
            .args
            .last()
            .cloned()
            .unwrap_or_default()
    };
    // only the library: --lib
    let f = Fixture::new();
    declare_sqlx(&f, TASKS_IMPL_MANIFEST);
    f.write(&format!("{tasks}/src/lib.rs"), QUERY_SRC);
    assert_eq!(targets(&f), "--lib");
    // a test, an example or a bench that uses them: --all-targets
    for extra in ["tests/it.rs", "examples/e.rs", "benches/b.rs"] {
        let f = Fixture::new();
        declare_sqlx(&f, TASKS_IMPL_MANIFEST);
        f.write(&format!("{tasks}/src/lib.rs"), QUERY_SRC);
        f.write(&format!("{tasks}/{extra}"), QUERY_SRC);
        assert_eq!(targets(&f), "--all-targets", "{extra}");
    }
    // a binary target: --all-targets, so the binary's macros are not missed
    for bin in ["src/main.rs", "src/bin/tool.rs"] {
        let f = Fixture::new();
        declare_sqlx(&f, TASKS_IMPL_MANIFEST);
        f.write(&format!("{tasks}/src/lib.rs"), QUERY_SRC);
        f.write(&format!("{tasks}/{bin}"), "fn main() {}\n");
        assert_eq!(targets(&f), "--all-targets", "{bin}");
    }
}

#[test]
fn sqlx_prepare_skips_xtask_whose_sources_only_mention_the_macros() {
    let f = Fixture::new();
    f.add_crate("xtask", "xtask", "");
    f.add_member("xtask");
    f.write(
        "xtask/tests/fixtures.rs",
        "fn a() { let _ = \"sqlx::query!(1)\"; }\n",
    );
    assert!(
        db::sqlx_prepare_plan(f.root(), false, URL, true, "cargo")
            .expect("plan")
            .is_empty()
    );
}

#[test]
fn sqlx_prepare_covers_unlisted_platform_crates_that_use_query_macros() {
    let f = Fixture::new();
    declare_sqlx(&f, "crates/platform/core/Cargo.toml");
    declare_sqlx(&f, TASKS_IMPL_MANIFEST);
    f.write(
        "crates/platform/core/src/lib.rs",
        "pub fn a() { sqlx::query!(\"select 1\"); }\n",
    );
    f.write(
        "crates/modules/tasks/impl/src/lib.rs",
        "pub fn a() { sqlx::query!(\"select 1\"); }\n",
    );
    let plan = db::sqlx_prepare_plan(f.root(), false, URL, true, "cargo").expect("plan");
    let dirs: Vec<_> = plan.iter().map(|i| i.dir.clone()).collect();
    assert_eq!(
        dirs,
        vec![
            f.path("crates/platform/core"),
            f.path("crates/modules/tasks/impl")
        ]
    );
}

#[test]
fn sqlx_prepare_is_sorted_by_crate_name_and_skips_crates_without_macros() {
    let f = Fixture::new();
    for m in ["tasks", "notes"] {
        declare_sqlx(&f, &format!("crates/modules/{m}/impl/Cargo.toml"));
        f.write(
            &format!("crates/modules/{m}/impl/src/lib.rs"),
            "fn a() { sqlx::query_as!(T, \"select 1\"); }\n",
        );
    }
    let plan = db::sqlx_prepare_plan(f.root(), false, URL, true, "cargo").expect("plan");
    let dirs: Vec<_> = plan.iter().map(|i| i.dir.clone()).collect();
    assert_eq!(
        dirs,
        vec![
            f.path("crates/modules/notes/impl"),
            f.path("crates/modules/tasks/impl")
        ]
    );
    f.write("crates/modules/tasks/impl/src/lib.rs", "pub fn a() {}\n");
    let plan = db::sqlx_prepare_plan(f.root(), false, URL, true, "cargo").expect("plan");
    assert_eq!(plan.len(), 1);
    f.write("crates/modules/notes/impl/src/lib.rs", "pub fn a() {}\n");
    assert!(
        db::sqlx_prepare_plan(f.root(), false, URL, true, "cargo")
            .expect("plan")
            .is_empty()
    );
}

#[test]
fn sqlx_prepare_needs_the_url_and_the_cli() {
    let f = Fixture::new();
    declare_sqlx(&f, TASKS_IMPL_MANIFEST);
    f.write(
        "crates/modules/tasks/impl/src/lib.rs",
        "pub fn a() { sqlx::query!(\"select 1\"); }\n",
    );
    for missing in [None, Some("")] {
        let err =
            db::sqlx_prepare_plan(f.root(), false, missing, true, "cargo").expect_err("needs URL");
        assert!(err.to_string().contains("DATABASE_URL is not set"), "{err}");
    }
    let err =
        db::sqlx_prepare_plan(f.root(), false, URL, false, "cargo").expect_err("needs sqlx-cli");
    let msg = err.to_string();
    assert!(msg.contains("cargo sqlx is not installed"), "{msg}");
    assert!(
        msg.contains("cargo install --locked sqlx-cli@0.9.0 --no-default-features --features postgres,rustls,sqlx-toml"),
        "{msg}"
    );
}

#[test]
fn sqlx_prepare_without_a_migrators_file_has_nothing_to_do() {
    let f = Fixture::new();
    f.remove_file(MIGRATORS);
    assert!(
        db::sqlx_prepare_plan(f.root(), false, URL, true, "cargo")
            .expect("plan")
            .is_empty()
    );
}

#[test]
fn a_new_module_is_inserted_before_a_listed_one_that_depends_on_its_api() {
    let f = Fixture::new();
    f.replace(
        "crates/modules/notes/api/Cargo.toml",
        "[lints]",
        "wrapt-tasks-api = { path = \"../../tasks/api\" }\n\n[lints]",
    );
    // tasks has no migrations yet; notes (which depends on tasks-api) is already listed.
    f.remove_file("crates/modules/tasks/impl/sqlx.toml");
    f.remove_dir("crates/modules/tasks/impl/migrations");
    f.remove_dir("crates/modules/tasks/impl/.sqlx");
    f.replace(
        MIGRATORS,
        "[[migrator]]\nschema = \"tasks\"\ncrate = \"wrapt-tasks\"\npath = \"crates/modules/tasks/impl\"\n",
        "",
    );
    assert_eq!(schemas_in_order(&f), ["graph", "events", "audit", "notes"]);
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", Some("tasks"), false, "init"),
        VERSION,
    )
    .expect("scaffolds");
    grant_module(&f, "wrapt-tasks");
    assert_eq!(
        schemas_in_order(&f),
        ["graph", "events", "audit", "tasks", "notes"]
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn a_new_module_goes_after_a_listed_one_its_api_depends_on() {
    let f = Fixture::new();
    f.replace(
        "crates/modules/tasks/api/Cargo.toml",
        "[lints]",
        "wrapt-notes-api = { path = \"../../notes/api\" }\n\n[lints]",
    );
    f.remove_file("crates/modules/tasks/impl/sqlx.toml");
    f.remove_dir("crates/modules/tasks/impl/migrations");
    f.remove_dir("crates/modules/tasks/impl/.sqlx");
    f.replace(
        MIGRATORS,
        "[[migrator]]\nschema = \"tasks\"\ncrate = \"wrapt-tasks\"\npath = \"crates/modules/tasks/impl\"\n",
        "",
    );
    add_module(&f, "meetings");
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-meetings", Some("meetings"), false, "init"),
        VERSION,
    )
    .expect("meetings");
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", Some("tasks"), false, "init"),
        VERSION,
    )
    .expect("tasks");
    grant_module(&f, "wrapt-meetings");
    grant_module(&f, "wrapt-tasks");
    assert_eq!(
        schemas_in_order(&f),
        ["graph", "events", "audit", "notes", "meetings", "tasks"]
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

// ---- new-grants (KR4 plan D5) ----

fn grants_for(package: &str) -> NewGrants {
    NewGrants {
        package: package.to_string(),
    }
}

#[test]
fn new_grants_arguments() {
    let Command::NewGrants {
        package,
        manifest_path,
    } = parse(&["new-grants", "--package", "wrapt-tasks"])
    else {
        panic!("not new-grants");
    };
    assert_eq!(package, "wrapt-tasks");
    assert_eq!(manifest_path, None);
    assert!(Cli::try_parse_from(["xtask", "new-grants"]).is_err());
}

#[test]
fn new_grants_writes_the_header_the_schema_grant_and_one_grant_per_table() {
    let f = Fixture::new();
    // Drop the fixture's own grants so the command's output is all the crate has.
    f.remove_file("crates/modules/tasks/impl/migrations/20261021000050_graph_grants.sql");
    assert!(!f.arch().violations.is_empty(), "now incomplete");
    let out =
        scaffold::new_grants(&f.load(), &grants_for("wrapt-tasks"), VERSION).expect("scaffolds");
    let rel = format!("crates/modules/tasks/impl/migrations/{VERSION}_graph_grants.sql");
    assert_eq!(out.created, vec![rel.clone()]);
    assert_eq!(out.exports, None);
    let text = f.read(&rel);
    assert!(
        text.contains("SET lock_timeout = '5s';\nSET statement_timeout = '60s';\n\n"),
        "{text}"
    );
    let statements: Vec<&str> = text.lines().filter(|l| l.starts_with("GRANT")).collect();
    assert_eq!(
        statements,
        [
            "GRANT USAGE ON SCHEMA graph TO harness_tasks;",
            "GRANT SELECT, INSERT, UPDATE ON graph.entity TO harness_tasks;",
            "GRANT SELECT, INSERT, UPDATE, DELETE ON graph.link TO harness_tasks;",
        ]
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn new_grants_uses_the_schema_of_the_sqlx_toml_for_a_fixture_crate() {
    let f = Fixture::new();
    f.add_crate("crates/fixtures/foo", "wrapt-fixture-foo", "");
    f.add_member("crates/fixtures/foo");
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-fixture-foo", Some("fx_foo"), false, "init"),
        VERSION,
    )
    .expect("first migration");
    f.write(
        "crates/fixtures/foo/migrations/20261022101500_init.sql",
        "SET lock_timeout = '5s';\nCREATE TABLE fx_foo.t (id uuid PRIMARY KEY);\n",
    );
    scaffold::new_grants(
        &f.load(),
        &grants_for("wrapt-fixture-foo"),
        "20261022101600",
    )
    .expect("scaffolds");
    let text = f.read("crates/fixtures/foo/migrations/20261022101600_graph_grants.sql");
    assert!(
        text.contains("GRANT USAGE ON SCHEMA graph TO harness_fx_foo;"),
        "{text}"
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn new_grants_fails_clearly_for_the_wrong_kind_of_crate() {
    let f = Fixture::new();
    let ws = f.load();
    let err = scaffold::new_grants(&ws, &grants_for("wrapt-graph"), VERSION).expect_err("platform");
    assert!(
        err.to_string().contains("wrapt-graph is a platform crate"),
        "{err}"
    );
    let err = scaffold::new_grants(&ws, &grants_for("wrapt-tasks-api"), VERSION).expect_err("api");
    assert!(err.to_string().contains("owns no schema"), "{err}");
    let err = scaffold::new_grants(&ws, &grants_for("wrapt-nope"), VERSION).expect_err("unknown");
    assert!(
        err.to_string().contains("is not a workspace member"),
        "{err}"
    );

    f.remove_file("crates/modules/tasks/impl/sqlx.toml");
    let err = scaffold::new_grants(&f.load(), &grants_for("wrapt-tasks"), VERSION)
        .expect_err("no sqlx.toml");
    let msg = err.to_string();
    assert!(msg.contains("wrapt-tasks has no sqlx.toml"), "{msg}");
    assert!(msg.contains("cargo xtask new-migration"), "{msg}");
}

#[test]
fn new_grants_needs_a_grants_file_and_a_free_version_and_writes_nothing_on_error() {
    let f = Fixture::new();
    let dir = "crates/modules/tasks/impl/migrations";
    let before = std::fs::read_dir(f.path(dir)).expect("dir").count();
    let err = scaffold::new_grants(&f.load(), &grants_for("wrapt-tasks"), "20261021000050")
        .expect_err("taken");
    assert!(err.to_string().contains("already exists"), "{err}");
    f.write("crates/platform/graph/grants.toml", "[[schema\n");
    let err = scaffold::new_grants(&f.load(), &grants_for("wrapt-tasks"), VERSION)
        .expect_err("malformed");
    assert!(
        err.to_string().contains("grants.toml: does not parse"),
        "{err}"
    );
    f.remove_file("crates/platform/graph/grants.toml");
    let err =
        scaffold::new_grants(&f.load(), &grants_for("wrapt-tasks"), VERSION).expect_err("none");
    assert!(err.to_string().contains("nothing to grant"), "{err}");
    assert_eq!(std::fs::read_dir(f.path(dir)).expect("dir").count(), before);
}

// ---- new-prefix (KR4 plan D5, T3) ----

fn prefix_for(prefix: &str, package: &str) -> NewPrefix {
    NewPrefix {
        prefix: prefix.to_string(),
        package: package.to_string(),
    }
}

#[test]
fn new_prefix_arguments() {
    let Command::NewPrefix {
        prefix,
        package,
        manifest_path,
    } = parse(&["new-prefix", "XY", "--package", "wrapt-tasks"])
    else {
        panic!("not new-prefix");
    };
    assert_eq!(prefix, "XY");
    assert_eq!(package, "wrapt-tasks");
    assert_eq!(manifest_path, None);
    assert!(Cli::try_parse_from(["xtask", "new-prefix", "XY"]).is_err());
    assert!(Cli::try_parse_from(["xtask", "new-prefix", "--package", "wrapt-tasks"]).is_err());
}

#[test]
fn new_prefix_writes_the_sequence_and_the_grant_with_the_keyseq_statements() {
    use wrapt_core::refs::{Prefix, keyseq};
    let f = Fixture::new();
    let out = scaffold::new_prefix(&f.load(), &prefix_for("XY", "wrapt-tasks"), VERSION)
        .expect("scaffolds");
    let graph = format!("crates/platform/graph/migrations/{VERSION}_prefix_xy.sql");
    let tasks = "crates/modules/tasks/impl/migrations/20261022101501_grant_key_seq_xy.sql";
    assert_eq!(out.created, vec![graph.clone(), tasks.to_string()]);
    assert_eq!(out.exports, None);
    let header = "SET lock_timeout = '5s';\nSET statement_timeout = '60s';\n\n";
    let p = Prefix::new("XY");
    let g = f.read(&graph);
    assert!(g.contains(header), "{g}");
    assert!(
        g.ends_with(&format!("{}\n", keyseq::create_sequence_sql(p))),
        "{g}"
    );
    let t = f.read(tasks);
    assert!(t.contains(header), "{t}");
    let grant = keyseq::grant_usage_sql(p, "harness_tasks").expect("role");
    assert!(t.ends_with(&format!("{grant}\n")), "{t}");
    assert!(
        graph.rsplit('/').next() < tasks.rsplit('/').next(),
        "graph first"
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn new_prefix_uses_the_schema_of_the_sqlx_toml_for_a_fixture_crate() {
    let f = Fixture::new();
    f.add_crate("crates/fixtures/foo", "wrapt-fixture-foo", "");
    f.add_member("crates/fixtures/foo");
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-fixture-foo", Some("fx_foo"), false, "init"),
        VERSION,
    )
    .expect("first migration");
    scaffold::new_prefix(
        &f.load(),
        &prefix_for("T", "wrapt-fixture-foo"),
        "20261022101659",
    )
    .expect("scaffolds");
    // the second after :59 rolls over the minute
    let text = f.read("crates/fixtures/foo/migrations/20261022101700_grant_key_seq_t.sql");
    assert!(
        text.contains("GRANT USAGE ON SEQUENCE graph.key_seq_t TO harness_fx_foo;"),
        "{text}"
    );
}

#[test]
fn new_prefix_rejects_bad_prefixes_and_crates_and_writes_nothing() {
    let f = Fixture::new();
    let count = |dir: &str| std::fs::read_dir(f.path(dir)).expect("dir").count();
    let (g, t) = (
        count("crates/platform/graph/migrations"),
        count("crates/modules/tasks/impl/migrations"),
    );
    let run = |prefix: &str, package: &str| {
        scaffold::new_prefix(&f.load(), &prefix_for(prefix, package), VERSION)
            .expect_err("rejected")
            .to_string()
    };
    for bad in ["xy", "ABCDE", "X1", "", "Xy", "X-"] {
        let msg = run(bad, "wrapt-tasks");
        assert!(msg.contains("prefix"), "{bad:?}: {msg}");
    }
    assert!(run("XY", "wrapt-graph").contains("platform crate"));
    assert!(run("XY", "wrapt-tasks-api").contains("owns no schema"));
    assert!(run("XY", "wrapt-nope").contains("is not a workspace member"));
    f.remove_file("crates/modules/tasks/impl/sqlx.toml");
    let msg = run("XY", "wrapt-tasks");
    assert!(msg.contains("wrapt-tasks has no sqlx.toml"), "{msg}");
    assert_eq!(count("crates/platform/graph/migrations"), g);
    assert_eq!(count("crates/modules/tasks/impl/migrations"), t);
}

#[test]
fn new_prefix_needs_wrapt_graph_and_free_versions() {
    let f = Fixture::new();
    let count = |dir: &str| std::fs::read_dir(f.path(dir)).expect("dir").count();
    // the owner's second is taken: nothing is written, not even graph's file
    f.write(
        "crates/modules/tasks/impl/migrations/20261022101501_other.sql",
        "SET lock_timeout = '5s';\n",
    );
    let before = count("crates/platform/graph/migrations");
    let err = scaffold::new_prefix(&f.load(), &prefix_for("XY", "wrapt-tasks"), VERSION)
        .expect_err("taken");
    assert!(err.to_string().contains("already exists"), "{err}");
    assert_eq!(count("crates/platform/graph/migrations"), before);
    // graph's version is taken
    let err = scaffold::new_prefix(
        &f.load(),
        &prefix_for("XY", "wrapt-tasks"),
        "20261021000001",
    )
    .expect_err("taken");
    assert!(err.to_string().contains("already exists"), "{err}");
    // no wrapt-graph in the workspace
    f.remove_member("crates/platform/graph");
    let err = scaffold::new_prefix(&f.load(), &prefix_for("XY", "wrapt-tasks"), VERSION)
        .expect_err("no graph");
    assert!(err.to_string().contains("wrapt-graph"), "{err}");
}

// ---- a crate that owns two schemas (ADR-0006 plan D1) ----

const EVENTS: &str = "crates/platform/events";

/// The stub as it is before its audit schema exists: one entry, no `migrations-audit/`.
fn events_only(f: &Fixture) {
    f.remove_dir(&format!("{EVENTS}/migrations-audit"));
    f.replace(
        MIGRATORS,
        "[[migrator]]\nschema = \"audit\"\ncrate = \"wrapt-events\"\n\
         path = \"crates/platform/events\"\nmigrations = \"migrations-audit\"\n\
         privileges = \"append-only\"\n\n",
        "",
    );
    assert_eq!(schemas_in_order(f), ["graph", "events", "tasks", "notes"]);
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn a_second_schema_creates_its_directory_and_entry_at_a_valid_position_the_first_time() {
    let f = Fixture::new();
    events_only(&f);
    let out = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-events", Some("audit"), false, "create_audit_more"),
        VERSION,
    )
    .expect("scaffolds");
    assert_eq!(
        out.created,
        vec![
            format!("{EVENTS}/migrations-audit/{VERSION}_create_audit_more.sql"),
            MIGRATORS.to_string()
        ]
    );
    assert!(out.exports.is_none());
    assert_eq!(
        schemas_in_order(&f),
        ["graph", "events", "audit", "tasks", "notes"]
    );
    let entries = xtask::migrations::load_entries(f.root())
        .expect("loads")
        .expect("exists");
    let audit = entries.iter().find(|e| e.schema == "audit").expect("audit");
    assert_eq!(audit.krate, "wrapt-events");
    assert_eq!(audit.migrations, "migrations-audit");
    // The migration is written for the second schema, and the crate's sqlx.toml is untouched.
    let text = f.read(&format!(
        "{EVENTS}/migrations-audit/{VERSION}_create_audit_more.sql"
    ));
    assert!(text.contains("audit"), "{text}");
    assert!(
        f.read(&format!("{EVENTS}/sqlx.toml"))
            .contains("events._sqlx_migrations")
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn a_second_schema_writes_into_its_directory_afterwards() {
    let f = Fixture::new();
    let before = f.read(MIGRATORS);
    let out = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-events", Some("audit"), false, "add_audit_index"),
        VERSION,
    )
    .expect("scaffolds");
    assert_eq!(
        out.created,
        vec![format!(
            "{EVENTS}/migrations-audit/{VERSION}_add_audit_index.sql"
        )]
    );
    assert_eq!(f.read(MIGRATORS), before, "no entry is added twice");
    // The default schema still goes to migrations/, with or without --schema.
    for schema in [Some("events"), None] {
        let version = if schema.is_some() {
            "20261022101501"
        } else {
            "20261022101502"
        };
        let out = scaffold::new_migration(
            &f.load(),
            &opts("wrapt-events", schema, false, "add_event_index"),
            version,
        )
        .expect("scaffolds");
        assert_eq!(
            out.created,
            vec![format!("{EVENTS}/migrations/{version}_add_event_index.sql")]
        );
    }
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn a_third_schema_for_a_crate_that_owns_two_names_both() {
    let f = Fixture::new();
    let before = f.read(MIGRATORS);
    let err = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-events", Some("other"), false, "init"),
        VERSION,
    )
    .expect_err("neither schema");
    let msg = err.to_string();
    assert!(msg.contains("events and audit"), "{msg}");
    assert!(msg.contains("--schema other"), "{msg}");
    assert_eq!(f.read(MIGRATORS), before);
    assert!(!f.path(&format!("{EVENTS}/migrations-other")).exists());
}

#[test]
fn a_second_schema_must_be_valid_for_the_crates_group() {
    let f = Fixture::new();
    events_only(&f);
    // `tasks` is a module schema and owned by another crate; a platform crate cannot take it.
    let err = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-events", Some("tasks"), false, "init"),
        VERSION,
    )
    .expect_err("not a platform schema");
    assert!(err.to_string().contains("not a platform schema"), "{err}");
    assert!(!f.path(&format!("{EVENTS}/migrations-tasks")).exists());
}

#[test]
fn inserting_a_second_entry_writes_the_directory_and_privileges_keys_only_when_needed() {
    // The default entry has neither key; a second one has `migrations`, and `privileges` stays
    // out until someone sets it (append-only is set by hand, see ADR-0003).
    let f = Fixture::new();
    events_only(&f);
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-events", Some("audit"), false, "init"),
        VERSION,
    )
    .expect("scaffolds");
    let text = f.read(MIGRATORS);
    assert!(
        text.contains("schema = \"audit\"\ncrate = \"wrapt-events\"\npath = \"crates/platform/events\"\nmigrations = \"migrations-audit\"\n"),
        "{text}"
    );
    assert!(!text.contains("privileges"), "{text}");
}

// ---- squawk lints every declared directory ----

#[test]
fn squawk_collects_each_directory_the_order_file_declares() {
    let f = Fixture::new();
    let files = db::squawk_files(f.root());
    assert!(
        files.contains(&format!(
            "{EVENTS}/migrations-audit/20261021000002_create_audit.sql"
        )),
        "{files:?}"
    );
    assert!(
        files.contains(&format!(
            "{EVENTS}/migrations/20261021000001_create_events.sql"
        )),
        "{files:?}"
    );
    // Only files named *.sql, and each file once.
    f.write(&format!("{EVENTS}/migrations-audit/notes.txt"), "x");
    let again = db::squawk_files(f.root());
    assert_eq!(again, files);
    let mut unique = again.clone();
    unique.dedup();
    assert_eq!(unique, again);
    // An undeclared directory with another name is not collected; a declared one is, whatever
    // its name, so the order file stays the single source.
    f.write(
        &format!("{EVENTS}/migrations-other/20261021000009_x.sql"),
        "x",
    );
    assert_eq!(db::squawk_files(f.root()), files);
}

/// Copy the repository's squawk config into the fixture and run squawk there.
fn squawk_exit(f: &Fixture) -> i32 {
    let config =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.squawk.toml"))
            .expect("repository .squawk.toml");
    f.write(".squawk.toml", &config);
    db::squawk_in(f.root()).expect("squawk runs")
}

#[test]
fn squawk_fails_on_an_unsafe_statement_in_the_second_directory() {
    if !db::squawk_installed() {
        // squawk is not installed (CI installs it): nothing to prove here.
        return;
    }
    let f = Fixture::new();
    assert_eq!(squawk_exit(&f), 0, "the clean stub passes squawk");

    // The same statement in migrations/ fails too, so the control is meaningful.
    let unsafe_sql = "\nALTER TABLE {t} ADD COLUMN y int NOT NULL;\n";
    let g = Fixture::new();
    g.append(
        &format!("{EVENTS}/migrations/20261021000001_create_events.sql"),
        &unsafe_sql.replace("{t}", "events.outbox"),
    );
    assert_ne!(squawk_exit(&g), 0, "unsafe statement in migrations/");

    f.append(
        &format!("{EVENTS}/migrations-audit/20261021000002_create_audit.sql"),
        &unsafe_sql.replace("{t}", "audit.entry"),
    );
    assert_ne!(squawk_exit(&f), 0, "unsafe statement in migrations-audit/");
}

const EVENTS_MANIFEST: &str = "crates/platform/events/Cargo.toml";
const NOTES_IMPL_MANIFEST: &str = "crates/modules/notes/impl/Cargo.toml";

/// Make a fixture member use query macros and declare `sqlx`.
fn use_macros(f: &Fixture, manifest: &str, src: &str) {
    declare_sqlx(f, manifest);
    f.write(src, QUERY_SRC);
}

/// Add a dev-dependency on another fixture member (`name` at `path`, relative to the manifest).
fn dev_dep(f: &Fixture, manifest: &str, name: &str, path: &str) {
    f.replace(
        manifest,
        "[lints]",
        &format!("[dev-dependencies]\n{name} = {{ path = \"{path}\" }}\n\n[lints]"),
    );
}

#[test]
fn sqlx_prepare_puts_a_dev_dependency_before_the_crate_that_needs_it() {
    let f = Fixture::new();
    use_macros(&f, EVENTS_MANIFEST, "crates/platform/events/src/lib.rs");
    use_macros(
        &f,
        TASKS_IMPL_MANIFEST,
        "crates/modules/tasks/impl/src/lib.rs",
    );
    // wrapt-events sorts first but dev-depends on wrapt-tasks.
    dev_dep(
        &f,
        EVENTS_MANIFEST,
        "wrapt-tasks",
        "../../modules/tasks/impl",
    );
    assert_eq!(
        prepared_dirs(&f),
        vec![
            f.path("crates/modules/tasks/impl"),
            f.path("crates/platform/events")
        ]
    );
}

#[test]
fn sqlx_prepare_respects_a_dependency_through_a_member_that_is_not_planned() {
    let f = Fixture::new();
    use_macros(&f, EVENTS_MANIFEST, "crates/platform/events/src/lib.rs");
    use_macros(
        &f,
        TASKS_IMPL_MANIFEST,
        "crates/modules/tasks/impl/src/lib.rs",
    );
    // events -> notes (no macros, not planned) -> tasks.
    dev_dep(
        &f,
        EVENTS_MANIFEST,
        "wrapt-notes",
        "../../modules/notes/impl",
    );
    declare(
        &f,
        NOTES_IMPL_MANIFEST,
        "wrapt-tasks = { path = \"../../tasks/impl\" }",
    );
    assert_eq!(
        prepared_dirs(&f),
        vec![
            f.path("crates/modules/tasks/impl"),
            f.path("crates/platform/events")
        ]
    );
}

#[test]
fn sqlx_prepare_tolerates_a_dev_dependency_cycle_deterministically() {
    let f = Fixture::new();
    use_macros(&f, EVENTS_MANIFEST, "crates/platform/events/src/lib.rs");
    use_macros(
        &f,
        TASKS_IMPL_MANIFEST,
        "crates/modules/tasks/impl/src/lib.rs",
    );
    dev_dep(
        &f,
        EVENTS_MANIFEST,
        "wrapt-tasks",
        "../../modules/tasks/impl",
    );
    dev_dep(
        &f,
        TASKS_IMPL_MANIFEST,
        "wrapt-events",
        "../../../platform/events",
    );
    let first = prepared_dirs(&f);
    assert_eq!(first.len(), 2);
    // The edge that closes the cycle is ignored: events is visited first and pulls tasks in.
    assert_eq!(
        first,
        vec![
            f.path("crates/modules/tasks/impl"),
            f.path("crates/platform/events")
        ]
    );
    assert_eq!(prepared_dirs(&f), first);
}

#[test]
fn sqlx_prepare_keeps_alphabetical_order_for_independent_crates() {
    let f = Fixture::new();
    use_macros(&f, EVENTS_MANIFEST, "crates/platform/events/src/lib.rs");
    use_macros(
        &f,
        NOTES_IMPL_MANIFEST,
        "crates/modules/notes/impl/src/lib.rs",
    );
    use_macros(
        &f,
        TASKS_IMPL_MANIFEST,
        "crates/modules/tasks/impl/src/lib.rs",
    );
    assert_eq!(
        prepared_dirs(&f),
        vec![
            f.path("crates/platform/events"),
            f.path("crates/modules/notes/impl"),
            f.path("crates/modules/tasks/impl")
        ]
    );
}

// ---- the build script that tracks the migrations directory ----

const TASKS_BUILD: &str = "crates/modules/tasks/impl/build.rs";
const TASKS_DIR: &str = "crates/modules/tasks/impl";

#[test]
fn a_build_script_without_the_line_gets_it_after_fn_main_and_nothing_else_changes() {
    let f = Fixture::new();
    let before = "//! Docs.\n\n#[allow(clippy::print_stdout)] // x\nfn main() {\n    println!(\"cargo:rerun-if-changed=prompts\");\n}\n";
    f.write(TASKS_BUILD, before);
    let out = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", None, false, "add_due"),
        VERSION,
    )
    .expect("scaffolds");
    assert_eq!(
        out.created,
        vec![
            format!("{TASKS_DIR}/migrations/{VERSION}_add_due.sql"),
            TASKS_BUILD.to_string()
        ]
    );
    assert_eq!(
        f.read(TASKS_BUILD),
        before.replace(
            "fn main() {\n",
            "fn main() {\n    println!(\"cargo:rerun-if-changed=migrations\");\n"
        )
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
    // Running again changes nothing and lists nothing.
    let again = f.read(TASKS_BUILD);
    let out = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", None, false, "add_more"),
        "20261022101501",
    )
    .expect("scaffolds");
    assert_eq!(out.created.len(), 1, "{:?}", out.created);
    assert_eq!(f.read(TASKS_BUILD), again);
}

#[test]
fn a_build_script_that_has_the_line_is_left_alone() {
    let f = Fixture::new();
    let before = "fn main() {\n    println!(\"cargo::rerun-if-changed=migrations\");\n}\n// tail";
    f.write(TASKS_BUILD, before);
    let out = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", None, false, "add_due"),
        VERSION,
    )
    .expect("scaffolds");
    assert_eq!(out.created.len(), 1, "{:?}", out.created);
    assert_eq!(f.read(TASKS_BUILD), before);
}

#[test]
fn a_second_schema_adds_its_own_line_to_the_build_script() {
    let f = Fixture::new();
    events_only(&f);
    let build = format!("{EVENTS}/build.rs");
    f.write(
        &build,
        "fn main() {\n    println!(\"cargo:rerun-if-changed=migrations\");\n}\n",
    );
    let out = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-events", Some("audit"), false, "create_audit_more"),
        VERSION,
    )
    .expect("scaffolds");
    assert_eq!(
        out.created,
        vec![
            format!("{EVENTS}/migrations-audit/{VERSION}_create_audit_more.sql"),
            build.clone(),
            MIGRATORS.to_string()
        ]
    );
    assert_eq!(
        f.read(&build),
        "fn main() {\n    println!(\"cargo:rerun-if-changed=migrations-audit\");\n    \
         println!(\"cargo:rerun-if-changed=migrations\");\n}\n"
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

#[test]
fn a_build_script_without_fn_main_bails_before_anything_is_written() {
    let f = Fixture::new();
    let broken = "fn main()\n{\n    println!(\"cargo:rerun-if-changed=prompts\");\n}\n";
    f.write(TASKS_BUILD, broken);
    let before = f.read(MIGRATORS);
    let err = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", None, false, "add_due"),
        VERSION,
    )
    .expect_err("cannot edit");
    let msg = err.to_string();
    assert!(msg.contains(TASKS_BUILD), "{msg}");
    assert!(msg.contains("fn main() {"), "{msg}");
    assert!(msg.contains("cargo:rerun-if-changed=migrations"), "{msg}");
    assert_eq!(f.read(TASKS_BUILD), broken);
    assert_eq!(f.read(MIGRATORS), before);
    assert!(
        !f.path(&format!("{TASKS_DIR}/migrations/{VERSION}_add_due.sql"))
            .exists()
    );

    // A first migration: nothing is created either.
    add_module(&f, "meetings");
    let dir = "crates/modules/meetings/impl";
    f.write(&format!("{dir}/build.rs"), broken);
    scaffold::new_migration(
        &f.load(),
        &opts("wrapt-meetings", Some("meetings"), false, "init"),
        VERSION,
    )
    .expect_err("cannot edit");
    assert!(!f.path(&format!("{dir}/sqlx.toml")).exists());
    assert!(!f.path(&format!("{dir}/migrations")).exists());
    assert_eq!(f.read(MIGRATORS), before);
}

#[test]
fn a_custom_build_path_is_the_one_that_is_edited() {
    let f = Fixture::new();
    f.remove_file(TASKS_BUILD);
    f.replace(
        &format!("{TASKS_DIR}/Cargo.toml"),
        "publish = false\n",
        "publish = false\nbuild = \"build/main.rs\"\n",
    );
    let custom = format!("{TASKS_DIR}/build/main.rs");
    f.write(
        &custom,
        "fn main() {\n    println!(\"cargo:rerun-if-changed=prompts\");\n}\n",
    );
    let out = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", None, false, "add_due"),
        VERSION,
    )
    .expect("scaffolds");
    assert!(out.created.contains(&custom), "{:?}", out.created);
    assert!(!f.path(TASKS_BUILD).exists());
    assert_eq!(
        f.read(&custom),
        "fn main() {\n    println!(\"cargo:rerun-if-changed=migrations\");\n    println!(\"cargo:rerun-if-changed=prompts\");\n}\n"
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}

// ---- comments never count as the directive; a script that tracks the package is not narrowed ----

#[test]
fn an_unparsable_build_script_bails_before_anything_is_written() {
    let f = Fixture::new();
    let broken = "fn main() { \"unterminated\n";
    f.write(TASKS_BUILD, broken);
    let before = f.read(MIGRATORS);
    let err = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", None, false, "add_due"),
        VERSION,
    )
    .expect_err("cannot parse");
    assert!(
        err.to_string().contains("does not parse as Rust tokens"),
        "{err}"
    );
    assert_eq!(f.read(TASKS_BUILD), broken);
    assert_eq!(f.read(MIGRATORS), before);
    assert!(
        !f.path(&format!("{TASKS_DIR}/migrations/{VERSION}_add_due.sql"))
            .exists()
    );
}

#[test]
fn a_build_script_with_no_rerun_directive_is_not_narrowed() {
    let f = Fixture::new();
    let script = "fn main() {\n    generate();\n}\n";
    f.write(TASKS_BUILD, script);
    let before = f.read(MIGRATORS);
    let err = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", None, false, "add_due"),
        VERSION,
    )
    .expect_err("would narrow");
    let msg = err.to_string();
    assert!(msg.contains("rerun-if"), "{msg}");
    assert!(msg.contains("cargo:rerun-if-changed=migrations"), "{msg}");
    assert_eq!(f.read(TASKS_BUILD), script);
    assert_eq!(f.read(MIGRATORS), before);
    assert!(
        !f.path(&format!("{TASKS_DIR}/migrations/{VERSION}_add_due.sql"))
            .exists()
    );
}

#[test]
fn a_commented_migrations_line_beside_an_active_directive_gets_the_real_line() {
    let f = Fixture::new();
    f.write(
        TASKS_BUILD,
        "fn main() {\n    /* println!(\"cargo:rerun-if-changed=migrations\"); */\n    println!(\"cargo:rerun-if-changed=prompts\");\n}\n",
    );
    let out = scaffold::new_migration(
        &f.load(),
        &opts("wrapt-tasks", None, false, "add_due"),
        VERSION,
    )
    .expect("scaffolds");
    assert!(out.created.contains(&TASKS_BUILD.to_string()));
    assert_eq!(
        f.read(TASKS_BUILD),
        "fn main() {\n    println!(\"cargo:rerun-if-changed=migrations\");\n    /* println!(\"cargo:rerun-if-changed=migrations\"); */\n    println!(\"cargo:rerun-if-changed=prompts\");\n}\n"
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
}
