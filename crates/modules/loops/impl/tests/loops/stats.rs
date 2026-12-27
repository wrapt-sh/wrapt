//! The 7-day run stats of a loop (`LoopDetail.stats`, AG7b D2).

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Clock;

use super::support::{Fx, digest_def, member};

const DAY: i64 = 86_400;

/// A run row as the run engine leaves it, inserted as the superuser.
struct Row<'a> {
    status: &'a str,
    mode: &'a str,
    started_days_ago: Option<f64>,
    seconds: Option<i64>,
    usage: Value,
}

fn normal(status: &str, started_days_ago: f64, seconds: Option<i64>, usage: Value) -> Row<'_> {
    Row {
        status,
        mode: "normal",
        started_days_ago: Some(started_days_ago),
        seconds,
        usage,
    }
}

async fn seed(f: &Fx, loop_number: i64, rows: Vec<Row<'_>>) {
    let loop_id: Uuid = sqlx::query_scalar("SELECT id FROM loops.loop WHERE number = $1")
        .bind(loop_number)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let version_id: Uuid = sqlx::query_scalar(
        "SELECT COALESCE(current_version_id, draft_version_id) FROM loops.loop WHERE id = $1",
    )
    .bind(loop_id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    let now = f.clock.now();
    for (n, r) in rows.into_iter().enumerate() {
        sqlx::query(
            "INSERT INTO loops.run (id, loop_id, loop_version_id, number, trigger_kind, trigger_key, \
             mode, status, queued_at, started_at, finished_at, usage, project_id) \
             VALUES ($1, $2, $3, $4, 'manual', $5, $6, $7, $8, \
               $8::timestamptz - make_interval(secs => $9::float8), \
               $8::timestamptz - make_interval(secs => $9::float8) + make_interval(secs => $10::float8), $11, '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(Uuid::now_v7())
        .bind(loop_id)
        .bind(version_id)
        .bind(i64::try_from(n).unwrap() + 1)
        .bind(format!("k-{n}"))
        .bind(r.mode)
        .bind(r.status)
        .bind(now)
        .bind(r.started_days_ago.map(|d| d * DAY as f64))
        .bind(r.seconds.map(|s| s as f64))
        .bind(r.usage)
        .execute(f.test.admin())
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_loop_without_runs_has_zero_stats_and_a_null_median() {
    let f = Fx::new().await;
    f.create("Fictional digest", digest_def()).await;
    let s = f.service.get(&f.cx(member(1)), "L-1").await.unwrap().stats;
    assert_eq!((s.runs, s.finished, s.succeeded, s.tokens), (0, 0, 0, 0));
    assert_eq!(s.median_duration_ms, None);
}

#[tokio::test]
async fn stats_count_normal_runs_of_the_last_seven_days() {
    let f = Fx::new().await;
    f.create("Fictional digest", digest_def()).await;
    seed(
        &f,
        1,
        vec![
            normal(
                "succeeded",
                1.0,
                Some(10),
                json!({"input_tokens": 100, "output_tokens": 20}),
            ),
            normal("needs_review", 2.0, Some(20), json!({"input_tokens": 5})),
            normal("failed", 3.0, Some(40), json!({})),
            normal("timed_out", 4.0, Some(60), json!({"output_tokens": 7})),
            normal(
                "cancelled",
                5.0,
                Some(80),
                json!({"input_tokens": "x", "output_tokens": 1}),
            ),
            normal(
                "running",
                0.5,
                None,
                json!({"input_tokens": 1000, "output_tokens": 1}),
            ),
            // Excluded: a skipped run, a test run, a run started 8 days ago, a queued run.
            Row {
                status: "skipped",
                mode: "normal",
                started_days_ago: Some(0.2),
                seconds: Some(1),
                usage: json!({"input_tokens": 9999}),
            },
            Row {
                status: "test",
                mode: "test",
                started_days_ago: Some(0.3),
                seconds: Some(1),
                usage: json!({"input_tokens": 9999}),
            },
            normal("succeeded", 8.0, Some(5), json!({"input_tokens": 9999})),
            Row {
                status: "queued",
                mode: "normal",
                started_days_ago: None,
                seconds: None,
                usage: json!({"input_tokens": 9999}),
            },
        ],
    )
    .await;
    let s = f.service.get(&f.cx(member(1)), "L-1").await.unwrap().stats;
    assert_eq!(s.runs, 6);
    assert_eq!(s.finished, 5);
    assert_eq!(s.succeeded, 2);
    // Tokens: 120 + 5 + 0 + 7 + 1 (a non-numeric value counts as 0) + 1001.
    assert_eq!(s.tokens, 1134);
    // Finished durations 10, 20, 40, 60, 80 seconds: the odd-count median is 40 s.
    assert_eq!(s.median_duration_ms, Some(40_000));
}

#[tokio::test]
async fn the_median_of_an_even_count_is_the_mean_of_the_middle_two() {
    let f = Fx::new().await;
    f.create("Fictional digest", digest_def()).await;
    seed(
        &f,
        1,
        vec![
            normal("succeeded", 1.0, Some(10), json!({})),
            normal("failed", 1.0, Some(30), json!({})),
        ],
    )
    .await;
    let s = f.service.get(&f.cx(member(1)), "L-1").await.unwrap().stats;
    assert_eq!(s.median_duration_ms, Some(20_000));
}

#[tokio::test]
async fn the_median_is_null_when_no_run_has_finished() {
    let f = Fx::new().await;
    f.create("Fictional digest", digest_def()).await;
    seed(&f, 1, vec![normal("running", 0.1, None, json!({}))]).await;
    let s = f.service.get(&f.cx(member(1)), "L-1").await.unwrap().stats;
    assert_eq!((s.runs, s.finished), (1, 0));
    assert_eq!(s.median_duration_ms, None);
}

#[tokio::test]
async fn stats_belong_to_their_own_loop() {
    let f = Fx::new().await;
    f.create("First", digest_def()).await;
    f.create("Second", digest_def()).await;
    seed(&f, 1, vec![normal("succeeded", 1.0, Some(1), json!({}))]).await;
    let s = f.service.get(&f.cx(member(1)), "L-2").await.unwrap().stats;
    assert_eq!(s.runs, 0);
}
