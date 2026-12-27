//! The schema (plan 5.1): tables, CHECKs, uniques; no enums, functions or triggers.

use std::collections::BTreeSet;

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use super::support::{Fx, member, user};

async fn names(f: &Fx, sql: &'static str) -> BTreeSet<String> {
    sqlx::query(sql)
        .fetch_all(f.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<String, _>(0))
        .collect()
}

#[tokio::test]
async fn the_schema_has_exactly_the_planned_tables() {
    let f = Fx::new().await;
    let tables = names(
        &f,
        "SELECT table_name::text FROM information_schema.tables
         WHERE table_schema = 'loops' AND table_name NOT LIKE '\\_%'",
    )
    .await;
    assert_eq!(
        tables,
        BTreeSet::from(
            [
                "demo_record",
                "loop",
                "loop_version",
                "migration_state",
                "output",
                "processed_event",
                "run",
                "run_event",
                "trigger"
            ]
            .map(str::to_owned)
        )
    );
}

#[tokio::test]
async fn no_enums_functions_or_triggers() {
    let f = Fx::new().await;
    let enums = names(
        &f,
        "SELECT t.typname::text FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
         WHERE n.nspname = 'loops' AND t.typtype = 'e'",
    )
    .await;
    assert!(enums.is_empty(), "{enums:?}");
    let functions = names(
        &f,
        "SELECT p.proname::text FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
         WHERE n.nspname = 'loops'",
    )
    .await;
    assert!(functions.is_empty(), "{functions:?}");
    let triggers = names(
        &f,
        "SELECT t.tgname::text FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'loops' AND NOT t.tgisinternal",
    )
    .await;
    assert!(triggers.is_empty(), "{triggers:?}");
}

#[tokio::test]
async fn the_loop_table_has_the_standard_columns() {
    let f = Fx::new().await;
    let columns = names(
        &f,
        "SELECT column_name::text FROM information_schema.columns
         WHERE table_schema = 'loops' AND table_name = 'loop'",
    )
    .await;
    for c in [
        "id",
        "number",
        "version",
        "visibility",
        "acl_principals",
        "data_class",
        "created_at",
        "updated_at",
        "created_by",
        "updated_by",
        "created_via",
        "updated_via",
        "archived_at",
        "deleted_at",
        "name",
        "owner_id",
        "task_ref",
        "status",
        "paused_reason",
        "paused_cause",
        "paused_at",
        "current_version_id",
        "draft_version_id",
        "consecutive_failures",
        "last_run_id",
        "last_run_status",
        "last_run_at",
        "schedule_generation",
        "schedule_synced_generation",
    ] {
        assert!(columns.contains(c), "missing loops.loop.{c}");
    }
}

async fn insert_loop(
    f: &Fx,
    status: &str,
    cause: Option<&str>,
    name: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO loops.loop (id, number, name, owner_id, status, paused_cause, created_at,
            updated_at, created_by, updated_by, created_via, updated_via, project_id)
         VALUES ($1, $2, $3, $4, $5, $6, now(), now(), $4, $4, '{}', '{}', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(Uuid::now_v7())
    .bind(i64::try_from(rand_number()).unwrap())
    .bind(name)
    .bind(user(1).as_uuid())
    .bind(status)
    .bind(cause)
    .execute(f.test.admin())
    .await
    .map(|_| ())
}

fn rand_number() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[tokio::test]
async fn the_loop_checks_reject_bad_values() {
    let f = Fx::new().await;
    insert_loop(&f, "draft", None, "ok").await.unwrap();
    assert!(
        insert_loop(&f, "running", None, "x").await.is_err(),
        "status"
    );
    assert!(
        insert_loop(&f, "paused", Some("because"), "x")
            .await
            .is_err(),
        "cause"
    );
    assert!(
        insert_loop(&f, "draft", None, "").await.is_err(),
        "empty name"
    );
    assert!(
        insert_loop(&f, "draft", None, &"n".repeat(201))
            .await
            .is_err(),
        "long name"
    );
}

async fn insert_version(
    f: &Fx,
    loop_id: Uuid,
    version: i32,
    state: &str,
    class: &str,
    instructions: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO loops.loop_version (id, loop_id, version, state, instructions, class,
            created_at, created_by) VALUES ($1, $2, $3, $4, $5, $6, now(), $7)",
    )
    .bind(Uuid::now_v7())
    .bind(loop_id)
    .bind(version)
    .bind(state)
    .bind(instructions)
    .bind(class)
    .bind(user(1).as_uuid())
    .execute(f.test.admin())
    .await
    .map(|_| ())
}

#[tokio::test]
async fn the_version_checks_and_uniques_hold() {
    let f = Fx::new().await;
    let created = f
        .create("Fictional loop", super::support::sandbox_def("Work."))
        .await;
    let id = created.loop_.id.as_uuid();
    // Version 1 exists (draft): same number, a second draft and a bad class are refused.
    assert!(
        insert_version(&f, id, 1, "published", "sandbox", "x")
            .await
            .is_err(),
        "unique number"
    );
    assert!(
        insert_version(&f, id, 2, "draft", "sandbox", "x")
            .await
            .is_err(),
        "one draft"
    );
    assert!(
        insert_version(&f, id, 2, "superseded", "robot", "x")
            .await
            .is_err(),
        "class"
    );
    assert!(
        insert_version(&f, id, 2, "superseded", "sandbox", &"i".repeat(20_001))
            .await
            .is_err(),
        "instructions over 20,000"
    );
    insert_version(&f, id, 2, "published", "sandbox", &"i".repeat(20_000))
        .await
        .unwrap();
    assert!(
        insert_version(&f, id, 3, "published", "sandbox", "x")
            .await
            .is_err(),
        "one published"
    );
}

#[tokio::test]
async fn run_and_output_checks_hold() {
    let f = Fx::new().await;
    let created = f
        .create("Fictional loop", super::support::sandbox_def("Work."))
        .await;
    let loop_id = created.loop_.id.as_uuid();
    let version_id: Uuid =
        sqlx::query_scalar("SELECT id FROM loops.loop_version WHERE loop_id = $1")
            .bind(loop_id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    let run = |number: i64, key: &str, status: &str, error_class: Option<&str>| {
        let key = key.to_owned();
        let status = status.to_owned();
        let error_class = error_class.map(str::to_owned);
        let f = &f;
        async move {
            sqlx::query(
                "INSERT INTO loops.run (id, loop_id, loop_version_id, number, trigger_kind,
                    trigger_key, status, error_class, queued_at, project_id)
                 VALUES ($1, $2, $3, $4, 'cron', $5, $6, $7, now(), '01930000-0000-7000-8000-00000000de01')",
            )
            .bind(Uuid::now_v7())
            .bind(loop_id)
            .bind(version_id)
            .bind(number)
            .bind(key)
            .bind(status)
            .bind(error_class)
            .execute(f.test.admin())
            .await
        }
    };
    run(1, "2026-10-25T08:00:00Z", "queued", None)
        .await
        .unwrap();
    assert!(run(1, "k2", "queued", None).await.is_err(), "unique number");
    assert!(
        run(2, "2026-10-25T08:00:00Z", "queued", None)
            .await
            .is_err(),
        "unique trigger key"
    );
    assert!(run(3, "k3", "paused", None).await.is_err(), "status");
    assert!(
        run(3, "k3", "failed", Some("oops")).await.is_err(),
        "error class"
    );
    run(3, "k3", "failed", Some("limit_exceeded"))
        .await
        .unwrap();

    let run_id: Uuid = sqlx::query_scalar("SELECT id FROM loops.run WHERE number = 1")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let output = |key: &str, kind: &str, state: &str| {
        let (key, kind, state) = (key.to_owned(), kind.to_owned(), state.to_owned());
        let f = &f;
        async move {
            sqlx::query(
                "INSERT INTO loops.output (id, run_id, kind, idempotency_key, state, created_at, updated_at)
                 VALUES ($1, $2, $3, $4, $5, now(), now())",
            )
            .bind(Uuid::now_v7())
            .bind(run_id)
            .bind(kind)
            .bind(key)
            .bind(state)
            .execute(f.test.admin())
            .await
        }
    };
    output("k1", "entity_create", "test").await.unwrap();
    assert!(
        output("k1", "entity_create", "test").await.is_err(),
        "unique key"
    );
    assert!(output("k2", "poem", "test").await.is_err(), "kind");
    assert!(output("k3", "alert", "done").await.is_err(), "state");

    sqlx::query("INSERT INTO loops.run_event (run_id, seq, at, kind, payload) VALUES ($1, 1, now(), 'x', $2)")
        .bind(run_id)
        .bind(json!({"a": 1}))
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(
        sqlx::query(
            "INSERT INTO loops.run_event (run_id, seq, at, kind) VALUES ($1, 1, now(), 'x')"
        )
        .bind(run_id)
        .execute(f.test.admin())
        .await
        .is_err(),
        "(run_id, seq) is the key"
    );
    let _ = member(1);
}

#[tokio::test]
async fn the_module_role_holds_the_derived_grants_only() {
    // The role can write its own tables and enqueue jobs, but cannot touch jobs.schedule.
    let f = Fx::new().await;
    let can: bool = sqlx::query_scalar(
        "SELECT has_table_privilege('harness_loops', 'jobs.job', 'INSERT')
           AND has_table_privilege('harness_loops', 'jobs.workflow_run', 'INSERT')
           AND has_table_privilege('harness_loops', 'graph.entity', 'INSERT')",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(can);
    let schedule: bool = sqlx::query_scalar(
        "SELECT has_table_privilege('harness_loops', 'jobs.schedule', 'INSERT')",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(!schedule);
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `loops` table, and the
/// storage options of the TOAST table where the plan names them.
#[tokio::test]
async fn loops_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str], &[&str]); 4] = [
        (
            "loops.run",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
            &[],
        ),
        (
            "loops.output",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "loops.run_event",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
            &[],
        ),
        (
            "loops.processed_event",
            &[
                "autovacuum_analyze_scale_factor=0.1",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
            &[],
        ),
    ];
    for (table, expected, toast) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(options, expected, "{table}");
        let mut toast_options: Vec<String> = sqlx::query_scalar(
            "SELECT unnest(t.reloptions) FROM pg_class c JOIN pg_class t ON t.oid = c.reltoastrelid \
             WHERE c.oid = $1::regclass",
        )
        .bind(table)
        .fetch_all(test.admin())
        .await
        .unwrap();
        toast_options.sort();
        assert_eq!(toast_options, toast, "{table} toast");
    }
}
