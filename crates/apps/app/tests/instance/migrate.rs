//! `wrapt_app::migrate::run` on an empty database (plan C1). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::build::of_this_build;
use support::{TestApp, build_on, config};
use wrapt_app::ProcessRole;
use wrapt_app::migrate::{self, MigrateError};
use wrapt_jobs::JobsError;
use wrapt_testkit::TestDb;

/// An unmigrated database and an app on it (no module besides the platform).
async fn empty_app(settings: &[(&str, &str)]) -> TestApp {
    let test = TestDb::empty().await.unwrap();
    let config = config(&test, settings);
    build_on(test, config, ProcessRole::Server, vec![]).await
}

/// Every privilege `harness_identity` holds on tables and schemas, as sorted text lines.
async fn identity_privileges(t: &TestApp) -> Vec<String> {
    let mut lines: Vec<String> = sqlx::query_scalar(
        "SELECT table_schema || '.' || table_name || ' ' || privilege_type \
         FROM information_schema.table_privileges WHERE grantee = 'harness_identity' \
           AND table_schema IN ('events', 'audit')",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    let schemas: Vec<String> = sqlx::query_scalar(
        "SELECT n.nspname || ' ' || a.privilege_type FROM pg_namespace n, \
           LATERAL aclexplode(n.nspacl) a \
         WHERE a.grantee = 'harness_identity'::regrole AND n.nspname IN ('events', 'audit')",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    lines.extend(schemas.into_iter().map(|s| format!("schema {s}")));
    lines.sort();
    lines
}

#[tokio::test]
async fn migrate_builds_the_schemas_grants_identity_and_syncs_jobs() {
    let t = empty_app(&[]).await;
    let report = migrate::run(&t.app, Some(1)).await.unwrap();

    let applied: Vec<&str> = report
        .migration
        .migrators
        .iter()
        .map(|m| m.schema.as_str())
        .collect();
    assert_eq!(
        applied,
        of_this_build(&[
            "identity",
            "projects",
            "graph",
            "events",
            "audit",
            "jobs",
            "settings",
            "api",
            "wrapt_foundation_v1",
            "wrapt_api_v1",
            "files",
            "mail",
            "search",
            "ai",
            "console",
            "integrations",
            "privacy",
            "plugins",
            "relocation",
            "directory",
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
            "outreach"
        ])
    );
    assert!(
        report
            .migration
            .migrators
            .iter()
            .all(|m| !m.applied.is_empty())
    );
    assert_eq!(report.generation, 1);

    let schemas: Vec<String> = sqlx::query_scalar(
        "SELECT schema_name FROM information_schema.schemata \
         WHERE schema_name IN ('ai', 'identity', 'graph', 'events', 'audit', 'jobs', 'settings', 'api', 'mail', 'search', 'shell', 'tasks', 'integrations') \
         ORDER BY 1",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        schemas,
        of_this_build(&[
            "ai",
            "api",
            "audit",
            "events",
            "graph",
            "identity",
            "integrations",
            "jobs",
            "mail",
            "search",
            "settings",
            "shell",
            "tasks"
        ])
    );

    // Exactly the privileges derived from wrapt-events' grants.toml.
    assert_eq!(
        identity_privileges(&t).await,
        [
            "audit.entry INSERT",
            "events.outbox INSERT",
            "schema audit USAGE",
            "schema events USAGE",
        ]
    );

    // The deploy step synced the queues and the static schedules.
    let queues: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs.queue")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(queues, i64::try_from(t.app.jobs.queues().len()).unwrap());
    assert!(queues > 0);
    let schedules: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs.schedule")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        schedules,
        i64::try_from(t.app.jobs.schedules().len()).unwrap()
    );
    assert!(schedules > 0);
}

#[test]
fn settings_receives_the_derived_events_grants() {
    let statements = migrate::platform_grant_statements();
    for expected in [
        "GRANT USAGE ON SCHEMA events TO harness_settings",
        "GRANT USAGE ON SCHEMA audit TO harness_settings",
        "GRANT INSERT ON events.outbox TO harness_settings",
        "GRANT INSERT ON audit.entry TO harness_settings",
    ] {
        assert!(
            statements.iter().any(|s| s == expected),
            "{expected}: {statements:?}"
        );
    }
}

#[tokio::test]
async fn a_second_run_applies_nothing_and_changes_no_privilege() {
    let t = empty_app(&[]).await;
    migrate::run(&t.app, Some(1)).await.unwrap();
    let before = identity_privileges(&t).await;

    let again = migrate::run(&t.app, Some(1)).await.unwrap();
    assert!(
        again
            .migration
            .migrators
            .iter()
            .all(|m| m.applied.is_empty()),
        "{again:?}"
    );
    assert!(again.sync.queues_changed.is_empty());
    assert!(again.sync.schedules_created.is_empty());
    assert_eq!(identity_privileges(&t).await, before);
}

#[tokio::test]
async fn a_lower_generation_fails_with_stale_generation() {
    let t = empty_app(&[]).await;
    migrate::run(&t.app, Some(10)).await.unwrap();
    let error = migrate::run(&t.app, Some(5)).await.unwrap_err();
    assert!(
        matches!(
            error,
            MigrateError::Jobs(JobsError::StaleGeneration {
                given: 5,
                stored: 10
            })
        ),
        "{error}"
    );
}

#[tokio::test]
async fn the_startup_checks_pass_after_migrate() {
    let t = empty_app(&[]).await;
    migrate::run(&t.app, Some(1)).await.unwrap();
    t.app.startup_checks(None).await.unwrap();
}

#[tokio::test]
async fn the_generation_falls_back_to_the_release_config_then_the_clock() {
    let t = empty_app(&[("WRAPT__RELEASE__GENERATION", "7")]).await;
    let report = migrate::run(&t.app, None).await.unwrap();
    assert_eq!(report.generation, 7);
    let stored: i64 = sqlx::query_scalar("SELECT generation FROM jobs.reconcile WHERE id = 1")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, 7);

    let t = empty_app(&[]).await;
    let report = migrate::run(&t.app, None).await.unwrap();
    let now = u64::try_from(
        wrapt_core::time::Clock::now(&*t.clock)
            .as_jiff()
            .as_second(),
    )
    .unwrap();
    assert_eq!(report.generation, now);
}

/// The state the owner's development database was in before the Samples module was removed
/// (2026-10-26): schema, history table, default privileges and the cross-schema grants of
/// `harness_samples`, plus the `SMP` registry row and one `SMP-1` entity that stay behind. It
/// also has a monthly `threads.event` partition that the threads sweep created through the DDL
/// pool's login role, so harness_migrator holds no privilege on it (2026-10-27: a schema-wide
/// `REVOKE ALL ON ALL TABLES IN SCHEMA threads` failed on such a partition). The migrate step now
/// also hands that partition to harness_migrator before it retires anything (see
/// `a_threads_partition_the_ddl_pool_created_as_its_login_role_is_handed_to_the_migrator`);
/// wrapt-db's `run_all` tests cover retiring beside a partition harness_migrator cannot manage.
const SAMPLES_BEFORE_REMOVAL: &str = "\
    CREATE TABLE threads.event_p209901 PARTITION OF threads.event \
        FOR VALUES FROM ('2099-01-01 00:00:00+00') TO ('2099-02-01 00:00:00+00'); \
    DO $$ BEGIN \
        IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'harness_samples') THEN \
            CREATE ROLE harness_samples NOLOGIN; \
        END IF; \
    END $$; \
    CREATE SCHEMA samples AUTHORIZATION harness_migrator; \
    CREATE TABLE samples.sample (id uuid PRIMARY KEY, title text NOT NULL); \
    CREATE TABLE samples._sqlx_migrations (version bigint PRIMARY KEY, description text NOT NULL, \
        installed_on timestamptz NOT NULL DEFAULT now(), success boolean NOT NULL, \
        checksum bytea NOT NULL, execution_time bigint NOT NULL); \
    INSERT INTO samples._sqlx_migrations VALUES (20261021000001, 'init', now(), true, '\\x00', 1); \
    ALTER TABLE samples.sample OWNER TO harness_migrator; \
    ALTER TABLE samples._sqlx_migrations OWNER TO harness_migrator; \
    GRANT USAGE ON SCHEMA samples TO harness_samples; \
    GRANT SELECT, INSERT, UPDATE, DELETE ON samples.sample TO harness_samples; \
    ALTER DEFAULT PRIVILEGES FOR ROLE harness_migrator IN SCHEMA samples \
        GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO harness_samples; \
    ALTER DEFAULT PRIVILEGES FOR ROLE harness_migrator IN SCHEMA samples \
        GRANT USAGE, SELECT, UPDATE ON SEQUENCES TO harness_samples; \
    GRANT harness_samples TO harness_app WITH INHERIT FALSE, SET TRUE; \
    GRANT USAGE ON SCHEMA events, audit, graph, jobs TO harness_samples; \
    GRANT INSERT ON events.outbox, audit.entry TO harness_samples; \
    GRANT SELECT, INSERT, UPDATE, DELETE ON graph.entity, graph.prefix TO harness_samples; \
    GRANT SELECT, INSERT ON jobs.job TO harness_samples; \
    GRANT INSERT ON jobs.workflow_run, jobs.workflow_step, jobs.workflow_signal TO harness_samples; \
    GRANT USAGE ON SEQUENCE graph.key_seq_smp TO harness_samples; \
    INSERT INTO graph.prefix (prefix, module, entity_type, autodetect) \
        VALUES ('SMP', 'samples', 'sample', true) ON CONFLICT DO NOTHING; \
    INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
        VALUES ('01930000-0000-7000-8000-000000000001', 'SMP', 1, 'samples', 'sample', \
                'A leftover sample', 'org'); \
    INSERT INTO search.document (doc_id, entity_id, ref, module, kind, part, title, visibility, \
                                 updated_at, source_version, doc_sha256) \
        VALUES ('01930000-0000-7000-8000-0000000000d1', '01930000-0000-7000-8000-000000000001', \
                'SMP-1', 'samples', 'sample', 'main', 'Welcome to Wrapt samples', 'org', \
                now(), 1, '\\x00'); \
    INSERT INTO search.entity_state (entity_id, ref, kind, source_version, indexed_at, checked_at) \
        VALUES ('01930000-0000-7000-8000-000000000001', 'SMP-1', 'sample', 1, now(), now()); \
    INSERT INTO search.backfill (kind, updated_at) VALUES ('sample', now()); \
    DELETE FROM search._sqlx_migrations WHERE description = 'drop retired samples index';";

const SAMPLES_PRIVILEGES: &str = "SELECT count(*) FROM pg_shdepend d WHERE d.deptype = 'a' \
    AND d.dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
    AND d.refobjid = (SELECT oid FROM pg_roles WHERE rolname = 'harness_samples')";

#[tokio::test]
async fn a_database_that_still_has_the_samples_schema_migrates_cleanly() {
    let t = support::app_with(vec![]).await;
    sqlx::raw_sql(SAMPLES_BEFORE_REMOVAL)
        .execute(t.test.admin())
        .await
        .unwrap();
    let before: i64 = sqlx::query_scalar(SAMPLES_PRIVILEGES)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert!(before > 0, "the set-up leaves harness_samples privileges");
    let foreign: bool = sqlx::query_scalar(
        "SELECT NOT has_table_privilege('harness_migrator', 'threads.event_p209901', \
             'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER') \
         AND pg_get_userbyid(relowner) <> 'harness_migrator' \
         FROM pg_class WHERE oid = 'threads.event_p209901'::regclass",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert!(
        foreign,
        "harness_migrator can do nothing with the partition"
    );

    // The deploy step, as `wrapt-server migrate` runs it.
    let report = migrate::run(&t.app, Some(1)).await.unwrap();
    assert_eq!(report.migration.retired, ["samples"]);

    let schema: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'samples')")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert!(!schema, "the samples schema is gone");
    let left: i64 = sqlx::query_scalar(SAMPLES_PRIVILEGES)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        left, 0,
        "harness_samples holds no privilege in this database"
    );

    // The startup checks pass, including the registry sync with the leftover SMP row.
    t.app.startup_checks(None).await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM graph.prefix WHERE prefix = 'SMP'")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        rows, 1,
        "the retired prefix row stays: keys are never reused"
    );

    // Search kept an index of the samples; its own migration removed it.
    for (what, sql) in [
        (
            "documents",
            "SELECT count(*) FROM search.document WHERE module = 'samples' OR kind = 'sample'",
        ),
        (
            "entity state",
            "SELECT count(*) FROM search.entity_state WHERE kind = 'sample'",
        ),
        (
            "backfill rows",
            "SELECT count(*) FROM search.backfill WHERE kind = 'sample'",
        ),
    ] {
        let n: i64 = sqlx::query_scalar(sql)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
        assert_eq!(n, 0, "no search {what} for the retired Samples remain");
    }

    // A second deploy has nothing left to retire.
    let again = migrate::run(&t.app, Some(1)).await.unwrap();
    assert!(again.migration.retired.is_empty());

    // SMP-1 resolves as unavailable, not as an error.
    support::load_fixture_people(&t).await;
    let app = support::http_app(&t);
    let cookie = support::sign_in(&app, support::TOM).await;
    let res = support::send(&app, support::get_with("/api/v1/refs/SMP-1", &cookie), None).await;
    assert_eq!(res.status(), axum::http::StatusCode::OK);
    let body = support::body_json(res).await;
    assert_eq!(body["state"], "unavailable", "{body}");

    // And a search for the old title does not find it.
    let res = support::send(
        &app,
        support::get_with("/api/v1/search?q=Welcome%20to%20Wrapt%20samples", &cookie),
        None,
    )
    .await;
    assert_eq!(res.status(), axum::http::StatusCode::OK);
    let body = support::body_json(res).await;
    assert!(!body.to_string().contains("SMP-1"), "{body}");
}

/// The owner and whether `harness_threads` holds each of the threads schema's default table
/// privileges on `threads.event_p209902` (checked one by one: a list given to
/// `has_table_privilege` is true when any one of them is held).
const THREADS_PARTITION: &str = "SELECT pg_get_userbyid(relowner)::text, \
        has_table_privilege('harness_threads', oid, 'SELECT') \
        AND has_table_privilege('harness_threads', oid, 'INSERT') \
        AND has_table_privilege('harness_threads', oid, 'UPDATE') \
        AND has_table_privilege('harness_threads', oid, 'DELETE') \
    FROM pg_class WHERE oid = 'threads.event_p209902'::regclass";

#[tokio::test]
async fn a_threads_partition_the_ddl_pool_created_as_its_login_role_is_handed_to_the_migrator() {
    // An early version of the threads sweep created its monthly partitions through the DDL pool's
    // login role without switching to harness_migrator; old databases can have some.
    let t = support::app_with(vec![]).await;
    sqlx::raw_sql(
        "CREATE TABLE threads.event_p209902 PARTITION OF threads.event \
             FOR VALUES FROM ('2099-02-01 00:00:00+00') TO ('2099-03-01 00:00:00+00')",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let (owner, privileges): (String, bool) = sqlx::query_as(THREADS_PARTITION)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_ne!(owner, "harness_migrator");
    assert!(!privileges);

    // The deploy step hands it over.
    migrate::run(&t.app, Some(1)).await.unwrap();
    let (owner, privileges): (String, bool) = sqlx::query_as(THREADS_PARTITION)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(owner, "harness_migrator");
    assert!(privileges, "harness_threads holds its default privileges");
}
