//! Outcomes of an attempt (plan T6): retries, discards, snoozes, timeouts, panics.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::fixtures::{Guard, advance, plus, wenv};
use support::log;
use wrapt_jobs::JobDraft;
use wrapt_jobs::metrics::Outcome;

#[tokio::test]
async fn a_failing_job_is_retried_with_backoff_and_discarded_when_attempts_are_spent() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.fail").await;
    let worker = w.worker(&Guard::trusting());

    let r = worker.run_once().await.unwrap();
    assert_eq!((r.claimed, r.retried), (1, 1));
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("retryable", 1));
    // 5 s * 2^1 = 10 s, within +-20 %.
    assert!(
        row.run_at >= plus(w.clock(), 8) && row.run_at <= plus(w.clock(), 12),
        "{:?}",
        row.run_at
    );
    assert_eq!(row.errors.as_array().unwrap().len(), 1);
    assert_eq!(row.last_code().as_deref(), Some("failed"));
    assert_eq!(row.errors[0]["attempt"], 1);
    assert_eq!(row.errors[0]["message"], "boom");
    assert_eq!((row.lease_until, row.worker_id), (None, None));

    // Not due yet.
    assert_eq!(worker.run_once().await.unwrap().claimed, 0);
    advance(w.clock(), 13);
    assert_eq!(worker.run_once().await.unwrap().retried, 1);
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("retryable", 2));
    // 5 s * 2^2 = 20 s +-20 %.
    assert!(row.run_at >= plus(w.clock(), 16) && row.run_at <= plus(w.clock(), 24));

    advance(w.clock(), 25);
    let r = worker.run_once().await.unwrap();
    assert_eq!(r.discarded, 1);
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("discarded", 3));
    assert_eq!(row.last_code().as_deref(), Some("max_attempts"));
    assert!(row.finished_at.is_some());
    assert_eq!(row.errors.as_array().unwrap().len(), 3);
    let snap = w.jobs().metrics().snapshot();
    assert_eq!(
        snap.attempts_total[&("fx.fail".to_owned(), Outcome::Retried)],
        2
    );
    assert_eq!(
        snap.attempts_total[&("fx.fail".to_owned(), Outcome::Discarded)],
        1
    );
}

#[tokio::test]
async fn errors_keep_only_the_last_ten_entries() {
    let w = wenv().await;
    let id = w
        .enqueue(JobDraft::new("fx.fail", &json!({})).max_attempts(15))
        .await;
    let worker = w.worker(&Guard::trusting());
    for _ in 0..13 {
        assert_eq!(worker.run_once().await.unwrap().retried, 1);
        // Past any backoff (at most 6 h plus jitter).
        advance(w.clock(), 8 * 3600);
    }
    let row = w.row(id).await;
    assert_eq!(row.attempt, 13);
    let attempts: Vec<i64> = row
        .errors
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["attempt"].as_i64().unwrap())
        .collect();
    assert_eq!(attempts, (4..=13).collect::<Vec<_>>());
}

#[tokio::test]
async fn a_permanent_failure_discards_after_one_attempt() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.permanent").await;
    let r = w.worker(&Guard::trusting()).run_once().await.unwrap();
    assert_eq!(r.discarded, 1);
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("discarded", 1));
    assert_eq!(row.last_code().as_deref(), Some("permanent"));
    assert!(row.finished_at.is_some());
}

#[tokio::test]
async fn a_discarded_critical_job_counts_and_logs_at_error() {
    let w = wenv().await;
    let logs = log::capture();
    w.enqueue_kind("fx.critical").await;
    w.enqueue_kind("fx.permanent").await;
    w.worker(&Guard::trusting()).run_once().await.unwrap();
    let snap = w.jobs().metrics().snapshot();
    assert_eq!(snap.discarded_critical_total.get("fx.critical"), Some(&1));
    assert_eq!(snap.discarded_critical_total.get("fx.permanent"), None);
    let errors = logs.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].text.contains("fx.critical"));
}

#[tokio::test]
async fn a_snoozed_job_returns_to_available_at_now_plus_the_delay_without_using_the_attempt() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.snooze").await;
    let worker = w.worker(&Guard::trusting());
    let r = worker.run_once().await.unwrap();
    assert_eq!((r.claimed, r.snoozed), (1, 1));
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("available", 0));
    assert_eq!(row.run_at, plus(w.clock(), 90));
    assert_eq!(row.errors, json!([]));
    assert_eq!(worker.run_once().await.unwrap().claimed, 0);
}

#[tokio::test]
async fn an_attempt_beyond_its_timeout_is_retryable_with_code_timeout_and_its_token_fires() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.slow").await;
    let r = w.worker(&Guard::trusting()).run_once().await.unwrap();
    assert_eq!((r.claimed, r.retried), (1, 1));
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("retryable", 1));
    assert_eq!(row.last_code().as_deref(), Some("timeout"));
    // The handler's future was dropped, so it never saw its own token fire.
    assert_eq!(w.probe.dropped.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_panicking_handler_is_retryable_with_code_panic_and_the_worker_keeps_running() {
    let w = wenv().await;
    let panicked = w.enqueue_kind("fx.panic").await;
    let fine = w.enqueue_kind("fx.ok").await;
    let worker = w.worker(&Guard::trusting());
    let r = worker.run_once().await.unwrap();
    assert_eq!((r.claimed, r.retried, r.completed), (2, 1, 1));
    let row = w.row(panicked).await;
    assert_eq!(row.state, "retryable");
    assert_eq!(row.last_code().as_deref(), Some("panic"));
    assert_eq!(w.row(fine).await.state, "completed");
    // The same worker runs the next job.
    let next = w.enqueue_kind("fx.ok").await;
    assert_eq!(worker.run_once().await.unwrap().completed, 1);
    assert_eq!(w.row(next).await.state, "completed");
}

#[tokio::test]
async fn undecodable_args_discard_the_job_with_invalid_args() {
    let w = wenv().await;
    let bad = w
        .enqueue(JobDraft::new("fx.args", &json!({"n": "not a number"})))
        .await;
    let good = w.enqueue(JobDraft::new("fx.args", &json!({"n": 7}))).await;
    w.worker(&Guard::trusting()).run_once().await.unwrap();
    let row = w.row(bad).await;
    assert_eq!((row.state.as_str(), row.attempt), ("discarded", 1));
    assert_eq!(row.last_code().as_deref(), Some("invalid_args"));
    assert!(
        !row.errors[0]["message"]
            .as_str()
            .unwrap()
            .contains("not a number"),
        "{}",
        row.errors
    );
    assert_eq!(w.row(good).await.state, "completed");
}

#[tokio::test]
async fn an_outcome_that_could_not_be_recorded_is_not_counted_as_the_intended_one() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    // Recording `completed` fails for good (a non-retryable database error).
    for stmt in [
        "CREATE FUNCTION jobs.refuse_completed() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'refused'; END $$",
        "CREATE TRIGGER refuse_completed BEFORE UPDATE ON jobs.job FOR EACH ROW \
         WHEN (NEW.state = 'completed') EXECUTE FUNCTION jobs.refuse_completed()",
    ] {
        sqlx::query(stmt).execute(w.admin()).await.unwrap();
    }
    let r = w.worker(&Guard::trusting()).run_once().await.unwrap();
    assert_eq!((r.claimed, r.unrecorded), (1, 1));
    assert_eq!(
        (r.completed, r.retried, r.cancelled, r.lease_lost),
        (0, 0, 0, 0)
    );
    assert_eq!(w.row(id).await.state, "running");
    let snap = w.jobs().metrics().snapshot();
    assert!(
        !snap
            .attempts_total
            .contains_key(&("fx.ok".to_owned(), Outcome::Completed))
    );
}
