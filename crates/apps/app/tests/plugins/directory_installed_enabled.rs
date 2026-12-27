//! The Directory is installed and enabled on every installation (DR3, ADR-0126 section 2): a
//! freshly migrated database lists it as an enabled first-party native module with its version
//! row, and the previous release's plugin statements still run against it. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::n1_check;

use n1_check::{fixture, n1_startup_check};
use sqlx::{AssertSqlSafe, Executor, Row, SqlSafeStr};
use wrapt_testkit::TestDb;

#[tokio::test]
async fn directory_installed_enabled() {
    let t = TestDb::new().await.unwrap();
    let row = sqlx::query(
        "SELECT marketplace_id, tier, kind, installed_version, state \
         FROM plugins.plugin WHERE id = 'directory'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("marketplace_id"), "first-party");
    assert_eq!(row.get::<String, _>("tier"), "native");
    assert_eq!(row.get::<String, _>("kind"), "module");
    assert_eq!(row.get::<String, _>("installed_version"), "0.1.0");
    assert_eq!(row.get::<String, _>("state"), "enabled");
    let versions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM plugins.plugin_version WHERE plugin_id = 'directory' AND version = '0.1.0'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(versions, 1);
}

/// The statements of an earlier release (before the Directory), frozen verbatim:
/// listing the plugins, locked, as the lifecycle does at start-up. The `directory` row is
/// unknown to that binary. Never regenerate; a later release adds its own frozen copy.
const N1_DIRECTORY_STATEMENTS: &[&str] = &[
    "SELECT id, marketplace_id, tier, kind, installed_version, state, updated_at \
     FROM plugins.plugin ORDER BY id",
    "SELECT id, marketplace_id, tier, kind, installed_version, state, updated_at \
     FROM plugins.plugin ORDER BY id FOR UPDATE",
];

#[tokio::test]
async fn the_previous_release_lists_plugins_with_the_unknown_directory_row() {
    let t = TestDb::new().await.unwrap();
    let schema: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.schemata WHERE schema_name = 'directory'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(schema, 1, "the new schema exists");
    for sql in N1_DIRECTORY_STATEMENTS {
        let mut tx = t.db().pool().begin().await.unwrap();
        tx.execute("SET LOCAL ROLE harness_plugins").await.unwrap();
        let rows = tx
            .fetch_all(AssertSqlSafe((*sql).to_owned()))
            .await
            .unwrap();
        assert!(
            rows.iter().any(|r| r.get::<String, _>("id") == "directory"),
            "the unknown row is listed"
        );
        tx.rollback().await.unwrap();
    }
    // The frozen N-1 schema history ignores the schema it does not know and is still a prefix.
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// The CRM's write statements of an earlier release (before the Directory's
/// back-fill table), frozen verbatim. That binary writes the CRM's rows without the mirror (the
/// Directory sees drift, which its checker reports and the back-fill repairs on roll-forward) and
/// knows nothing of `crm.directory_backfill`. Never regenerate; a later release adds its own
/// frozen copy.
const N1_CRM_WRITE_STATEMENTS: &[&str] = &[
    "UPDATE crm.company SET version=$2, name=$3, status=$4, owner_id=$5, website=$6, source=$7, \
     relationship=$8, custom=$9, updated_at=$10, updated_by=$11, updated_via=$12, deleted_at=$13 \
     WHERE id=$1",
    "INSERT INTO crm.company (id, number, visibility, acl_principals, created_at, updated_at, \
     created_by, updated_by, created_via, updated_via, name, status, owner_id, website, source, \
     origin, relationship, custom, project_id) \
     VALUES ($1,$2,$3,$4,$5,$5,$6,$6,$7,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)",
    "UPDATE crm.person SET version=$2, full_name=$3, phone=$4, linkedin_url=$5, title=$6, \
     status=$7, custom=$8, last_seen_at=$9, last_meeting_at=$10, updated_at=$11, updated_by=$12, \
     updated_via=$13 WHERE id=$1",
    "INSERT INTO crm.person (id, number, visibility, acl_principals, created_at, updated_at, \
     created_by, updated_by, created_via, updated_via, full_name, phone, linkedin_url, title, \
     status, origin, custom, last_seen_at, project_id) \
     VALUES ($1,$2,$3,$4,$5,$5,$6,$6,$7,$7,$8,$9,$10,$11,$12,$13,$14,$5,$15)",
    "INSERT INTO crm.person_email (email, match_key, person_id, is_primary, source, created_at, project_id) \
     VALUES ($1,$2,$3,$4,'manual',$5,$6)",
    "INSERT INTO crm.company_domain (domain, company_id, is_primary, source, created_at, project_id) \
     VALUES ($1,$2,$3,$4,$5,$6)",
];

#[tokio::test]
async fn the_previous_release_writes_the_crm_with_the_backfill_table_present() {
    let t = TestDb::new().await.unwrap();
    let table: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.tables \
         WHERE table_schema = 'crm' AND table_name = 'directory_backfill'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(table, 1, "the new table exists beside the old ones");
    for sql in N1_CRM_WRITE_STATEMENTS {
        let mut tx = t.db().pool().begin().await.unwrap();
        tx.execute("SET LOCAL ROLE harness_crm").await.unwrap();
        tx.prepare(sqlx::AssertSqlSafe((*sql).to_owned()).into_sql_str())
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        tx.rollback().await.unwrap();
    }
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}
