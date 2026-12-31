//! The jobs schema (plan T2): tables, checks, foreign keys and the partial indexes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::{PgPool, query, query_scalar};
use support::sqlstate;
use uuid::Uuid;
use wrapt_testkit::TestDb;

async fn queue(pool: &PgPool, name: &str) {
    query("INSERT INTO jobs.queue (name, max_concurrency, updated_at) VALUES ($1, 4, now())")
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
}

/// Inserts a job with the given state and optional keys, returning the database's verdict.
async fn job(
    pool: &PgPool,
    queue: &str,
    state: &str,
    priority: i16,
    max_attempts: i64,
    unique_key: Option<&str>,
    ordering: Option<(&str, i64)>,
) -> Result<(), sqlx::Error> {
    query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, priority, max_attempts, run_at, \
           unique_key, ordering_key, ordering_seq, actor, correlation_id, created_at, updated_at) \
         VALUES ($1, $2, 'fx.ok', '{}', $3, $4, $5, now(), $6, $7, $8, '{}', $1, now(), now())",
    )
    .bind(Uuid::now_v7())
    .bind(queue)
    .bind(state)
    .bind(priority)
    .bind(max_attempts)
    .bind(unique_key)
    .bind(ordering.map(|o| o.0))
    .bind(ordering.map(|o| o.1))
    .execute(pool)
    .await
    .map(|_| ())
}

async fn setup() -> (TestDb, PgPool) {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin().clone();
    queue(&pool, "q1").await;
    (test, pool)
}

#[tokio::test]
async fn the_nine_tables_exist_in_the_jobs_schema() {
    let (_test, pool) = setup().await;
    let tables: Vec<String> = query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'jobs' AND table_type = 'BASE TABLE' AND table_name <> '_sqlx_migrations' \
         ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "job",
            "queue",
            "rate_bucket",
            "reconcile",
            "schedule",
            "singleton",
            "workflow_run",
            "workflow_signal",
            "workflow_step"
        ]
    );
}

#[tokio::test]
async fn checks_reject_bad_values() {
    let (_test, pool) = setup().await;
    job(&pool, "q1", "available", 2, 3, None, None)
        .await
        .unwrap();
    // An unknown state.
    let e = job(&pool, "q1", "bogus", 2, 3, None, None)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&e), "23514");
    // Priorities 5 and -1.
    for p in [5, -1] {
        let e = job(&pool, "q1", "available", p, 3, None, None)
            .await
            .unwrap_err();
        assert_eq!(sqlstate(&e), "23514", "priority {p}");
    }
    for p in [0, 4] {
        job(&pool, "q1", "available", p, 3, None, None)
            .await
            .unwrap();
    }
    // max_attempts 0.
    let e = job(&pool, "q1", "available", 2, 0, None, None)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&e), "23514");
    // A bad queue name.
    let e = query(
        "INSERT INTO jobs.queue (name, max_concurrency, updated_at) VALUES ('Bad-Name', 1, now())",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&e), "23514");
    let e = query(
        "INSERT INTO jobs.queue (name, max_concurrency, updated_at) VALUES ('ok_name', -1, now())",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&e), "23514");
}

#[tokio::test]
async fn a_job_on_an_unknown_queue_is_rejected_by_the_foreign_key() {
    let (_test, pool) = setup().await;
    let e = job(&pool, "nowhere", "available", 2, 3, None, None)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&e), "23503");
}

#[tokio::test]
async fn the_unique_key_covers_only_pending_and_running_jobs() {
    let (_test, pool) = setup().await;
    job(&pool, "q1", "completed", 2, 3, Some("k"), None)
        .await
        .unwrap();
    // A finished first job does not block a second.
    job(&pool, "q1", "available", 2, 3, Some("k"), None)
        .await
        .unwrap();
    for state in ["available", "retryable", "running"] {
        let e = job(&pool, "q1", state, 2, 3, Some("k"), None)
            .await
            .unwrap_err();
        assert_eq!(sqlstate(&e), "23505", "second job {state}");
    }
    // Final states never conflict.
    for state in ["completed", "cancelled", "discarded"] {
        job(&pool, "q1", state, 2, 3, Some("k"), None)
            .await
            .unwrap();
    }
    // Each pending state blocks.
    for (key, state) in [("a", "retryable"), ("b", "running")] {
        job(&pool, "q1", state, 2, 3, Some(key), None)
            .await
            .unwrap();
        let e = job(&pool, "q1", "available", 2, 3, Some(key), None)
            .await
            .unwrap_err();
        assert_eq!(sqlstate(&e), "23505", "{state} blocks");
    }
}

#[tokio::test]
async fn at_most_one_job_per_ordering_key_runs() {
    let (_test, pool) = setup().await;
    job(&pool, "q1", "running", 2, 3, None, Some(("K", 1)))
        .await
        .unwrap();
    let e = job(&pool, "q1", "running", 2, 3, None, Some(("K", 2)))
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&e), "23505");
    // Other states and other keys are fine.
    for (i, state) in [
        "available",
        "retryable",
        "completed",
        "cancelled",
        "discarded",
    ]
    .into_iter()
    .enumerate()
    {
        job(
            &pool,
            "q1",
            state,
            2,
            3,
            None,
            Some(("K", 10 + i64::try_from(i).unwrap())),
        )
        .await
        .unwrap();
    }
    job(&pool, "q1", "running", 2, 3, None, Some(("other", 1)))
        .await
        .unwrap();
    // A key whose running job is gone admits a new running one.
    query("UPDATE jobs.job SET state = 'completed' WHERE ordering_key = 'K' AND state = 'running'")
        .execute(&pool)
        .await
        .unwrap();
    job(&pool, "q1", "running", 2, 3, None, Some(("K", 20)))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_key_needs_a_position_and_a_position_needs_a_key() {
    let (_test, pool) = setup().await;
    // Both or neither.
    let e = query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, run_at, ordering_key, actor, \
           correlation_id, created_at, updated_at) \
         VALUES (gen_random_uuid(), 'q1', 'fx.ok', '{}', 'available', now(), 'K', '{}', gen_random_uuid(), now(), now())",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&e), "23514");
    let e = query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, run_at, ordering_seq, actor, \
           correlation_id, created_at, updated_at) \
         VALUES (gen_random_uuid(), 'q1', 'fx.ok', '{}', 'available', now(), 1, '{}', gen_random_uuid(), now(), now())",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&e), "23514");
    job(&pool, "q1", "available", 2, 3, None, None)
        .await
        .unwrap();
    job(&pool, "q1", "available", 2, 3, None, Some(("K", 1)))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_job_table_is_tuned_and_has_the_expected_partial_indexes() {
    let (_test, pool) = setup().await;
    let options: Vec<String> = query_scalar(
        "SELECT unnest(reloptions) FROM pg_class WHERE oid = 'jobs.job'::regclass ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(options.contains(&"fillfactor=70".to_owned()), "{options:?}");
    assert!(
        options.contains(&"autovacuum_vacuum_scale_factor=0.01".to_owned()),
        "{options:?}"
    );

    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT indexname::text, indexdef FROM pg_indexes \
         WHERE schemaname = 'jobs' AND tablename = 'job' AND indexname <> 'job_pkey' ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let names: Vec<&str> = rows.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "job_fetch_idx",
            "job_finished_idx",
            "job_ordering_running_idx",
            "job_ordering_seq_idx",
            "job_running_idx",
            "job_schedule_idx",
            "job_unique_idx",
            "job_workflow_run_idx"
        ]
    );
    let def = |name: &str| rows.iter().find(|(n, _)| n == name).unwrap().1.clone();
    assert!(def("job_unique_idx").contains("UNIQUE"));
    assert!(def("job_ordering_running_idx").contains("UNIQUE"));
    assert!(def("job_fetch_idx").contains("(queue, priority, run_at, id)"));
    assert!(
        def("job_fetch_idx").contains("'available'")
            && def("job_fetch_idx").contains("'retryable'")
    );
    assert!(def("job_running_idx").contains("'running'"));
    assert!(def("job_ordering_seq_idx").contains("ordering_key IS NOT NULL"));
    assert!(def("job_schedule_idx").contains("schedule_name IS NOT NULL"));
    assert!(def("job_finished_idx").contains("'completed'"));

    let due: String = query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE schemaname = 'jobs' AND indexname = 'schedule_due_idx'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        due.contains("(next_run_at)") && due.contains("enabled"),
        "{due}"
    );
}

#[tokio::test]
async fn schedule_checks_and_the_reconcile_row() {
    let (_test, pool) = setup().await;
    let insert = |source: &'static str, misfire: &'static str, overlap: &'static str| {
        let pool = pool.clone();
        async move {
            query(
                "INSERT INTO jobs.schedule (id, name, source, cron, timezone, kind, args, misfire, \
                   overlap, next_run_at, next_fire_local, actor, created_at, updated_at) \
                 VALUES (gen_random_uuid(), gen_random_uuid()::text, $1, '* * * * *', 'UTC', 'fx.ok', '{}', \
                   $2, $3, now(), '2026-01-01T00:00:00', '{}', now(), now())",
            )
            .bind(source)
            .bind(misfire)
            .bind(overlap)
            .execute(&pool)
            .await
        }
    };
    insert("static", "run_once", "skip").await.unwrap();
    insert("dynamic", "skip", "cancel_previous").await.unwrap();
    for (s, m, o) in [
        ("other", "skip", "skip"),
        ("static", "never", "skip"),
        ("static", "skip", "twice"),
    ] {
        assert_eq!(
            sqlstate(&insert(s, m, o).await.unwrap_err()),
            "23514",
            "{s} {m} {o}"
        );
    }
    // The reconcile table holds one row, id 1.
    query("INSERT INTO jobs.reconcile (id, generation, reconciled_at, reconciled_by) VALUES (1, 1, now(), 'x')")
        .execute(&pool)
        .await
        .unwrap();
    let e = query("INSERT INTO jobs.reconcile (id, generation, reconciled_at, reconciled_by) VALUES (2, 1, now(), 'x')")
        .execute(&pool)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&e), "23514");
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `jobs` table.
#[tokio::test]
async fn jobs_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str]); 5] = [
        (
            "jobs.job",
            &[
                "autovacuum_analyze_scale_factor=0.02",
                "autovacuum_vacuum_insert_scale_factor=0.02",
                "autovacuum_vacuum_scale_factor=0.01",
                "fillfactor=70",
            ],
        ),
        (
            "jobs.singleton",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
            ],
        ),
        (
            "jobs.rate_bucket",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "jobs.schedule",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        ("jobs.queue", &[]),
    ];
    for (table, expected) in cases {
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
    }
}

/// The database functions take the same advisory locks as this crate: a claim or an enqueue
/// through a function and one of the server's own statements must wait for each other.
#[tokio::test]
async fn the_database_functions_take_this_crates_advisory_locks() {
    let db = TestDb::new().await.unwrap();
    for (function, namespace) in [
        ("job_claim", wrapt_jobs::JOBS_LOCK_NAMESPACE),
        ("_ordering_next", wrapt_jobs::JOBS_ORDERING_NAMESPACE),
    ] {
        let body: String = sqlx::query_scalar(
            "SELECT p.prosrc FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname = 'wrapt_foundation_v1' AND p.proname = $1",
        )
        .bind(function)
        .fetch_one(db.admin())
        .await
        .unwrap();
        let lock = format!("pg_advisory_xact_lock({namespace}, hashtext(");
        assert_eq!(
            body.matches(&lock).count(),
            1,
            "{function} does not take {lock}"
        );
    }
}
