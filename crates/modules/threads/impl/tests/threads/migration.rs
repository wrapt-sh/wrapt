//! The Threads schema: tables, CHECKs, partitioning, the role's reach and the TH key sequence.
//! Needs `WRAPT_TEST_DATABASE_URL` (or the lane's `WRAPT_PG_*`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use sqlx::{Executor, Row};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::SystemClock;
use wrapt_db::Tx;
use wrapt_testkit::TestDb;
use wrapt_threads::SCHEMA;

const TABLES: &[&str] = &[
    "agent_catalog",
    "approval",
    "capacity_bucket",
    "capacity_quota",
    "context_ref",
    "driver_command",
    "event",
    "event_blob",
    "event_default",
    "event_receipt",
    "pool_credential",
    "pool_lease",
    "pool_usage",
    "pooled_acceptance",
    "pr_link",
    "pr_check_suite",
    "migration_state",
    "processed_event",
    "project_skillset",
    "project_setting",
    "project_skillset_setting",
    "provision_step",
    "runner_binding",
    "runner_lease",
    "runner_profile",
    "sandbox",
    "thread",
    "thread_handover",
    "thread_harness",
    "thread_member",
    "thread_repo",
    "thread_source",
    "thread_usage",
    "user_freeze",
];

fn cx() -> Ctx {
    Ctx::system("threads.test", Arc::new(SystemClock))
}

/// Inserts a thread with foreign keys unchecked (the identity rows are not the subject here).
async fn insert_thread(
    conn: &mut sqlx::PgConnection,
    number: i64,
    status: &str,
    extra: &str,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    let user = Uuid::now_v7();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO threads.thread (id, number, created_by, updated_by, created_via, updated_via,
            title, owner_id, status, agent, model {extra}, platform_project_id)
         VALUES ($1, $2, $3, $3, '{{}}', '{{}}', 'T', $3, $4, 'claude', 'claude-opus-5-5' {}, '01930000-0000-7000-8000-00000000de01')",
        if extra.is_empty() { "" } else { ", 'x'" }
    )))
    .bind(id)
    .bind(number)
    .bind(user)
    .bind(status)
    .execute(conn)
    .await?;
    Ok(id)
}

async fn unchecked(test: &TestDb) -> sqlx::pool::PoolConnection<sqlx::Postgres> {
    let mut conn = test.admin().acquire().await.unwrap();
    conn.execute("SET session_replication_role = replica")
        .await
        .unwrap();
    conn
}

/// OS5b-1: the host's agent listings hold one row per place and agent, with closed lists.
#[tokio::test]
async fn the_agent_catalog_checks_its_place_agent_and_error() {
    let test = TestDb::new().await.unwrap();
    let insert = |place: &'static str,
                  agent: &'static str,
                  code: Option<&'static str>,
                  error: String| {
        let pool = test.admin().clone();
        async move {
            sqlx::query(
                "INSERT INTO threads.agent_catalog (place, agent, error_code, error) VALUES ($1, $2, $3, $4)",
            )
            .bind(place)
            .bind(agent)
            .bind(code)
            .bind(error)
            .execute(&pool)
            .await
        }
    };
    insert("host", "claude", Some("cli_not_found"), "x".repeat(300))
        .await
        .unwrap();
    assert!(
        insert("host", "claude", None, String::new()).await.is_err(),
        "one row per agent"
    );
    assert!(insert("image", "codex", None, String::new()).await.is_err());
    assert!(insert("host", "cursor", None, String::new()).await.is_err());
    assert!(
        insert("host", "codex", Some("timeout"), String::new())
            .await
            .is_err()
    );
    assert!(
        insert("host", "codex", Some("failed"), "x".repeat(301))
            .await
            .is_err()
    );
    let models: serde_json::Value =
        sqlx::query_scalar("SELECT models FROM threads.agent_catalog WHERE agent = 'claude'")
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(models, serde_json::json!([]));
    test.close().await.unwrap();
}

#[tokio::test]
async fn every_table_of_the_plan_exists() {
    let test = TestDb::new().await.unwrap();
    let rows = sqlx::query(
        "SELECT table_name FROM information_schema.tables WHERE table_schema = 'threads'",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    let have: Vec<String> = rows.iter().map(|r| r.get::<String, _>(0)).collect();
    for t in TABLES {
        assert!(have.iter().any(|h| h == t), "missing threads.{t}");
    }
    test.close().await.unwrap();
}

#[tokio::test]
async fn checks_reject_bad_values() {
    let test = TestDb::new().await.unwrap();
    let mut conn = unchecked(&test).await;
    insert_thread(&mut conn, 1, "queued", "").await.unwrap();
    for bad in ["sleeping", "RUNNING"] {
        assert!(insert_thread(&mut conn, 2, bad, "").await.is_err(), "{bad}");
    }
    // A failed thread must carry its class.
    assert!(insert_thread(&mut conn, 3, "failed", "").await.is_err());
    // Duplicate numbers are refused.
    assert!(insert_thread(&mut conn, 1, "queued", "").await.is_err());
    // Sandbox ids are th-<n>; states and desired states are closed lists.
    let t = insert_thread(&mut conn, 4, "queued", "").await.unwrap();
    let sandbox = |id: &str, desired: &str, state: &str| {
        sqlx::query(
            "INSERT INTO threads.sandbox (id, thread_id, desired_state, state) VALUES ($1, $2, $3, $4)",
        )
        .bind(id.to_owned())
        .bind(t)
        .bind(desired.to_owned())
        .bind(state.to_owned())
    };
    assert!(
        sandbox("TH-4", "running", "pending")
            .execute(&mut *conn)
            .await
            .is_err()
    );
    assert!(
        sandbox("th-4", "flying", "pending")
            .execute(&mut *conn)
            .await
            .is_err()
    );
    assert!(
        sandbox("th-4", "running", "napping")
            .execute(&mut *conn)
            .await
            .is_err()
    );
    sandbox("th-4", "running", "suspended_hot")
        .execute(&mut *conn)
        .await
        .unwrap();
    // A bucket needs a holder unless it is pooled.
    let bucket = |sharing: &str, label: &str| {
        sqlx::query(
            "INSERT INTO threads.capacity_bucket (id, label, provider, sharing, created_by)
             VALUES ($1, $2, 'anthropic', $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(label.to_owned())
        .bind(sharing.to_owned())
        .bind(Uuid::now_v7())
    };
    assert!(bucket("personal", "a").execute(&mut *conn).await.is_err());
    bucket("pooled", "b").execute(&mut *conn).await.unwrap();
    assert!(bucket("shared", "c").execute(&mut *conn).await.is_err());
    drop(conn);
    test.close().await.unwrap();
}

#[tokio::test]
async fn capacity_quota_is_one_seeded_row() {
    let test = TestDb::new().await.unwrap();
    let row = sqlx::query("SELECT id, next_fence FROM threads.capacity_quota")
        .fetch_all(test.admin())
        .await
        .unwrap();
    assert_eq!(row.len(), 1);
    assert_eq!(row[0].get::<i64, _>(0), 1);
    assert!(
        sqlx::query("INSERT INTO threads.capacity_quota (id) VALUES (2)")
            .execute(test.admin())
            .await
            .is_err()
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn events_are_range_partitioned_with_a_default_and_seq_is_unique_per_thread_and_time() {
    let test = TestDb::new().await.unwrap();
    let mut conn = unchecked(&test).await;
    let t = insert_thread(&mut conn, 1, "queued", "").await.unwrap();
    let insert = |seq: i64, at: &str| {
        sqlx::query(
            "INSERT INTO threads.event (thread_id, seq, at, origin, kind, payload, event_id)
             VALUES ($1, $2, $3::timestamptz, 'chat', 'message.agent', '{}', $4)",
        )
        .bind(t)
        .bind(seq)
        .bind(at.to_owned())
        .bind(Uuid::now_v7())
    };
    insert(1, "2026-10-25T10:00:00Z")
        .execute(&mut *conn)
        .await
        .unwrap();
    insert(2, "2026-11-25T10:00:00Z")
        .execute(&mut *conn)
        .await
        .unwrap();
    assert!(
        insert(1, "2026-10-25T10:00:00Z")
            .execute(&mut *conn)
            .await
            .is_err(),
        "primary key"
    );
    let parts = sqlx::query("SELECT DISTINCT tableoid::regclass::text FROM threads.event")
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].get::<String, _>(0), "threads.event_default");
    let strategy: String = sqlx::query_scalar(
        "SELECT partstrat::text FROM pg_partitioned_table WHERE partrelid = 'threads.event'::regclass",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert_eq!(strategy, "r");
    drop(conn);
    test.close().await.unwrap();
}

#[tokio::test]
async fn one_active_lease_per_thread_and_releasing_frees_the_index() {
    let test = TestDb::new().await.unwrap();
    let mut conn = unchecked(&test).await;
    let t = insert_thread(&mut conn, 1, "queued", "").await.unwrap();
    let bucket = Uuid::now_v7();
    let cred = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.capacity_bucket (id, label, provider, sharing, created_by)
         VALUES ($1, 'pool', 'anthropic', 'pooled', $2)",
    )
    .bind(bucket)
    .bind(Uuid::now_v7())
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.pool_credential (id, bucket_id, credential_type, ciphertext, nonce, key_id, fingerprint, created_by)
         VALUES ($1, $2, 'claude_oauth_token', '\\x00', '\\x00', 'k1', 'abcd', $3)",
    )
    .bind(cred)
    .bind(bucket)
    .bind(Uuid::now_v7())
    .execute(&mut *conn)
    .await
    .unwrap();
    let lease = |fence: i64, state: &str, holder: &str| {
        sqlx::query(
            "INSERT INTO threads.pool_lease (id, state, fence, holder_kind, holder_ref, thread_id, bucket_id, credential_id)
             VALUES ($1, $2, $3, 'thread', $4, $5, $6, $7)",
        )
        .bind(Uuid::now_v7())
        .bind(state.to_owned())
        .bind(fence)
        .bind(holder.to_owned())
        .bind(t)
        .bind(bucket)
        .bind(cred)
    };
    lease(1, "active", "TH-1")
        .execute(&mut *conn)
        .await
        .unwrap();
    assert!(
        lease(2, "active", "TH-1")
            .execute(&mut *conn)
            .await
            .is_err()
    );
    lease(3, "releasing", "TH-1")
        .execute(&mut *conn)
        .await
        .unwrap();
    assert!(
        lease(1, "released", "TH-1")
            .execute(&mut *conn)
            .await
            .is_err(),
        "fences are unique"
    );
    drop(conn);
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_threads_role_reaches_only_its_own_schema_and_the_derived_grants() {
    let test = TestDb::new().await.unwrap();
    let cx = cx();
    // Own tables: fine.
    let mut tx = Tx::begin(test.db(), SCHEMA, &cx).await.unwrap();
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.thread")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(n, 0);
    tx.commit().await.unwrap();
    // Other modules' and identity's tables: permission denied.
    for table in [
        "identity.\"user\"",
        "loops.loop",
        "tasks.task",
        "notes.note",
        "jobs.singleton",
    ] {
        let there: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(table)
            .fetch_one(test.admin())
            .await
            .unwrap();
        // The core's database has no tables of our plugins.
        if !there && ["tasks.task", "notes.note"].contains(&table) {
            continue;
        }
        let mut tx = Tx::begin(test.db(), SCHEMA, &cx).await.unwrap();
        let err = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM {table} LIMIT 1"
        )))
        .fetch_optional(&mut *tx)
        .await
        .unwrap_err();
        let code = err
            .as_database_error()
            .and_then(|e| e.code().map(|c| c.to_string()));
        assert_eq!(code.as_deref(), Some("42501"), "{table}: {err}");
    }
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_th_key_sequence_is_drawn_by_the_threads_role() {
    let test = TestDb::new().await.unwrap();
    let cx = cx();
    let mut tx = Tx::begin(test.db(), SCHEMA, &cx).await.unwrap();
    let a: i64 = sqlx::query_scalar("SELECT nextval('graph.key_seq_th')")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let b: i64 = sqlx::query_scalar("SELECT nextval('graph.key_seq_th')")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!((a, b), (1, 2));
    tx.commit().await.unwrap();
    // Another module's sequence is out of reach.
    let mut tx = Tx::begin(test.db(), SCHEMA, &cx).await.unwrap();
    let err = sqlx::query("SELECT nextval('graph.key_seq_t')")
        .fetch_one(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error()
            .and_then(|e| e.code().map(|c| c.to_string()))
            .as_deref(),
        Some("42501")
    );
    test.close().await.unwrap();
}

/// PF-28: the hot-row table keeps free page space and vacuums early (reloptions migration).
#[tokio::test]
async fn thread_sets_hot_row_reloptions() {
    let test = TestDb::new().await.unwrap();
    let options: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(reloptions) FROM pg_class WHERE oid = 'threads.thread'::regclass ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(
        options.iter().any(|o| o.starts_with("fillfactor=")),
        "{options:?}"
    );
    assert!(
        options
            .iter()
            .any(|o| o.starts_with("autovacuum_vacuum_scale_factor=")),
        "{options:?}"
    );
}

/// OS4a expand step: a sandbox row written the way the previous release writes it (without the
/// column) gets `snapshots_unsupported = false`.
#[tokio::test]
async fn sandbox_snapshots_unsupported_defaults_to_false_for_n_minus_one_writers() {
    let test = TestDb::new().await.unwrap();
    let mut conn = unchecked(&test).await;
    let t = insert_thread(&mut conn, 1, "queued", "").await.unwrap();
    sqlx::query(
        "INSERT INTO threads.sandbox (id, thread_id, desired_state, state)
         VALUES ('th-1', $1, 'suspended', 'suspended_hot')",
    )
    .bind(t)
    .execute(&mut *conn)
    .await
    .unwrap();
    let flag: bool =
        sqlx::query_scalar("SELECT snapshots_unsupported FROM threads.sandbox WHERE id = 'th-1'")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
    assert!(!flag);
    let (nullable, default): (String, Option<String>) = sqlx::query_as(
        "SELECT is_nullable, column_default FROM information_schema.columns
         WHERE table_schema = 'threads' AND table_name = 'sandbox'
           AND column_name = 'snapshots_unsupported'",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert_eq!(
        (nullable.as_str(), default.as_deref()),
        ("NO", Some("false"))
    );
    drop(conn);
    test.close().await.unwrap();
}

const RUNNER_PROFILES: &str = include_str!("../../migrations/20261123150000_runner_profiles.sql");

/// The header's down path: back to the previous release's shape.
async fn down_to_n_minus_1(test: &TestDb) {
    for sql in [
        "DROP TABLE threads.project_setting",
        "DROP TABLE threads.runner_lease",
        "DROP TABLE threads.runner_profile",
        "ALTER TABLE threads.thread DROP COLUMN requested_runner",
        "ALTER TABLE threads.sandbox DROP COLUMN runner",
    ] {
        test.admin().execute(sql).await.unwrap();
    }
}

#[tokio::test]
async fn runner_profiles_migration_pins_every_sandbox_to_default_and_keeps_its_references() {
    let test = TestDb::new().await.unwrap();
    down_to_n_minus_1(&test).await;
    let mut conn = unchecked(&test).await;
    // Running, suspended and cold sandboxes, with machine, workspace and snapshot references.
    for (n, state, machine, workspace, snapshot) in [
        (1, "ready", Some("vm-1"), Some("ws-1"), None),
        (2, "suspended_hot", None, Some("ws-2"), None),
        (3, "suspended_cold", None, None, Some("snap-3")),
    ] {
        let t = insert_thread(&mut conn, n, "idle", "").await.unwrap();
        sqlx::query(
            "INSERT INTO threads.sandbox (id, thread_id, desired_state, state, machine, workspace_ref, snapshot_ref)
             VALUES ($1, $2, 'running', $3, $4, $5, $6)",
        )
        .bind(format!("th-{n}"))
        .bind(t)
        .bind(state)
        .bind(machine.map(|m| serde_json::json!({"id": m})))
        .bind(workspace)
        .bind(snapshot)
        .execute(&mut *conn)
        .await
        .unwrap();
    }
    drop(conn);
    test.admin().execute(RUNNER_PROFILES).await.unwrap();

    let rows = sqlx::query(
        "SELECT runner, machine->>'id' AS machine, workspace_ref, snapshot_ref
         FROM threads.sandbox ORDER BY id",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    #[allow(clippy::type_complexity)]
    let got: Vec<(String, Option<String>, Option<String>, Option<String>)> = rows
        .iter()
        .map(|r| {
            (
                r.get("runner"),
                r.get("machine"),
                r.get("workspace_ref"),
                r.get("snapshot_ref"),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (
                "default".into(),
                Some("vm-1".into()),
                Some("ws-1".into()),
                None
            ),
            ("default".into(), None, Some("ws-2".into()), None),
            ("default".into(), None, None, Some("snap-3".into())),
        ]
    );
    // The implicit profile exists, so threads keep starting before the first announce.
    let p = sqlx::query("SELECT implicit, enabled, backend_identity FROM threads.runner_profile WHERE name = 'default'")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert!(p.get::<bool, _>("implicit") && p.get::<bool, _>("enabled"));
    assert!(p.get::<Option<String>, _>("backend_identity").is_none());
    test.close().await.unwrap();
}

#[tokio::test]
async fn runner_profiles_migration_on_an_empty_schema_creates_no_profile() {
    let test = TestDb::new().await.unwrap();
    down_to_n_minus_1(&test).await;
    test.admin().execute(RUNNER_PROFILES).await.unwrap();
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.runner_profile")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0, "a fresh instance has no runner until one is chosen");
    // The lease and the profile name are constrained.
    assert!(
        sqlx::query("INSERT INTO threads.runner_profile (name, kind) VALUES ('Bad Name', 'k8s')")
            .execute(test.admin())
            .await
            .is_err()
    );
    test.close().await.unwrap();
}

const RUNNER_BINDING: &str = include_str!("../../migrations/20261201100000_runner_binding.sql");

/// OV4a: the migration binds a legacy-owned lease to its account name and leaves a fenced-owned
/// profile unbound (no account can be derived in SQL); the header's down path removes the table.
#[tokio::test]
async fn runner_binding_migration_binds_legacy_owners_and_leaves_fenced_ones_unbound() {
    let test = TestDb::new().await.unwrap();
    test.admin()
        .execute("DROP TABLE threads.runner_binding")
        .await
        .unwrap();
    for (profile, owner, fenced) in [
        ("a", "legacy:plane", false),
        ("b", "legacy:other-plane", true),
        ("c", "incarnation-7", true),
    ] {
        sqlx::query(
            "INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at)
             VALUES ($1, $2, 1, $3, now() + interval '1 minute', now())",
        )
        .bind(profile)
        .bind(owner)
        .bind(fenced)
        .execute(test.admin())
        .await
        .unwrap();
    }
    for _ in 0..2 {
        // Idempotent: the forward step can run again.
        sqlx::raw_sql(RUNNER_BINDING)
            .execute(test.admin())
            .await
            .unwrap();
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT profile, account FROM threads.runner_binding ORDER BY profile")
                .fetch_all(test.admin())
                .await
                .unwrap();
        assert_eq!(
            rows,
            [
                ("a".to_owned(), "plane".to_owned()),
                ("b".to_owned(), "other-plane".to_owned()),
            ],
            "the fenced incarnation `c` stays unbound"
        );
    }
    // The primary key is (profile, account).
    assert!(
        sqlx::query("INSERT INTO threads.runner_binding (profile, account) VALUES ('a', 'plane')")
            .execute(test.admin())
            .await
            .is_err()
    );
    // The down path.
    test.admin()
        .execute("DROP TABLE threads.runner_binding")
        .await
        .unwrap();
    test.close().await.unwrap();
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `threads` table, and the
/// storage options of the TOAST table where the plan names them.
#[tokio::test]
async fn threads_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str], &[&str]); 13] = [
        (
            "threads.runner_lease",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
            ],
            &[],
        ),
        (
            "threads.capacity_quota",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
            ],
            &[],
        ),
        (
            "threads.provision_step",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
            &[],
        ),
        (
            "threads.thread_member",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "threads.thread_usage",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "threads.pool_usage",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "threads.sandbox",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
            &[],
        ),
        (
            "threads.driver_command",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
            &[],
        ),
        (
            "threads.event_blob",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
            &["autovacuum_vacuum_scale_factor=0.02"],
        ),
        (
            "threads.event_receipt",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
            &[],
        ),
        (
            "threads.event_default",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
            &[],
        ),
        (
            "threads.processed_event",
            &[
                "autovacuum_analyze_scale_factor=0.1",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
            &[],
        ),
        (
            "threads.thread",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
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

const FIRST_INPUT: &str = include_str!("../../migrations/20261204184900_first_input.sql");

#[tokio::test]
async fn the_first_input_migration_keeps_loop_run_markers_and_marks_threads_with_chat_events() {
    let test = TestDb::new().await.unwrap();
    // The previous release's shape: the columns do not exist yet, so the file adds them.
    for sql in [
        "ALTER TABLE threads.thread DROP COLUMN first_input_seq",
        "ALTER TABLE threads.thread DROP COLUMN session_started",
    ] {
        test.admin().execute(sql).await.unwrap();
    }
    let mut conn = unchecked(&test).await;
    // Loop runs: one with its prompt pending, one whose session started.
    for (n, run) in [
        (1, serde_json::json!({"first_input_seq": 1, "skills": []})),
        (
            2,
            serde_json::json!({"session_started": true, "skills": []}),
        ),
    ] {
        let t = insert_thread(&mut conn, n, "idle", "").await.unwrap();
        sqlx::query(
            "UPDATE threads.thread SET kind = 'loop_run', loop_run_ref = $2, loop_run = $3, last_seq = 1
             WHERE id = $1",
        )
        .bind(t)
        .bind(format!("L-1/run-{n}"))
        .bind(run)
        .execute(&mut *conn)
        .await
        .unwrap();
    }
    // Interactive threads: with chat events and without.
    for (n, last_seq) in [(3, 4_i64), (4, 0)] {
        let t = insert_thread(&mut conn, n, "idle", "").await.unwrap();
        sqlx::query("UPDATE threads.thread SET last_seq = $2 WHERE id = $1")
            .bind(t)
            .bind(last_seq)
            .execute(&mut *conn)
            .await
            .unwrap();
    }
    drop(conn);
    // Twice: the file is idempotent.
    test.admin().execute(FIRST_INPUT).await.unwrap();
    test.admin().execute(FIRST_INPUT).await.unwrap();

    let rows: Vec<(i64, Option<i64>, bool, bool)> = sqlx::query_as(
        "SELECT number, first_input_seq, session_started, loop_run IS NOT NULL
         FROM threads.thread ORDER BY number",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            (1, Some(1), false, true),
            (2, None, true, true),
            (3, None, true, false),
            (4, None, false, false),
        ]
    );
    // The previous release still reads the keys: they are kept.
    let key: Option<i64> = sqlx::query_scalar(
        "SELECT (loop_run ->> 'first_input_seq')::bigint FROM threads.thread WHERE number = 1",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(key, Some(1));
    test.close().await.unwrap();
}

#[tokio::test]
async fn an_interactive_thread_with_chat_events_resumes_after_the_first_input_migration() {
    let fx = crate::support::Fx::new().await;
    fx.start("work").await;
    fx.exec(
        "UPDATE threads.thread SET last_seq = 3, session_started = false WHERE id = $1",
        "TH-1",
    )
    .await;
    fx.test.admin().execute(FIRST_INPUT).await.unwrap();
    let started: bool =
        sqlx::query_scalar("SELECT session_started FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(started);
    assert!(
        wrapt_threads::sandbox::binding(&fx.deps, "th-1")
            .await
            .unwrap()
            .resume
    );
}

#[tokio::test]
async fn model_controls_widen_the_checks_and_effort_rejects_a_bogus_value() {
    let test = TestDb::new().await.unwrap();
    let mut conn = unchecked(&test).await;
    // `autonomy` accepts `auto`; `effort` accepts the five levels and null; `fast` defaults off.
    let id = insert_thread(&mut conn, 2, "queued", "").await.unwrap();
    let fast: bool = sqlx::query_scalar("SELECT fast FROM threads.thread WHERE id = $1")
        .bind(id)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert!(!fast);
    for ok in ["auto", "ask", "autonomous"] {
        sqlx::query("UPDATE threads.thread SET autonomy = $2 WHERE id = $1")
            .bind(id)
            .bind(ok)
            .execute(&mut *conn)
            .await
            .unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    assert!(
        sqlx::query("UPDATE threads.thread SET autonomy = 'yolo' WHERE id = $1")
            .bind(id)
            .execute(&mut *conn)
            .await
            .is_err()
    );
    for ok in ["low", "medium", "high", "xhigh", "max"] {
        sqlx::query("UPDATE threads.thread SET effort = $2 WHERE id = $1")
            .bind(id)
            .bind(ok)
            .execute(&mut *conn)
            .await
            .unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    assert!(
        sqlx::query("UPDATE threads.thread SET effort = 'extreme' WHERE id = $1")
            .bind(id)
            .execute(&mut *conn)
            .await
            .is_err()
    );
    // `set_model` is a driver command kind.
    let kinds: String = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'driver_command_kind_check'",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert!(kinds.contains("'set_model'"), "{kinds}");
    drop(conn);
    test.close().await.unwrap();
}

#[tokio::test]
async fn an_approval_can_ask_for_a_plan() {
    let test = TestDb::new().await.unwrap();
    let mut conn = unchecked(&test).await;
    let def: String = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'approval_kind_check'",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    for kind in ["'tool'", "'question'", "'plan'"] {
        assert!(def.contains(kind), "{def}");
    }
    drop(conn);
    test.close().await.unwrap();
}

const RUNNER_JOIN: &str = include_str!("../../migrations/20261206130000_runner_join.sql");

/// OV4d2 expand step: the file runs again without error, the columns are nullable, and OV4b's
/// token insert and claim `UPDATE` (the SQL the previous release runs, frozen here) still work
/// against the new schema and leave the join columns NULL.
#[tokio::test]
async fn runner_join_migration_is_idempotent_and_n_minus_one_token_sql_still_runs() {
    let test = TestDb::new().await.unwrap();
    for _ in 0..2 {
        test.admin().execute(RUNNER_JOIN).await.unwrap();
    }
    let id = Uuid::now_v7();
    // Frozen: OV4b's `issue_token` insert.
    sqlx::query(
        "INSERT INTO threads.runner_pairing_token
            (id, token_hash, profile, adopt, created_at, created_by, expires_at)
         VALUES ($1, $2, $3, $4, now(), $5, now() + interval '1 hour')",
    )
    .bind(id)
    .bind(&[7u8; 32][..])
    .bind("edge-1")
    .bind(false)
    .bind(Uuid::now_v7())
    .execute(test.admin())
    .await
    .unwrap();
    // Frozen: OV4b's claim `UPDATE`.
    sqlx::query(
        "UPDATE threads.runner_pairing_token
         SET used_at = now(), pairing_id = $2, key_fingerprint = $3 WHERE id = $1",
    )
    .bind(id)
    .bind(Uuid::now_v7())
    .bind("SHA256:example")
    .execute(test.admin())
    .await
    .unwrap();
    let row = sqlx::query(
        "SELECT join_sealed, join_nonce, join_key_id, join_address, join_state, join_detail,
                join_changed_at
         FROM threads.runner_pairing_token WHERE id = $1",
    )
    .bind(id)
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert!(row.get::<Option<Vec<u8>>, _>("join_sealed").is_none());
    assert!(row.get::<Option<String>, _>("join_state").is_none());
    // The CHECKs hold.
    assert!(
        sqlx::query("UPDATE threads.runner_pairing_token SET join_state = 'bogus' WHERE id = $1")
            .bind(id)
            .execute(test.admin())
            .await
            .is_err()
    );
    for (nullable, column) in sqlx::query_as::<_, (String, String)>(
        "SELECT is_nullable, column_name FROM information_schema.columns
         WHERE table_schema = 'threads'
           AND ((table_name = 'cloud_server' AND column_name IN ('firewall_port', 'firewall_ref'))
             OR (table_name = 'runner_pairing_token' AND column_name LIKE 'join\\_%'))",
    )
    .fetch_all(test.admin())
    .await
    .unwrap()
    {
        assert_eq!(nullable, "YES", "{column}");
    }
    // The firewall port is a port.
    let server = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM pg_constraint WHERE conname LIKE 'cloud_server_firewall_port%'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(server, 1);
    test.close().await.unwrap();
}
