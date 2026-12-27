//! Structural plan tests for the database audit indexes (2026-12-01). Each test plans the audited
//! query on the empty migrated schema with sequential scans off and asserts the new index is
//! used by name. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_testkit::TestDb;
use wrapt_testkit::explain::{assert_plan_uses_index, explain};

/// Plan of `sql` with sequential scans (and bitmap scans) off, inside a transaction.
async fn plan(sql: &str) -> String {
    let test = TestDb::new().await.unwrap();
    let mut tx = test.admin().begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    explain(&mut tx, sql).await
}

#[tokio::test]
async fn f1_rank_neighbour_lookup_uses_the_live_status_rank_index() {
    let p = plan("SELECT rank FROM tasks.task WHERE status = 'todo' AND deleted_at IS NULL AND archived_at IS NULL AND id <> '00000000-0000-0000-0000-000000000001' ORDER BY rank LIMIT 1").await;
    assert_plan_uses_index(&p, "task_live_status_rank_idx");
}

#[tokio::test]
async fn f2_agent_create_limit_uses_the_agent_ref_index() {
    let p = plan("SELECT count(*) FROM tasks.task WHERE created_via->'agent'->>'ref' = 'a' AND created_at > now() - INTERVAL '60 seconds'").await;
    assert_plan_uses_index(&p, "task_agent_ref_created_idx");
}

#[tokio::test]
async fn f3_relation_lookup_by_from_id_uses_an_index_leading_with_from_id() {
    let p =
        plan("SELECT * FROM tasks.relation WHERE from_id = '00000000-0000-0000-0000-000000000001'")
            .await;
    assert_plan_uses_index(&p, "relation_from_kind_idx");
}

// ---- P9: the duplicate scan and the projection join (plan db-hot-paths) ----

use uuid::Uuid;
use wrapt_tasks::DUPLICATE_SCAN_SQL;

const USER: Uuid = Uuid::from_u128(0x0000_0000_0000_7000_8000_0000_0000_0001);
const PROJECT: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_de01);

/// The text before the change, kept as the oracle: a function call the trigram index cannot serve.
const OLD_DUPLICATE_SCAN_SQL: &str = "SELECT id FROM tasks.task WHERE id<>$1 AND status IN ('backlog','todo','in_progress','in_review') AND archived_at IS NULL AND deleted_at IS NULL AND visibility='org' AND data_class IS NULL AND public.similarity(title,$2)>=0.3 ORDER BY public.similarity(title,$2) DESC,id LIMIT 3";

async fn seed_task(
    conn: &mut sqlx::PgConnection,
    number: i64,
    title: &str,
    suggestion: Option<serde_json::Value>,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tasks.task (id,number,created_by,updated_by,created_via,updated_via,type_key,title,rank,origin_channel,platform_project_id,status,suggestion) VALUES ($1,$2,$3,$3,'{}','{}','dev',$4,$5,'api',$6,'todo',$7)")
        .bind(id)
        .bind(number)
        .bind(USER)
        .bind(title)
        .bind(format!("r{number:04}"))
        .bind(PROJECT)
        .bind(suggestion)
        .execute(conn)
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn p9_duplicate_scan_uses_the_trigram_index() {
    let test = TestDb::new().await.unwrap();
    let mut tx = test.admin().begin().await.unwrap();
    // A realistic spread of titles, so the planner's choice reflects selectivity (the empty schema
    // favours any index with a status condition).
    sqlx::query("INSERT INTO tasks.task (id,number,created_by,updated_by,created_via,updated_via,type_key,title,rank,origin_channel,platform_project_id,status) SELECT gen_random_uuid(), n, $1, $1, '{}', '{}', 'dev', md5(n::text) || ' ' || md5((n * 7)::text), 'r' || lpad(n::text, 6, '0'), 'api', $2, 'todo' FROM generate_series(1, 30000) AS n")
        .bind(USER)
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("ANALYZE tasks.task")
        .execute(&mut *tx)
        .await
        .unwrap();
    // The GIN index is bitmap-only, so bitmap scans stay on for this one query.
    sqlx::raw_sql("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT set_config('pg_trgm.similarity_threshold','0.3',true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let p = wrapt_testkit::explain::explain_with(&mut tx, DUPLICATE_SCAN_SQL, |q| {
        q.bind(Uuid::now_v7()).bind("Fictional login page")
    })
    .await;
    assert_plan_uses_index(&p, "task_title_trgm");
}

/// The projection's hint join reduced to what it joins (`repo.rs` `projection`), with the real ON text.
fn hint_join_query() -> String {
    format!(
        "SELECT d.id FROM tasks.task t, jsonb_array_elements(COALESCE(t.suggestion->'duplicates','[]'::jsonb)) WITH ORDINALITY AS hints(hint,position) JOIN tasks.task d ON {}",
        wrapt_tasks::DUPLICATE_HINT_JOIN_ON
    )
}

#[tokio::test]
async fn p9_projection_join_uses_the_task_primary_key() {
    let test = TestDb::new().await.unwrap();
    let mut tx = test.admin().begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off; SET LOCAL enable_hashjoin = off; SET LOCAL enable_mergejoin = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let p = explain(&mut tx, &hint_join_query()).await;
    assert_plan_uses_index(&p, "task_pkey");
    // A lookup by key, not a full index walk joined by hash: the primary key takes a condition on id.
    assert!(
        p.contains("Index Cond: (id = "),
        "the join must probe task_pkey by id, plan was:\n{p}"
    );
}

async fn scan(conn: &mut sqlx::PgConnection, sql: &str, id: Uuid, title: &str) -> Vec<Uuid> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(id)
        .bind(title)
        .fetch_all(conn)
        .await
        .unwrap()
}

#[tokio::test]
async fn p9_new_scan_returns_the_old_ids_in_the_old_order() {
    let test = TestDb::new().await.unwrap();
    let mut tx = test.admin().begin().await.unwrap();
    sqlx::query("SELECT set_config('pg_trgm.similarity_threshold','0.3',true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let titles = [
        "Fix login page redirect",
        "Fix login page redirect",
        "FIX LOGIN PAGE REDIRECT",
        "Fix login page redirects",
        "Fix the login page",
        "Login redirect",
        "Update billing export",
        "Fix",
        "Fixture",
        "Weekly digest email",
        "Fix login",
        "login page",
    ];
    for (n, t) in titles.iter().enumerate() {
        seed_task(&mut tx, i64::try_from(n).unwrap() + 1, t, None).await;
    }
    // Probe titles around the 0.3 boundary as well as clear matches and misses.
    for probe in [
        "Fix login page redirect",
        "fix login page",
        "Fix login",
        "login",
        "Billing",
        "Fixtur",
        "Weekly email",
        "zzz",
    ] {
        let old = scan(&mut tx, OLD_DUPLICATE_SCAN_SQL, Uuid::nil(), probe).await;
        let new = scan(&mut tx, DUPLICATE_SCAN_SQL, Uuid::nil(), probe).await;
        assert_eq!(old, new, "probe {probe:?}");
    }
    // At least one probe really matches, so the equality is not vacuous.
    assert!(
        !scan(
            &mut tx,
            DUPLICATE_SCAN_SQL,
            Uuid::nil(),
            "Fix login page redirect"
        )
        .await
        .is_empty()
    );
}

#[tokio::test]
async fn p9_a_malformed_duplicate_hint_matches_nothing_and_does_not_error() {
    let test = TestDb::new().await.unwrap();
    let mut tx = test.admin().begin().await.unwrap();
    let good = seed_task(&mut tx, 1, "Fictional target", None).await;
    let hints = serde_json::json!({"v":1,"duplicates":["not-a-uuid", 7, null, good.to_string(), "ZZZZZZZZ-0000-0000-0000-000000000000"]});
    let holder = seed_task(&mut tx, 2, "Fictional holder", Some(hints)).await;
    let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "{} WHERE t.id = $1",
        hint_join_query()
    )))
    .bind(holder)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(ids, vec![good]);
}
