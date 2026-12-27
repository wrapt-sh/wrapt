//! The jobs privacy functions (SV7 G4): finished matching jobs and runs are deleted;
//! pending jobs and waiting runs are redacted string by string with ids and structure intact.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use wrapt_core::privacy::DoneKind;
use wrapt_jobs::privacy;
use wrapt_testkit::{TestDb, manual_clock, system_ctx};

const EMAIL: &str = "rowan.vale@wrapt.example";

fn redact_text(s: &str) -> Option<String> {
    s.contains(EMAIL).then(|| s.replace(EMAIL, "[erased]"))
}

fn redact_json(v: &mut Value) -> bool {
    match v {
        Value::String(s) => redact_text(s).is_some_and(|n| {
            *s = n;
            true
        }),
        Value::Array(a) => a.iter_mut().fold(false, |c, x| redact_json(x) | c),
        Value::Object(o) => o.values_mut().fold(false, |c, x| redact_json(x) | c),
        _ => false,
    }
}

async fn job(pool: &PgPool, state: &str, args: Value, errors: Value) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO jobs.queue (name, max_concurrency, updated_at) VALUES ('default', 4, now())
         ON CONFLICT DO NOTHING",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, run_at, actor, correlation_id, errors,
             created_at, updated_at, finished_at)
         VALUES ($1, 'default', 'fx.kind', $2, $3, now(), '{}', $1, $4, now(), now(),
             CASE WHEN $3 IN ('completed', 'discarded', 'cancelled') THEN now() END)",
    )
    .bind(id)
    .bind(args)
    .bind(state)
    .bind(errors)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn run(pool: &PgPool, state: &str, data: Value) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO jobs.workflow_run (id, kind, version, subject_ref, state, step, seq, data, actor,
             correlation_id, started_at, updated_at, finished_at)
         VALUES ($1, 'fx.flow', 1, 'T-1', $2, 'start', 1, $3, '{}', $1, now(), now(),
             CASE WHEN $2 IN ('completed', 'failed', 'cancelled') THEN now() END)",
    )
    .bind(id)
    .bind(state)
    .bind(data)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO jobs.workflow_signal (id, run_id, name, payload, actor, received_at)
         VALUES ($1, $2, 'approve', $3, '{}', now())",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(json!({"note": format!("from {EMAIL}")}))
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn exists(pool: &PgPool, id: Uuid) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.job WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
        == 1
}

#[tokio::test]
async fn finished_rows_are_deleted_and_live_ones_redacted_with_ids_intact() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let cx = system_ctx(manual_clock());
    let patterns = vec![format!("%{EMAIL}%")];

    let done_job = job(pool, "completed", json!({"to": EMAIL}), json!([])).await;
    let failed_job = job(
        pool,
        "discarded",
        json!({"x": 1}),
        json!([{"message": format!("bad {EMAIL}")}]),
    )
    .await;
    let pending = job(
        pool,
        "available",
        json!({"to": EMAIL, "keep": 7, "list": ["a", format!("cc {EMAIL}")]}),
        json!([{"message": format!("boom {EMAIL}")}]),
    )
    .await;
    let unrelated = job(
        pool,
        "completed",
        json!({"to": "other@wrapt.example"}),
        json!([]),
    )
    .await;
    let finished_run = run(pool, "completed", json!({"who": "x"})).await;
    let waiting_run = run(pool, "waiting", json!({"who": EMAIL, "n": 2})).await;

    let found = privacy::find(test.db(), &cx, &patterns).await.unwrap();
    assert!(found.iter().any(|f| f.store == "jobs.job" && f.count == 3));
    assert!(
        found
            .iter()
            .any(|f| f.store == "jobs.workflow_signal" && f.count == 2)
    );

    let done = privacy::erase(test.db(), &cx, &patterns, &redact_text, &redact_json)
        .await
        .unwrap();
    let n = |store: &str, kind| {
        done.iter()
            .filter(|d| d.store == store && d.kind == kind)
            .map(|d| d.count)
            .sum::<u64>()
    };
    assert_eq!(n("jobs.job", DoneKind::Deleted), 2);
    assert_eq!(n("jobs.job", DoneKind::Redacted), 1);
    assert_eq!(n("jobs.workflow_run", DoneKind::Deleted), 1);
    assert_eq!(n("jobs.workflow_run", DoneKind::Redacted), 1);
    assert_eq!(n("jobs.workflow_signal", DoneKind::Deleted), 1);
    assert_eq!(n("jobs.workflow_signal", DoneKind::Redacted), 1);

    assert!(!exists(pool, done_job).await && !exists(pool, failed_job).await);
    assert!(exists(pool, unrelated).await);

    // The pending job keeps its id, state, attempt and structure, so it still runs.
    let (state, attempt, args, errors): (String, i64, Value, Value) =
        sqlx::query_as("SELECT state, attempt, args, errors FROM jobs.job WHERE id = $1")
            .bind(pending)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!((state.as_str(), attempt), ("available", 0));
    assert_eq!(
        args,
        json!({"to": "[erased]", "keep": 7, "list": ["a", "cc [erased]"]})
    );
    assert_eq!(errors, json!([{"message": "boom [erased]"}]));

    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs.workflow_run WHERE id = $1")
        .bind(finished_run)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);
    let (state, data): (String, Value) =
        sqlx::query_as("SELECT state, data FROM jobs.workflow_run WHERE id = $1")
            .bind(waiting_run)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(state, "waiting");
    assert_eq!(data, json!({"who": "[erased]", "n": 2}));
    let payload: Value =
        sqlx::query_scalar("SELECT payload FROM jobs.workflow_signal WHERE run_id = $1")
            .bind(waiting_run)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(payload, json!({"note": "from [erased]"}));

    let again = privacy::erase(test.db(), &cx, &patterns, &redact_text, &redact_json)
        .await
        .unwrap();
    assert_eq!(again.iter().map(|d| d.count).sum::<u64>(), 0);
}
