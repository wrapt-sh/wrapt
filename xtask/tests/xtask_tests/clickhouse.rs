//! ClickHouse schema crates in the fixture workspace (DT2 plan, D8): the Postgres tooling skips
//! their `migrations/` and arch-check lints them.

use crate::support;

use support::Fixture;
use xtask::db;

const DIR: &str = "crates/modules/analytics/clickhouse";
const FILE: &str = "20261027100000_databases.sql";

fn add_schema_crate(f: &Fixture, sql: &str) {
    f.add_crate(DIR, "wrapt-analytics-clickhouse", "");
    f.add_member(DIR);
    f.write(
        &format!("{DIR}/clickhouse.toml"),
        "owner = \"analytics\"\ndatabases = [\"analytics\", \"dim\"]\nledger = \"analytics\"\nread_contract = []\n",
    );
    f.write(
        &format!("{DIR}/src/lib.rs"),
        &format!("//! x\npub const A: &str = include_str!(\"../migrations/{FILE}\");\n"),
    );
    f.write(&format!("{DIR}/migrations/{FILE}"), sql);
}

#[test]
fn a_clickhouse_schema_crate_needs_no_migrators_entry_and_is_not_squawk_linted() {
    let f = Fixture::new();
    add_schema_crate(
        &f,
        "CREATE DATABASE IF NOT EXISTS ${analytics};\nCREATE DATABASE IF NOT EXISTS ${dim};\n",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
    let files = db::squawk_files(f.root());
    assert!(
        files.iter().all(|p| !p.contains("analytics/clickhouse")),
        "{files:?}"
    );
    assert!(
        !files.is_empty(),
        "the Postgres migrations are still listed"
    );
}

#[test]
fn arch_check_reports_clickhouse_lint_violations() {
    let f = Fixture::new();
    add_schema_crate(
        &f,
        "CREATE TABLE ${analytics}.t (a UInt8) ENGINE = Memory;\n",
    );
    let v = f.arch().violations;
    assert!(
        v.iter()
            .any(|l| l.starts_with("error: ") && l.contains(FILE) && l.contains("IF NOT EXISTS")),
        "{v:?}"
    );
}

#[test]
fn a_foreign_owner_fixture_may_read_the_contract_but_not_alter_it() {
    let f = Fixture::new();
    add_schema_crate(
        &f,
        "CREATE DATABASE IF NOT EXISTS ${analytics};\nCREATE DATABASE IF NOT EXISTS ${dim};\n",
    );
    f.replace(
        &format!("{DIR}/clickhouse.toml"),
        "read_contract = []",
        "read_contract = [\"analytics.experiment_exposures\"]",
    );
    let rev = "crates/modules/revenue/clickhouse";
    f.add_crate(rev, "wrapt-revenue-clickhouse", "");
    f.add_member(rev);
    f.write(&format!("{rev}/clickhouse.toml"), "owner = \"revenue\"\ndatabases = [\"revenue\"]\nledger = \"revenue\"\nread_contract = []\n");
    f.write(
        &format!("{rev}/src/lib.rs"),
        &format!("pub const A: &str = include_str!(\"../migrations/{FILE}\");\n"),
    );
    f.write(
        &format!("{rev}/migrations/{FILE}"),
        "CREATE VIEW IF NOT EXISTS ${revenue}.v AS SELECT * FROM ${analytics}.experiment_exposures;\n",
    );
    assert_eq!(f.arch().violations, Vec::<String>::new());
    f.write(
        &format!("{rev}/migrations/{FILE}"),
        "ALTER TABLE ${analytics}.experiment_exposures ADD COLUMN IF NOT EXISTS x UInt8;\n",
    );
    let v = f.arch().violations;
    assert!(v.iter().any(|l| l.contains("may write only")), "{v:?}");
}
