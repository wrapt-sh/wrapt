//! The N-1 rollback proof (PL1b-2, ADR-0003): the first public
//! release still starts against a database the current release, and a newer expand migration, have
//! moved on. Its expectations are frozen in `fixtures/n1_schemas.json` (versions, SHA-384 checksums
//! and the start-up statements as of that release) and never regenerated. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use crate::n1_check;

use n1_check::{fixture, n1_startup_check};
use serde_json::Value;
use sqlx::{AssertSqlSafe, Executor, query, query_scalar};
use uuid::Uuid;
use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec, run_all};
use wrapt_db::{Schema, Tx};
use wrapt_testkit::{TestDb, workspace_plan};

/// The schema of the test-only expand migration and its (far future) version.
const EXPAND_SCHEMA: &str = "settings";
const EXPAND_VERSION: i64 = 20_991_231_000_000;
const EXPAND_SQL: &str =
    "SET lock_timeout = '5s';\nCREATE TABLE settings.n1_expand_probe (id int PRIMARY KEY);";

/// The current plan plus one extra expand migration in `settings`: newer history than N-1 knows.
async fn plan_with_expand() -> MigrationPlan {
    let full = workspace_plan().await.unwrap();
    let order = MigrationOrder::declared().unwrap();
    let specs: Vec<MigratorSpec> = full
        .specs()
        .iter()
        .map(|s| {
            let mut migrations: Vec<(i64, String)> = s
                .migrator()
                .iter()
                .map(|m| (m.version, m.sql.as_str().to_owned()))
                .collect();
            if s.schema().name() == EXPAND_SCHEMA {
                migrations.push((EXPAND_VERSION, EXPAND_SQL.to_owned()));
            }
            let refs: Vec<(i64, &str)> = migrations.iter().map(|(v, q)| (*v, q.as_str())).collect();
            MigratorSpec::from_migrations(
                Schema::parse(s.schema().name()).unwrap(),
                s.crate_name(),
                &refs,
            )
        })
        .collect();
    MigrationPlan::new(&order, specs).unwrap()
}

#[test]
fn the_fixture_is_the_first_public_release_and_names_every_schema_it_needs() {
    let fx = fixture();
    assert_eq!(fx["revision"], "first-public-release");
    let schemas = fx["schemas"].as_array().unwrap();
    assert_eq!(schemas.len(), 35);
    for s in schemas {
        for m in s["migrations"].as_array().unwrap() {
            assert_eq!(m["checksum_sha384"].as_str().unwrap().len(), 96);
        }
    }
}

#[tokio::test]
async fn the_current_database_satisfies_the_frozen_n_minus_1_expectations() {
    let t = TestDb::new().await.unwrap();
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

#[tokio::test]
async fn a_newer_expand_migration_is_tolerated_and_n_minus_1_statements_still_run() {
    let t = TestDb::new().await.unwrap();
    let mut conn = t.connect_admin().await.unwrap();
    let report = run_all(&mut conn, &plan_with_expand().await).await.unwrap();
    let applied: BTreeMap<&str, usize> = report
        .migrators
        .iter()
        .map(|m| (m.schema.as_str(), m.applied.len()))
        .collect();
    assert_eq!(
        applied[EXPAND_SCHEMA], 1,
        "only the expand migration is new"
    );
    drop(conn);

    let fx = fixture();
    let problems = n1_startup_check(t.db().pool(), &fx).await;
    assert!(
        problems.is_empty(),
        "newer history is tolerated: {problems:?}"
    );

    // N-1's own statements still run under its roles against the expanded database.
    for stmt in fx["startup_statements"]["smoke"].as_array().unwrap() {
        let mut tx = t.db().pool().begin().await.unwrap();
        tx.execute(AssertSqlSafe(format!(
            "SET LOCAL ROLE {}",
            stmt["role"].as_str().unwrap()
        )))
        .await
        .unwrap();
        tx.execute(AssertSqlSafe(stmt["sql"].as_str().unwrap().to_owned()))
            .await
            .unwrap();
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn an_edited_historical_migration_is_rejected_by_n_minus_1() {
    let t = TestDb::new().await.unwrap();
    let mut conn = t.connect_admin().await.unwrap();
    run_all(&mut conn, &plan_with_expand().await).await.unwrap();
    let version: i64 = query_scalar("SELECT min(version) FROM identity._sqlx_migrations")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    query("UPDATE identity._sqlx_migrations SET checksum = '\\x00' WHERE version = $1")
        .bind(version)
        .execute(&mut conn)
        .await
        .unwrap();
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert_eq!(problems, [format!("identity: checksum mismatch {version}")]);
}

#[tokio::test]
async fn a_drifted_fixture_copy_and_a_renamed_column_both_fail() {
    let t = TestDb::new().await.unwrap();
    // A fixture copy with one flipped checksum digit: drift is detected, not ignored.
    let mut fx = fixture();
    let sum = fx["schemas"][0]["migrations"][0]["checksum_sha384"]
        .as_str()
        .unwrap()
        .to_owned();
    let flipped = format!(
        "{}{}",
        if sum.starts_with('0') { "1" } else { "0" },
        &sum[1..]
    );
    fx["schemas"][0]["migrations"][0]["checksum_sha384"] = Value::String(flipped);
    let problems = n1_startup_check(t.db().pool(), &fx).await;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("checksum mismatch"), "{problems:?}");

    // A column N-1's statements read is renamed (a contract change, not an expand): they fail.
    query("ALTER TABLE identity.\"user\" RENAME COLUMN display_name TO shown_name")
        .execute(t.admin())
        .await
        .unwrap();
    let fx = fixture();
    let stmt = &fx["startup_statements"]["smoke"][0];
    let mut tx = t.db().pool().begin().await.unwrap();
    tx.execute(AssertSqlSafe(format!(
        "SET LOCAL ROLE {}",
        stmt["role"].as_str().unwrap()
    )))
    .await
    .unwrap();
    let err = tx
        .execute(AssertSqlSafe(stmt["sql"].as_str().unwrap().to_owned()))
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error()
            .and_then(|d| d.code().map(|c| c.to_string())),
        Some("42703".to_owned())
    );
}

/// The `plugins.plugin` statements of an earlier release (before the
/// `cascade_from` column), frozen verbatim: the lifecycle's row read (locked) and its state write.
/// Never regenerate; a later release adds its own frozen copy.
const N1_PLUGIN_STATEMENTS: &[&str] = &[
    "SELECT id, marketplace_id, tier, kind, installed_version, state, updated_at \
     FROM plugins.plugin ORDER BY id FOR UPDATE",
    "UPDATE plugins.plugin SET state = 'disabled', updated_at = now() WHERE id = 'meetings' \
     RETURNING id, marketplace_id, tier, kind, installed_version, state, updated_at",
    "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version) \
     VALUES ('n1-probe', 'first-party', 'native', 'module', '0.0.0')",
];

#[tokio::test]
async fn the_previous_releases_plugin_statements_run_against_cascade_from() {
    let t = TestDb::new().await.unwrap();
    // The expand: a nullable text column and nothing else changed about the table's contract.
    let (ty, nullable, default): (String, String, Option<String>) = sqlx::query_as(
        "SELECT data_type, is_nullable, column_default FROM information_schema.columns \
         WHERE table_schema = 'plugins' AND table_name = 'plugin' AND column_name = 'cascade_from'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(
        (ty.as_str(), nullable.as_str(), default),
        ("text", "YES", None)
    );
    // N-1's statements run under N-1's role against the migrated database.
    for sql in N1_PLUGIN_STATEMENTS {
        let mut tx = t.db().pool().begin().await.unwrap();
        tx.execute("SET LOCAL ROLE harness_plugins").await.unwrap();
        tx.execute(AssertSqlSafe((*sql).to_owned())).await.unwrap();
        tx.rollback().await.unwrap();
    }
    // The N-1 migration history of the plugins schema is still a prefix of the current one.
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// The `directory.sync_state` statements of an earlier release (DR3, before the
/// `rules_copied_at` column), frozen verbatim: the readiness read, the back-fill's completion
/// mark and its need check, and the drift checker's record. Never regenerate; a later release
/// adds its own frozen copy.
const N1_DIRECTORY_STATEMENTS: &[&str] = &[
    "SELECT backfill_completed_at, last_drift_full_at, last_drift_count FROM directory.sync_state",
    "UPDATE directory.sync_state SET backfill_completed_at = now()",
    "SELECT backfill_completed_at IS NULL \
     OR (last_drift_full_at > backfill_completed_at AND COALESCE(last_drift_count, 0) > 0) \
     FROM directory.sync_state",
    "UPDATE directory.sync_state SET last_drift_at = now(), \
     last_drift_full_at = CASE WHEN true THEN now() ELSE last_drift_full_at END, \
     last_drift_count = CASE WHEN true OR 0 > 0 THEN 0 ELSE last_drift_count END",
];

#[tokio::test]
async fn the_previous_releases_directory_statements_run_against_rules_copied_at() {
    let t = TestDb::new().await.unwrap();
    // The expand: a nullable timestamp and nothing else changed about the table's contract.
    let (ty, nullable, default): (String, String, Option<String>) = sqlx::query_as(
        "SELECT data_type, is_nullable, column_default FROM information_schema.columns \
         WHERE table_schema = 'directory' AND table_name = 'sync_state' \
         AND column_name = 'rules_copied_at'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(
        (ty.as_str(), nullable.as_str(), default),
        ("timestamp with time zone", "YES", None)
    );
    // N-1's statements run under N-1's role against the migrated database.
    for sql in N1_DIRECTORY_STATEMENTS {
        let mut tx = t.db().pool().begin().await.unwrap();
        tx.execute("SET LOCAL ROLE harness_directory")
            .await
            .unwrap();
        tx.execute(AssertSqlSafe((*sql).to_owned())).await.unwrap();
        tx.rollback().await.unwrap();
    }
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// The `directory.merge_record` statements of an earlier release (DR5c part 1,
/// before the undo columns), frozen verbatim with their parameters filled in: the merge's insert
/// and the erasure's redaction, the reconciler's page (`merges_since`), the lineage read and the
/// privacy export. Never regenerate; a later release adds its own frozen copy.
const N1_MERGE_RECORD_STATEMENTS: &[&str] = &[
    "INSERT INTO directory.merge_record (id, project_id, entity, from_id, into_id, snapshot, \
     moved, choices, actor, at, undo_until) \
     VALUES ('00000000-0000-7000-8000-0000000000a1', \
       '{project}', 'person', \
       '00000000-0000-7000-8000-0000000000b1', '00000000-0000-7000-8000-0000000000b2', \
       '{}', '{}', '{}', (SELECT id FROM identity.\"user\" LIMIT 1), now(), \
       now() + make_interval(days => 90))",
    "UPDATE directory.merge_record SET snapshot = '{\"redacted\": true}', moved = '{}', \
     choices = '{}' WHERE (from_id = '00000000-0000-7000-8000-0000000000b1' \
       OR into_id = '00000000-0000-7000-8000-0000000000b1') \
       AND snapshot <> '{\"redacted\": true}'",
    "SELECT id, project_id, entity, from_id, into_id, snapshot, moved, choices, \
     actor, at, undo_until FROM directory.merge_record \
     WHERE NULL::timestamptz IS NULL OR (at, id) > (NULL::timestamptz, NULL::uuid) \
     ORDER BY at, id LIMIT 10",
    "SELECT id, project_id, entity, from_id, into_id, snapshot, moved, choices, actor, at, \
     undo_until FROM directory.merge_record \
     WHERE from_id = '00000000-0000-7000-8000-0000000000b1' \
       OR into_id = '00000000-0000-7000-8000-0000000000b1' ORDER BY at, id",
    "SELECT CASE WHEN from_id = ANY(ARRAY['00000000-0000-7000-8000-0000000000b1'::uuid]) \
       THEN from_id ELSE into_id END AS entity_id, \
       jsonb_build_object('entity', entity, 'from', from_id, 'into', into_id, 'at', at) AS data \
     FROM directory.merge_record \
     WHERE from_id = ANY(ARRAY['00000000-0000-7000-8000-0000000000b1'::uuid]) \
       OR into_id = ANY(ARRAY['00000000-0000-7000-8000-0000000000b1'::uuid]) ORDER BY at, id",
];

#[tokio::test]
async fn the_previous_releases_merge_record_statements_run_against_the_undo_columns() {
    let t = TestDb::new().await.unwrap();
    // The expand: three nullable columns with no default; nothing else changed about the table.
    let columns: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT column_name, data_type, is_nullable, column_default \
         FROM information_schema.columns WHERE table_schema = 'directory' \
         AND table_name = 'merge_record' AND column_name IN ('undone_at', 'undone_by', 'undo_result') \
         ORDER BY column_name",
    )
    .fetch_all(t.admin())
    .await
    .unwrap();
    assert_eq!(
        columns,
        vec![
            (
                "undo_result".to_owned(),
                "jsonb".to_owned(),
                "YES".to_owned(),
                None
            ),
            (
                "undone_at".to_owned(),
                "timestamp with time zone".to_owned(),
                "YES".to_owned(),
                None
            ),
            (
                "undone_by".to_owned(),
                "uuid".to_owned(),
                "YES".to_owned(),
                None
            ),
        ]
    );
    // N-1's statements run under N-1's role against the migrated database (rolled back).
    let project: Uuid = query_scalar("SELECT id FROM projects.project LIMIT 1")
        .fetch_one(t.admin())
        .await
        .unwrap();
    let user: Uuid = query_scalar("SELECT id FROM identity.\"user\" LIMIT 1")
        .fetch_one(t.admin())
        .await
        .unwrap();
    // The insert runs as the migrator (the foreign keys read `identity`, which the bare test
    // database does not grant to the Directory's role); the rest run under the Directory's.
    for (n, sql) in N1_MERGE_RECORD_STATEMENTS.iter().enumerate() {
        let sql = sql
            .replace("{project}", &project.to_string())
            .replace("{user}", &user.to_string());
        let mut tx = if n == 0 {
            t.admin().begin().await.unwrap()
        } else {
            let mut tx = t.db().pool().begin().await.unwrap();
            tx.execute("SET LOCAL ROLE harness_directory")
                .await
                .unwrap();
            tx
        };
        tx.execute(AssertSqlSafe(sql)).await.unwrap();
        tx.rollback().await.unwrap();
    }
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// The `directory.organization` statements of the previous release (before `trashed_by`), frozen
/// verbatim with their parameters filled in: the mirror's upsert, the purge's survival rule, and
/// the reads of what a plugin asserts. Never regenerate; a later release adds its own frozen copy.
const N1_ORGANIZATION_STATEMENTS: &[&str] = &[
    "INSERT INTO directory.organization AS t (id, number, project_id, version, visibility, \
     acl_principals, data_class, created_at, updated_at, created_by, updated_by, created_via, \
     updated_via, archived_at, deleted_at, name, website, status, merged_into, sources) \
     VALUES ('00000000-0000-7000-8000-0000000000b1'::uuid, 990001, '{project}'::uuid, 1, 'org', '{}'::uuid[], NULL, now(), now(), '{user}'::uuid, '{user}'::uuid, '{}'::jsonb, '{}'::jsonb, NULL, NULL, 'Alpha', NULL, 'active', \
             NULL, ARRAY['crm'::text]) \
     ON CONFLICT (id) DO UPDATE SET number = EXCLUDED.number, project_id = EXCLUDED.project_id, \
       version = EXCLUDED.version, visibility = EXCLUDED.visibility, \
       acl_principals = EXCLUDED.acl_principals, data_class = EXCLUDED.data_class, \
       created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at, \
       created_by = EXCLUDED.created_by, updated_by = EXCLUDED.updated_by, \
       created_via = EXCLUDED.created_via, updated_via = EXCLUDED.updated_via, \
       archived_at = EXCLUDED.archived_at, deleted_at = EXCLUDED.deleted_at, \
       name = EXCLUDED.name, website = EXCLUDED.website, status = EXCLUDED.status, \
       merged_into = EXCLUDED.merged_into, \
       sources = (SELECT array_agg(DISTINCT s ORDER BY s) FROM unnest(array_append(t.sources, 'crm'::text)) s) \
     WHERE (t.number, t.project_id, t.version, t.visibility, t.acl_principals, t.data_class, \
            t.created_at, t.updated_at, t.created_by, t.updated_by, t.created_via, \
            t.updated_via, t.archived_at, t.deleted_at, t.name, t.website, t.status, t.merged_into) \
           IS DISTINCT FROM \
           (EXCLUDED.number, EXCLUDED.project_id, EXCLUDED.version, EXCLUDED.visibility, \
            EXCLUDED.acl_principals, EXCLUDED.data_class, EXCLUDED.created_at, \
            EXCLUDED.updated_at, EXCLUDED.created_by, EXCLUDED.updated_by, \
            EXCLUDED.created_via, EXCLUDED.updated_via, EXCLUDED.archived_at, \
            EXCLUDED.deleted_at, EXCLUDED.name, EXCLUDED.website, EXCLUDED.status, \
            EXCLUDED.merged_into) \
        OR NOT ('crm'::text = ANY(t.sources)) \
     RETURNING 1",
    "UPDATE directory.organization SET sources = array_remove(sources, 'crm') \
     WHERE 'crm' = ANY(sources) RETURNING id, cardinality(sources) AS left_over",
    "SELECT id FROM directory.person \
       WHERE id = ANY('{00000000-0000-7000-8000-0000000000b1}'::uuid[]) AND 'crm' = ANY(sources) \
     UNION SELECT id FROM directory.organization \
       WHERE id = ANY('{00000000-0000-7000-8000-0000000000b1}'::uuid[]) AND 'crm' = ANY(sources) \
     UNION SELECT id FROM directory.account \
       WHERE id = ANY('{00000000-0000-7000-8000-0000000000b1}'::uuid[]) AND 'crm' = ANY(sources)",
    "SELECT EXISTS (SELECT 1 FROM directory.organization WHERE 'crm' = ANY(sources))",
];

#[tokio::test]
async fn the_previous_releases_organization_statements_run_against_trashed_by() {
    let t = TestDb::new().await.unwrap();
    // The expand: one column the previous release never writes, empty by default.
    let (ty, nullable, default): (String, String, Option<String>) = sqlx::query_as(
        "SELECT data_type, is_nullable, column_default FROM information_schema.columns \
         WHERE table_schema = 'directory' AND table_name = 'organization' \
         AND column_name = 'trashed_by'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(
        (ty.as_str(), nullable.as_str(), default.as_deref()),
        ("ARRAY", "NO", Some("'{}'::text[]"))
    );
    run_as_directory(&t, N1_ORGANIZATION_STATEMENTS).await;
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// The `directory.person` upsert of the previous release (before `creation_source`), frozen verbatim
/// with its parameters filled in, and what its adoption and purge run. The organization's are in
/// [`N1_ORGANIZATION_STATEMENTS`]. Never regenerate; a later release adds its own frozen copy.
const N1_CREATED_RECORD_STATEMENTS: &[&str] = &[
    "INSERT INTO directory.person AS t (id, number, project_id, version, visibility, \
     acl_principals, data_class, created_at, updated_at, created_by, updated_by, created_via, \
     updated_via, archived_at, deleted_at, display_name, status, merged_into, sources) \
     VALUES ('00000000-0000-7000-8000-0000000000a1'::uuid, 990001, '{project}'::uuid, 1, 'org', '{}'::uuid[], NULL, now(), now(), '{user}'::uuid, '{user}'::uuid, '{}'::jsonb, '{}'::jsonb, NULL, NULL, 'Una Fixture', 'active', NULL, \
             ARRAY['crm'::text]) \
     ON CONFLICT (id) DO UPDATE SET number = EXCLUDED.number, project_id = EXCLUDED.project_id, \
       version = EXCLUDED.version, visibility = EXCLUDED.visibility, \
       acl_principals = EXCLUDED.acl_principals, data_class = EXCLUDED.data_class, \
       created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at, \
       created_by = EXCLUDED.created_by, updated_by = EXCLUDED.updated_by, \
       created_via = EXCLUDED.created_via, updated_via = EXCLUDED.updated_via, \
       archived_at = EXCLUDED.archived_at, deleted_at = EXCLUDED.deleted_at, \
       display_name = EXCLUDED.display_name, status = EXCLUDED.status, \
       merged_into = EXCLUDED.merged_into, \
       sources = (SELECT array_agg(DISTINCT s ORDER BY s) FROM unnest(array_append(t.sources, 'crm'::text)) s) \
     WHERE (t.number, t.project_id, t.version, t.visibility, t.acl_principals, t.data_class, \
            t.created_at, t.updated_at, t.created_by, t.updated_by, t.created_via, \
            t.updated_via, t.archived_at, t.deleted_at, t.display_name, t.status, t.merged_into) \
           IS DISTINCT FROM \
           (EXCLUDED.number, EXCLUDED.project_id, EXCLUDED.version, EXCLUDED.visibility, \
            EXCLUDED.acl_principals, EXCLUDED.data_class, EXCLUDED.created_at, \
            EXCLUDED.updated_at, EXCLUDED.created_by, EXCLUDED.updated_by, \
            EXCLUDED.created_via, EXCLUDED.updated_via, EXCLUDED.archived_at, \
            EXCLUDED.deleted_at, EXCLUDED.display_name, EXCLUDED.status, EXCLUDED.merged_into) \
        OR NOT ('crm'::text = ANY(t.sources)) \
     RETURNING 1",
    "UPDATE directory.person SET sources = array_remove(sources, 'crm') \
     WHERE 'crm' = ANY(sources) RETURNING id, cardinality(sources) AS left_over",
    "SELECT EXISTS (SELECT 1 FROM directory.person WHERE 'crm' = ANY(sources))",
];

#[tokio::test]
async fn the_previous_releases_statements_run_against_the_records_of_creation_sources() {
    let t = TestDb::new().await.unwrap();
    // The expand: one nullable column per table that the previous release never writes.
    let columns: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT table_name, is_nullable, column_default FROM information_schema.columns \
         WHERE table_schema = 'directory' AND table_name IN ('person', 'organization') \
         AND column_name = 'creation_source' ORDER BY table_name",
    )
    .fetch_all(t.admin())
    .await
    .unwrap();
    assert_eq!(
        columns,
        [
            ("organization".to_owned(), "YES".to_owned(), None),
            ("person".to_owned(), "YES".to_owned(), None)
        ]
    );
    run_as_directory(&t, N1_CREATED_RECORD_STATEMENTS).await;
    run_as_directory(&t, N1_ORGANIZATION_STATEMENTS).await;
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// What the previous release (before `creation_backfill`) runs on the switches of the creation
/// sources: its purges of one plugin and of the Directory, frozen verbatim with their parameters
/// filled in. Never regenerate; a later release adds its own frozen copy.
const N1_CREATION_SOURCE_STATEMENTS: &[&str] = &[
    "DELETE FROM directory.creation_source WHERE split_part(id, '.', 1) = 'fixture'",
    "DELETE FROM directory.creation_source WHERE ctid IN \
     (SELECT ctid FROM directory.creation_source LIMIT 1000)",
];

/// The previous release does not know the back-fills: a source it purges with a back-fill
/// running, finished or only previewed goes without them, so nothing may tie the two tables.
#[tokio::test]
async fn the_previous_releases_purge_runs_against_the_backfills_of_creation_sources() {
    let t = TestDb::new().await.unwrap();
    for sql in [
        "INSERT INTO directory.creation_source (id, enabled) VALUES ('fixture.people', true)",
        "INSERT INTO directory.creation_backfill (id, source, statement_version, state, \
         requested_by, created_at, expires_at, eligible, erased, known, excluded, \
         outside_retention) SELECT gen_random_uuid(), 'fixture.people', 'v', s, u.id, now(), \
         now(), 1, 0, 0, 0, 0 FROM unnest(ARRAY['previewed', 'running', 'finished']) s, \
         (SELECT id FROM identity.\"user\" LIMIT 1) u",
    ] {
        t.admin().execute(sql).await.unwrap();
    }
    run_as_directory(&t, N1_CREATION_SOURCE_STATEMENTS).await;
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// The `analytics.person` writes of the previous release (before `email_known_at`), frozen verbatim
/// with their parameters filled in: the identity job's insert, its trait row and its merge. Never
/// regenerate; a later release adds its own frozen copy.
const N1_ANALYTICS_PERSON_STATEMENTS: &[&str] = &[
    "INSERT INTO analytics.person
                 (person_id, namespace, user_id, first_seen, seq, created_at, updated_at)
             SELECT t.person_id, t.namespace, t.user_id,
                    timestamptz 'epoch' + t.ms * interval '1 millisecond',
                    nextval('analytics.identity_seq'), now(), now()
               FROM unnest(ARRAY['00000000-0000-7000-8000-0000000000f2'::uuid], ARRAY['acme'], ARRAY['bo'], ARRAY[0::int8])
                    WITH ORDINALITY AS t(person_id, namespace, user_id, ms, ord)
              ORDER BY t.ord
             ON CONFLICT (namespace, user_id) DO NOTHING",
    "UPDATE analytics.person
            SET email = COALESCE('ada@new.example', email), name = COALESCE('Ada', name),
                email_domain = COALESCE('new.example', email_domain), traits = traits || '{}'::jsonb,
                traits_at = now(), seq = nextval('analytics.identity_seq'), updated_at = now()
          WHERE namespace = 'acme' AND user_id = 'ada'
            AND (traits_at IS NULL OR traits_at <= now())
            AND (COALESCE('ada@new.example', email), COALESCE('Ada', name), COALESCE('new.example', email_domain), traits || '{}'::jsonb)
                IS DISTINCT FROM (email, name, email_domain, traits)",
    "UPDATE analytics.person p
                SET merged_into = t.to_person, seq = t.seq, updated_at = now()
               FROM (SELECT from_person, to_person, nextval('analytics.identity_seq') AS seq
                       FROM unnest(ARRAY['00000000-0000-7000-8000-0000000000f1'::uuid], ARRAY['00000000-0000-7000-8000-0000000000f1'::uuid])
                            WITH ORDINALITY AS u(from_person, to_person, ord)
                      ORDER BY u.ord) t
              WHERE p.person_id = t.from_person AND p.merged_into IS DISTINCT FROM t.to_person
          RETURNING p.person_id",
];

/// An address the previous release writes has no time: it is earlier than any arrival, so only an
/// administrator's back-fill takes it.
#[tokio::test]
async fn the_previous_releases_person_statements_run_against_the_time_of_the_address() {
    let t = TestDb::new().await.unwrap();
    let columns: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT column_name, is_nullable, column_default FROM information_schema.columns \
         WHERE table_schema = 'analytics' AND table_name = 'person' \
         AND column_name IN ('email_known_at', 'email_from_site') ORDER BY column_name",
    )
    .fetch_all(t.admin())
    .await
    .unwrap();
    assert_eq!(
        columns,
        [
            ("email_from_site".to_owned(), "YES".to_owned(), None),
            ("email_known_at".to_owned(), "YES".to_owned(), None)
        ]
    );
    sqlx::query(
        "INSERT INTO analytics.person (person_id, namespace, user_id, first_seen, seq, \
           created_at, updated_at) \
         VALUES ('00000000-0000-7000-8000-0000000000f1', 'acme', 'ada', now(), 1, now(), now())",
    )
    .execute(t.admin())
    .await
    .unwrap();
    let cx = wrapt_core::Ctx::system("rollback.tests", wrapt_testkit::manual_clock());
    for sql in N1_ANALYTICS_PERSON_STATEMENTS {
        let mut tx = Tx::begin(t.db(), Schema::new("analytics"), &cx)
            .await
            .unwrap();
        let done = sqlx::query(*sql).execute(&mut *tx).await;
        assert_eq!(done.unwrap().rows_affected(), 1, "{sql}");
        tx.commit().await.unwrap();
    }
    let bare: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM analytics.person WHERE email = 'ada@new.example' \
         AND email_known_at IS NULL AND email_from_site IS NULL",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(bare, 1);
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// Runs frozen statements one by one against the migrated database and rolls each back. An
/// insert runs as the migrator (its foreign keys read schemas the bare test database does not
/// grant to the Directory's role), the rest under the Directory's.
async fn run_as_directory(t: &TestDb, statements: &[&str]) {
    let project: Uuid = query_scalar("SELECT id FROM projects.project LIMIT 1")
        .fetch_one(t.admin())
        .await
        .unwrap();
    let user: Uuid = query_scalar("SELECT id FROM identity.\"user\" LIMIT 1")
        .fetch_one(t.admin())
        .await
        .unwrap();
    for sql in statements {
        let insert = sql.starts_with("INSERT");
        let sql = sql
            .replace("{project}", &project.to_string())
            .replace("{user}", &user.to_string());
        let mut tx = if insert {
            t.admin().begin().await.unwrap()
        } else {
            let mut tx = t.db().pool().begin().await.unwrap();
            tx.execute("SET LOCAL ROLE harness_directory")
                .await
                .unwrap();
            tx
        };
        tx.execute(AssertSqlSafe(sql)).await.unwrap();
        tx.rollback().await.unwrap();
    }
}

/// The `crm.merge_record` statements of the previous release (DR5c part 2 before the undo
/// columns), frozen verbatim with their parameters filled in: the merge's insert, the actor
/// update, the erasure's redaction and reads, the mirror's and the back-fill's reads, the
/// recorded-choices read, the retention sweep and the trash deletes. Never regenerate; a later
/// release adds its own frozen copy.
const N1_CRM_MERGE_RECORD_STATEMENTS: &[&str] = &[
    "INSERT INTO crm.merge_record (id, entity, from_id, into_id, snapshot, moved, choices, \
     actor, at) VALUES ('00000000-0000-7000-8000-0000000000a1', 'company', \
       '00000000-0000-7000-8000-0000000000b1', '00000000-0000-7000-8000-0000000000b2', \
       '{\"from\": {\"affiliations\": []}, \"into\": {\"affiliations\": []}}', \
       '{\"deal\": [\"x\"], \"affiliation\": [\"00000000-0000-7000-8000-0000000000c1\"]}', \
       '{}', '{user}', now())",
    "UPDATE crm.merge_record SET actor = '{user}' \
     WHERE id = '00000000-0000-7000-8000-0000000000a1'",
    "SELECT EXISTS (SELECT 1 FROM crm.merge_record \
     WHERE id = '00000000-0000-7000-8000-0000000000a1')",
    "SELECT choices FROM crm.merge_record WHERE entity = 'company' \
     AND from_id = '00000000-0000-7000-8000-0000000000b1' \
     AND into_id = '00000000-0000-7000-8000-0000000000b2' ORDER BY at DESC, id DESC LIMIT 1",
    "SELECT entity, from_id, into_id, snapshot, moved, choices, actor, at FROM crm.merge_record \
     WHERE id = '00000000-0000-7000-8000-0000000000a1'",
    "SELECT entity, from_id, into_id, at FROM crm.merge_record \
     WHERE id = '00000000-0000-7000-8000-0000000000a1'",
    "SELECT id FROM crm.merge_record WHERE ('00000000-0000-7000-8000-0000000000a1'::uuid IS NULL \
     OR id > '00000000-0000-7000-8000-0000000000a1') ORDER BY id LIMIT 10",
    "SELECT id, to_jsonb(m) FROM crm.merge_record m WHERE entity = 'person' \
     AND (from_id = ANY(ARRAY['00000000-0000-7000-8000-0000000000b1'::uuid]) \
       OR into_id = ANY(ARRAY['00000000-0000-7000-8000-0000000000b1'::uuid])) ORDER BY at, id",
    "SELECT id, snapshot FROM crm.merge_record WHERE entity = 'company' \
     AND snapshot::text LIKE ANY(ARRAY['%00000000-0000-7000-8000-0000000000c1%']) ORDER BY at, id",
    "UPDATE crm.merge_record SET \
       snapshot = (SELECT jsonb_object_agg(e.k, CASE \
             WHEN e.k IN ('from', 'into') AND jsonb_typeof(e.v) = 'object' AND e.v ? 'affiliations' \
             THEN jsonb_set(e.v, '{affiliations}', COALESCE((SELECT jsonb_agg(a) \
                    FROM jsonb_array_elements(e.v->'affiliations') a \
                    WHERE NOT ((a->>'person_id') = ANY(ARRAY['00000000-0000-7000-8000-0000000000c1']))), \
                  '[]'::jsonb)) \
             ELSE e.v END) \
           FROM jsonb_each(snapshot) AS e(k, v)), \
       moved = (SELECT COALESCE(jsonb_object_agg(e.k, CASE \
             WHEN jsonb_typeof(e.v) = 'array' \
                  AND e.k IN ('affiliation', 'affiliation_merged', 'demoted_primary_contact') \
             THEN COALESCE((SELECT jsonb_agg(x) FROM jsonb_array_elements(e.v) x \
                    WHERE NOT ((x #>> '{}') = ANY(ARRAY['00000000-0000-7000-8000-0000000000c1']))), \
                  '[]'::jsonb) \
             ELSE e.v END), '{}'::jsonb) \
           FROM jsonb_each(moved) AS e(k, v)) \
     WHERE id = '00000000-0000-7000-8000-0000000000a1' AND entity = 'company'",
    "DELETE FROM crm.merge_record WHERE entity = 'person' \
     AND (into_id = '00000000-0000-7000-8000-0000000000b1' \
       OR from_id = '00000000-0000-7000-8000-0000000000b1' \
       OR from_id = ANY(ARRAY['00000000-0000-7000-8000-0000000000b2'::uuid]))",
    "DELETE FROM crm.merge_record WHERE entity = 'company' \
     AND (into_id = '00000000-0000-7000-8000-0000000000b1' \
       OR from_id = '00000000-0000-7000-8000-0000000000b1' \
       OR from_id IN (SELECT id FROM crm.company \
         WHERE merged_into_id = '00000000-0000-7000-8000-0000000000b1'))",
    "DELETE FROM crm.merge_record WHERE at < now() - interval '90 days'",
];

#[tokio::test]
async fn the_previous_releases_crm_merge_record_statements_run_against_the_undo_columns() {
    let t = TestDb::new().await.unwrap();
    // The expand: two nullable columns with no default; nothing else changed about the table.
    let columns: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT column_name, data_type, is_nullable, column_default \
         FROM information_schema.columns WHERE table_schema = 'crm' \
         AND table_name = 'merge_record' AND column_name IN ('undone_at', 'undo_result') \
         ORDER BY column_name",
    )
    .fetch_all(t.admin())
    .await
    .unwrap();
    assert_eq!(
        columns,
        vec![
            (
                "undo_result".to_owned(),
                "jsonb".to_owned(),
                "YES".to_owned(),
                None
            ),
            (
                "undone_at".to_owned(),
                "timestamp with time zone".to_owned(),
                "YES".to_owned(),
                None
            ),
        ]
    );
    // N-1's statements run under N-1's role against the migrated database (rolled back). The
    // insert runs as the migrator (its foreign key reads `identity`, which the bare test database
    // does not grant to the CRM's role); the rest run under the CRM's.
    let user: Uuid = query_scalar("SELECT id FROM identity.\"user\" LIMIT 1")
        .fetch_one(t.admin())
        .await
        .unwrap();
    for (n, sql) in N1_CRM_MERGE_RECORD_STATEMENTS.iter().enumerate() {
        let sql = sql.replace("{user}", &user.to_string());
        let mut tx = t.admin().begin().await.unwrap();
        // The later statements read the row the first one inserts: insert it as the migrator in
        // the same transaction, then switch role.
        if n > 0 {
            let insert = N1_CRM_MERGE_RECORD_STATEMENTS[0].replace("{user}", &user.to_string());
            tx.execute(AssertSqlSafe(insert)).await.unwrap();
            tx.execute("SET LOCAL ROLE harness_crm").await.unwrap();
        }
        tx.execute(AssertSqlSafe(sql)).await.unwrap();
        tx.rollback().await.unwrap();
    }
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// The `meetings.merge_move` statements of the previous release (DR5c part 2 before the undo
/// columns), frozen verbatim with their parameters filled in: the re-point's insert, the log reads,
/// the erasure's delete and the retention sweep. Never regenerate; a later release adds its own
/// frozen copy.
const N1_MEETINGS_MERGE_MOVE_STATEMENTS: &[&str] = &[
    "INSERT INTO meetings.merge_move \
       (merge_record_id, table_name, row_id, meeting_id, entity_ids, action, before, after) \
     VALUES ('00000000-0000-7000-8000-0000000000a1', 'meeting_company', 'C-12+C-9', \
       '00000000-0000-7000-8000-0000000000d1', \
       ARRAY['00000000-0000-7000-8000-0000000000b1'::uuid], 'coalesced', \
       '{\"participants\": 1}', '{\"participants\": 3}') \
     ON CONFLICT (merge_record_id, table_name, meeting_id, row_id) DO NOTHING",
    "SELECT table_name, row_id, action, before, after, at FROM meetings.merge_move \
     WHERE merge_record_id = '00000000-0000-7000-8000-0000000000a1' ORDER BY at",
    "DELETE FROM meetings.merge_move \
     WHERE table_name = 'participant' \
       AND NOT (meeting_id = ANY(ARRAY['00000000-0000-7000-8000-0000000000d2'::uuid])) \
       AND (before->>'person_ref' = ANY(ARRAY['P-1']) OR after->>'person_ref' = ANY(ARRAY['P-1']))",
    "WITH due AS (SELECT merge_record_id, table_name, meeting_id, row_id FROM meetings.merge_move \
       WHERE at < now() - interval '90 days' \
         AND NOT (meeting_id = ANY(ARRAY['00000000-0000-7000-8000-0000000000d2'::uuid]) \
           OR entity_ids && ARRAY['00000000-0000-7000-8000-0000000000d2'::uuid]) \
       ORDER BY at LIMIT 100 FOR UPDATE SKIP LOCKED) \
     DELETE FROM meetings.merge_move m USING due \
     WHERE m.merge_record_id = due.merge_record_id AND m.table_name = due.table_name \
       AND m.meeting_id = due.meeting_id AND m.row_id = due.row_id",
];

#[tokio::test]
async fn the_previous_releases_meetings_merge_move_statements_run_against_the_undo_columns() {
    let t = TestDb::new().await.unwrap();
    // The expand: two nullable columns with no default; nothing else changed about the table.
    let columns: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT column_name, data_type, is_nullable, column_default \
         FROM information_schema.columns WHERE table_schema = 'meetings' \
         AND table_name = 'merge_move' AND column_name IN ('undone_at', 'undo_outcome') \
         ORDER BY column_name",
    )
    .fetch_all(t.admin())
    .await
    .unwrap();
    assert_eq!(
        columns,
        vec![
            (
                "undo_outcome".to_owned(),
                "text".to_owned(),
                "YES".to_owned(),
                None
            ),
            (
                "undone_at".to_owned(),
                "timestamp with time zone".to_owned(),
                "YES".to_owned(),
                None
            ),
        ]
    );
    // N-1's statements run against the migrated database (rolled back): the first inserts the row
    // as the migrator, the rest run under Meetings' role.
    for (n, sql) in N1_MEETINGS_MERGE_MOVE_STATEMENTS.iter().enumerate() {
        let mut tx = t.admin().begin().await.unwrap();
        if n > 0 {
            tx.execute(AssertSqlSafe(
                N1_MEETINGS_MERGE_MOVE_STATEMENTS[0].to_owned(),
            ))
            .await
            .unwrap();
            tx.execute("SET LOCAL ROLE harness_meetings").await.unwrap();
        }
        tx.execute(AssertSqlSafe((*sql).to_owned()))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        tx.rollback().await.unwrap();
    }
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// The `tasks.merge_move` statements of the previous release (DR5c part 2 before the undo
/// columns), frozen verbatim with their parameters filled in: the re-point's insert, the log read,
/// the erasure's delete and the retention sweep. Never regenerate; a later release adds its own
/// frozen copy.
const N1_TASKS_MERGE_MOVE_STATEMENTS: &[&str] = &[
    "INSERT INTO tasks.merge_move \
       (merge_record_id, task_id, field, task_key, before_value, after_value, task_version) \
     VALUES ('00000000-0000-7000-8000-0000000000a1', '00000000-0000-7000-8000-0000000000d1', \
       'custom.company', 'T-7', 'C-12', 'C-9', 3) \
     ON CONFLICT (merge_record_id, task_id, field) DO NOTHING",
    "SELECT task_id, field, task_key, before_value, after_value, task_version, at \
     FROM tasks.merge_move WHERE merge_record_id = '00000000-0000-7000-8000-0000000000a1'",
    "DELETE FROM tasks.merge_move \
     WHERE task_id <> ALL(ARRAY['00000000-0000-7000-8000-0000000000d2'::uuid]) \
       AND (before_value = ANY(ARRAY['C-12']) OR after_value = ANY(ARRAY['C-12']))",
    "DELETE FROM tasks.merge_move \
     WHERE at < now() - interval '90 days' \
       AND task_id <> ALL(ARRAY['00000000-0000-7000-8000-0000000000d2'::uuid])",
];

#[tokio::test]
async fn the_previous_releases_tasks_merge_move_statements_run_against_the_undo_columns() {
    let t = TestDb::new().await.unwrap();
    // The expand: two nullable columns with no default; nothing else changed about the table.
    let columns: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT column_name, data_type, is_nullable, column_default \
         FROM information_schema.columns WHERE table_schema = 'tasks' \
         AND table_name = 'merge_move' AND column_name IN ('undone_at', 'undo_outcome') \
         ORDER BY column_name",
    )
    .fetch_all(t.admin())
    .await
    .unwrap();
    assert_eq!(
        columns,
        vec![
            (
                "undo_outcome".to_owned(),
                "text".to_owned(),
                "YES".to_owned(),
                None
            ),
            (
                "undone_at".to_owned(),
                "timestamp with time zone".to_owned(),
                "YES".to_owned(),
                None
            ),
        ]
    );
    // N-1's statements run against the migrated database (rolled back): the first inserts the row
    // as the migrator, the rest run under Tasks' role.
    for (n, sql) in N1_TASKS_MERGE_MOVE_STATEMENTS.iter().enumerate() {
        let mut tx = t.admin().begin().await.unwrap();
        if n > 0 {
            tx.execute(AssertSqlSafe(N1_TASKS_MERGE_MOVE_STATEMENTS[0].to_owned()))
                .await
                .unwrap();
            tx.execute("SET LOCAL ROLE harness_tasks").await.unwrap();
        }
        tx.execute(AssertSqlSafe((*sql).to_owned()))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        tx.rollback().await.unwrap();
    }
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// The `revenue.merge_move` statements of the previous release (DR5b before the undo columns),
/// frozen verbatim with their parameters filled in: the re-point's insert, the erasure's delete
/// and the retention sweep. Never regenerate; a later release adds its own frozen copy.
const N1_REVENUE_MERGE_MOVE_STATEMENTS: &[&str] = &[
    "INSERT INTO revenue.merge_move \
       (merge_record_id, table_name, row_id, source_id, stripe_customer_id, entity_ids, \
        action, before, after) \
     VALUES ('00000000-0000-7000-8000-0000000000a1', 'account_company', 'quince:ws_1', NULL, NULL, \
       ARRAY['00000000-0000-7000-8000-0000000000b1'::uuid], 'repointed', \
       '{\"company_id\": \"00000000-0000-7000-8000-0000000000b1\", \"company_key\": \"C-12\"}', \
       '{\"company_id\": \"00000000-0000-7000-8000-0000000000b2\", \"company_key\": \"C-9\"}') \
     ON CONFLICT (merge_record_id, table_name, row_id) DO NOTHING",
    "DELETE FROM revenue.merge_move WHERE source_id = '00000000-0000-7000-8000-0000000000c1' \
       AND stripe_customer_id = 'cus_1'",
    "DELETE FROM revenue.merge_move WHERE at < now() - interval '90 days' \
       AND NOT (entity_ids && ARRAY['00000000-0000-7000-8000-0000000000d2'::uuid])",
    "INSERT INTO revenue.directory_merged_state (name, after_at, after_id) \
     VALUES ('reconcile', now(), '00000000-0000-7000-8000-0000000000a1') \
     ON CONFLICT (name) DO UPDATE SET after_at = EXCLUDED.after_at, \
       after_id = EXCLUDED.after_id, updated_at = now()",
];

#[tokio::test]
async fn the_previous_releases_revenue_merge_move_statements_run_against_the_undo_columns() {
    let t = TestDb::new().await.unwrap();
    // The expand: two nullable columns with no default; nothing else changed about the table.
    let columns: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT column_name, data_type, is_nullable, column_default \
         FROM information_schema.columns WHERE table_schema = 'revenue' \
         AND table_name = 'merge_move' AND column_name IN ('undone_at', 'undo_outcome') \
         ORDER BY column_name",
    )
    .fetch_all(t.admin())
    .await
    .unwrap();
    assert_eq!(
        columns,
        vec![
            (
                "undo_outcome".to_owned(),
                "text".to_owned(),
                "YES".to_owned(),
                None
            ),
            (
                "undone_at".to_owned(),
                "timestamp with time zone".to_owned(),
                "YES".to_owned(),
                None
            ),
        ]
    );
    // N-1's statements run against the migrated database (rolled back): the first inserts the row
    // as the migrator, the rest run under Revenue's role.
    for (n, sql) in N1_REVENUE_MERGE_MOVE_STATEMENTS.iter().enumerate() {
        let mut tx = t.admin().begin().await.unwrap();
        if n > 0 {
            tx.execute(AssertSqlSafe(
                N1_REVENUE_MERGE_MOVE_STATEMENTS[0].to_owned(),
            ))
            .await
            .unwrap();
            tx.execute("SET LOCAL ROLE harness_revenue").await.unwrap();
        }
        tx.execute(AssertSqlSafe((*sql).to_owned()))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        tx.rollback().await.unwrap();
    }
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// The `campaigns.merge_move` statements of the previous release (DR5b before the undo columns),
/// frozen verbatim with their parameters filled in: the merge's insert, the erasure's delete, the
/// retention sweep and the reconciler's watermark. Never regenerate; a later release adds its own
/// frozen copy.
const N1_CAMPAIGNS_MERGE_MOVE_STATEMENTS: &[&str] = &[
    "INSERT INTO campaigns.merge_move \
       (merge_record_id, table_name, row_id, campaign_id, person_keys, action, before, after) \
     VALUES ('00000000-0000-7000-8000-0000000000a1', 'lead_link', \
       '00000000-0000-7000-8000-0000000000b1', NULL, ARRAY['P-1', 'P-2'], 'moved', \
       '{\"person_key\": \"P-1\"}', '{\"person_key\": \"P-2\"}') \
     ON CONFLICT (merge_record_id, table_name, row_id) DO NOTHING",
    "DELETE FROM campaigns.merge_move WHERE person_keys && ARRAY['P-1'] \
       AND (campaign_id IS NULL OR campaign_id <> ALL(ARRAY['00000000-0000-7000-8000-0000000000c1'::uuid]))",
    "DELETE FROM campaigns.merge_move m USING ( \
       SELECT merge_record_id, table_name, row_id FROM campaigns.merge_move \
       WHERE at < now() - interval '90 days' \
         AND (campaign_id IS NULL OR campaign_id <> ALL(ARRAY['00000000-0000-7000-8000-0000000000c1'::uuid])) \
       ORDER BY at LIMIT 500 FOR UPDATE SKIP LOCKED) due \
     WHERE m.merge_record_id = due.merge_record_id \
       AND m.table_name = due.table_name AND m.row_id = due.row_id",
    "INSERT INTO campaigns.directory_merged_state (name, after_at, after_id) \
     VALUES ('reconcile', now(), '00000000-0000-7000-8000-0000000000a1') \
     ON CONFLICT (name) DO UPDATE SET after_at = EXCLUDED.after_at, \
       after_id = EXCLUDED.after_id, updated_at = now()",
];

#[tokio::test]
async fn the_previous_releases_campaigns_merge_move_statements_run_against_the_undo_columns() {
    let t = TestDb::new().await.unwrap();
    // The expand: two nullable columns with no default; nothing else changed about the table.
    let columns: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT column_name, data_type, is_nullable, column_default \
         FROM information_schema.columns WHERE table_schema = 'campaigns' \
         AND table_name = 'merge_move' AND column_name IN ('undone_at', 'undo_outcome') \
         ORDER BY column_name",
    )
    .fetch_all(t.admin())
    .await
    .unwrap();
    assert_eq!(
        columns,
        vec![
            (
                "undo_outcome".to_owned(),
                "text".to_owned(),
                "YES".to_owned(),
                None
            ),
            (
                "undone_at".to_owned(),
                "timestamp with time zone".to_owned(),
                "YES".to_owned(),
                None
            ),
        ]
    );
    // N-1's statements run against the migrated database (rolled back): the first inserts the row
    // as the migrator, the rest run under Campaigns' role.
    for (n, sql) in N1_CAMPAIGNS_MERGE_MOVE_STATEMENTS.iter().enumerate() {
        let mut tx = t.admin().begin().await.unwrap();
        if n > 0 {
            tx.execute(AssertSqlSafe(
                N1_CAMPAIGNS_MERGE_MOVE_STATEMENTS[0].to_owned(),
            ))
            .await
            .unwrap();
            tx.execute("SET LOCAL ROLE harness_campaigns")
                .await
                .unwrap();
        }
        tx.execute(AssertSqlSafe((*sql).to_owned()))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        tx.rollback().await.unwrap();
    }
    let problems = n1_startup_check(t.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}

/// R1's CRM statements that touch rows an R2 flip changed (graph rows of module `directory`,
/// legacy rows with a regular or `directory` origin), frozen verbatim from this release (DR5a);
/// the ids are the records of `fixtures/r2_shape.sql` (adopted person `...a1`, adopted company
/// `...a2`, unadopted person `...b1`). They are the graph's lifecycle writes and the CRM's own
/// row writes. Never regenerate; a later release adds its own frozen copy.
const R1_CRM_FLIPPED_ROW_STATEMENTS: &[&str] = &[
    "SELECT id, prefix, number, module, state FROM graph.entity \
     WHERE id = '0193a000-0000-7000-8000-0000000000a1' FOR UPDATE",
    "UPDATE graph.entity SET title = 'Renamed', chip_state = 'active', visibility = 'org', \
     acl_principals = '{}', data_class = NULL, updated_at = now() \
     WHERE id = '0193a000-0000-7000-8000-0000000000a1'",
    "UPDATE graph.entity SET state = 'deleted', updated_at = now() \
     WHERE id = '0193a000-0000-7000-8000-0000000000a2'",
    "UPDATE graph.entity SET state = 'merged', merged_into = '0193a000-0000-7000-8000-0000000000b1', \
     title = '', chip_state = NULL, updated_at = now() \
     WHERE id = '0193a000-0000-7000-8000-0000000000a1'",
    "UPDATE graph.entity SET state = 'erased', merged_into = NULL, title = '', chip_state = NULL, \
     updated_at = now() WHERE id = '0193a000-0000-7000-8000-0000000000b1'",
    "UPDATE crm.company SET name = 'Renamed', version = version + 1, updated_at = now() \
     WHERE id = '0193a000-0000-7000-8000-0000000000a2'",
    "UPDATE crm.person SET full_name = 'Renamed', version = version + 1, updated_at = now() \
     WHERE id = '0193a000-0000-7000-8000-0000000000a1'",
    "UPDATE crm.person SET status = 'erased', full_name = NULL, phone = NULL, linkedin_url = NULL \
     WHERE id = '0193a000-0000-7000-8000-0000000000b1'",
    "DELETE FROM crm.person_email WHERE person_id = '0193a000-0000-7000-8000-0000000000b1'",
    "UPDATE crm.affiliation SET is_current = false \
     WHERE person_id = '0193a000-0000-7000-8000-0000000000a1'",
    "SELECT c.id, c.origin, c.status FROM crm.company c \
     JOIN graph.entity g ON g.id = c.id WHERE g.module = 'directory'",
];

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_current_release_starts_against_the_r2_shape() {
    use wrapt_core::Ctx;
    use wrapt_crm_api::{CreateCompany, CreatePerson};

    let t = crate::support::app_with(Vec::new()).await;
    let cx = Ctx::system("n1.r2-shape", t.clock.clone());
    let p = &t.app.platform;
    t.app
        .jobs
        .sync(&p.db, &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    // The release starts on the database as it is today: the baseline for the failure below.
    t.app.startup_checks(None).await.unwrap();

    // A person and a company R1 created, then the database R2 leaves behind.
    let crm = wrapt_app::modules::crm::service(p);
    let company: CreateCompany = serde_json::from_value(serde_json::json!({
        "name": "Kestrel Robotics", "domains": ["kestrel.example"]
    }))
    .unwrap();
    crm.create_company(&cx, company).await.unwrap();
    let person: CreatePerson = serde_json::from_value(serde_json::json!({
        "full_name": "Mara Example", "emails": [{"email": "mara@kestrel.example"}]
    }))
    .unwrap();
    crm.create_person(&cx, person).await.unwrap();
    crate::support::r2_shape::full(&t.test).await;
    let owners: Vec<(String, String)> = sqlx::query_as(
        "SELECT prefix, module FROM graph.prefix WHERE prefix IN ('C', 'P') ORDER BY prefix",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        owners,
        [
            ("C".into(), "directory".into()),
            ("P".into(), "directory".into())
        ],
        "the fixture flipped the prefixes"
    );

    // The start-up checks the server runs (version check, graph sync and check, events and jobs
    // grants, jobs reconcile, projects) all succeed; the stored owner is not rewritten.
    t.app
        .startup_checks(None)
        .await
        .unwrap_or_else(|e| panic!("R1 refuses to start on the R2 shape: {e}"));
    p.graph
        .check_database(&p.db, &cx)
        .await
        .unwrap_or_else(|e| panic!("graph check: {e}"));
    let owners_after: Vec<(String, String)> = sqlx::query_as(
        "SELECT prefix, module FROM graph.prefix WHERE prefix IN ('C', 'P') ORDER BY prefix",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        owners_after, owners,
        "start-up leaves the stored owner alone"
    );
    // The graph's consistency check (rows against the registry) finds no problem.
    let report = p
        .graph
        .check_consistency(&p.db, &cx, &p.registry_sources)
        .await
        .unwrap();
    assert!(report.is_consistent(), "{report:?}");
    // The previous release's migration-history check still passes.
    let problems = n1_startup_check(t.test.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");

    // R1's own CRM statements on the flipped rows run under the CRM's role (rolled back).
    for sql in R1_CRM_FLIPPED_ROW_STATEMENTS {
        let mut tx = t.test.db().pool().begin().await.unwrap();
        tx.execute("SET LOCAL ROLE harness_crm").await.unwrap();
        tx.execute(AssertSqlSafe((*sql).to_owned()))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        tx.rollback().await.unwrap();
    }
}

/// Release R1's graph registration of the CRM (DR5a), frozen
/// verbatim: the CRM owns `C`, `P` and `D`, and names `directory` as the previous owner of `C` and
/// `P`. Never regenerate; a later release adds its own frozen copy.
#[cfg(feature = "bundled-plugins")]
fn r1_crm_graph() -> wrapt_graph::ModuleGraph {
    use wrapt_graph::{LinkKindSpec, ModuleGraph, PrefixSpec};
    ModuleGraph {
        schema: wrapt_crm::SCHEMA,
        module: "crm",
        prefixes: &[
            PrefixSpec {
                prefix: wrapt_crm_api::COMPANY,
                module: "crm",
                entity_type: "company",
                children: &[],
                autodetect: false,
                route: "/crm/companies/{key}",
                previous_owner: Some("directory"),
            },
            PrefixSpec {
                prefix: wrapt_crm_api::PERSON,
                module: "crm",
                entity_type: "person",
                children: &[],
                autodetect: false,
                route: "/crm/people/{key}",
                previous_owner: Some("directory"),
            },
            PrefixSpec {
                prefix: wrapt_crm_api::DEAL,
                module: "crm",
                entity_type: "deal",
                children: &[],
                autodetect: false,
                route: "/crm/deals/{key}",
                previous_owner: None,
            },
        ],
        namespaces: &[],
        link_kinds: &[
            LinkKindSpec {
                kind: "deal_of",
                label: "deal of",
                inverse_label: "has deal",
                symmetric: false,
                allowed_from: Some(&["D"]),
                allowed_to: Some(&["C"]),
            },
            LinkKindSpec {
                kind: "works_at",
                label: "works at",
                inverse_label: "employs",
                symmetric: false,
                allowed_from: Some(&["P"]),
                allowed_to: Some(&["C"]),
            },
        ],
    }
}

/// Release R1 starts on the database release R2 leaves (DR5b, ADR-0126 section 15): the graph
/// registration R1 builds (the frozen copy of its CRM specs) syncs and checks against `P`/`C`
/// owned by `directory` with people and companies R2's code created, the stored owner stays
/// `directory`, R1's frozen row statements run under the CRM's role on records R2 wrote, and the
/// previous release's migration-history check passes.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn r1_starts_against_the_flipped_database() {
    use wrapt_core::Ctx;
    use wrapt_crm_api::{CreateCompany, CreatePerson};
    use wrapt_graph::{Graph, GraphRegistry};

    let t = crate::support::app_with(Vec::new()).await;
    let cx = Ctx::system("n1.flipped", t.clock.clone());
    let p = &t.app.platform;
    t.app
        .jobs
        .sync(&p.db, &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    // The start-up the server runs (it syncs the graph registry: the `P`/`C` rows).
    t.app.startup_checks(None).await.unwrap();
    // R2 (this code) creates a company and a person: the Directory registers them.
    let crm = wrapt_app::modules::crm::service(p);
    let company: CreateCompany = serde_json::from_value(serde_json::json!({
        "name": "Heron Robotics", "domains": ["heron.example"]
    }))
    .unwrap();
    let company = crm.create_company(&cx, company).await.unwrap();
    let person: CreatePerson = serde_json::from_value(serde_json::json!({
        "full_name": "Nell Example", "emails": [{"email": "nell@heron.example"}]
    }))
    .unwrap();
    let person = crm.create_person(&cx, person).await.unwrap();
    let modules: Vec<(String, String)> = sqlx::query_as(
        "SELECT prefix || '-' || number, module FROM graph.entity \
         WHERE prefix IN ('C', 'P') ORDER BY 1",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert!(
        modules
            .iter()
            .any(|(k, m)| *k == company.key && m == "directory")
            && modules
                .iter()
                .any(|(k, m)| *k == person.key && m == "directory"),
        "R2 creates people and organizations as the Directory's: {modules:?}"
    );
    // Records of the second part of the frozen fixture, adopted and unadopted ones.
    crate::support::r2_shape::full(&t.test).await;

    // R1's own start-up: its registry (frozen specs) syncs and checks against this database.
    let owners = || async {
        sqlx::query_as::<_, (String, String)>(
            "SELECT prefix, module FROM graph.prefix WHERE prefix IN ('C', 'D', 'P') ORDER BY 1",
        )
        .fetch_all(t.test.admin())
        .await
        .unwrap()
    };
    let before = owners().await;
    assert_eq!(
        before,
        [
            ("C".into(), "directory".into()),
            ("D".into(), "crm".into()),
            ("P".into(), "directory".into())
        ]
    );
    let r1 = Graph::new(
        GraphRegistry::builder()
            .module(r1_crm_graph())
            .build()
            .unwrap(),
    );
    r1.sync_registry(&p.db, &cx)
        .await
        .unwrap_or_else(|e| panic!("R1's registry sync refuses the flipped database: {e}"));
    r1.check_database(&p.db, &cx)
        .await
        .unwrap_or_else(|e| panic!("R1's graph check refuses the flipped database: {e}"));
    assert_eq!(owners().await, before, "R1 leaves the stored owner alone");

    // R1's frozen CRM statements on rows R2 wrote, under the CRM's role (rolled back).
    for sql in R1_CRM_FLIPPED_ROW_STATEMENTS {
        let mut tx = t.test.db().pool().begin().await.unwrap();
        tx.execute("SET LOCAL ROLE harness_crm").await.unwrap();
        tx.execute(AssertSqlSafe((*sql).to_owned()))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        tx.rollback().await.unwrap();
    }
    let problems = n1_startup_check(t.test.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}
