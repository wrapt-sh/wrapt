//! `execute_task` (plan D7): retries, the last attempt, permanent errors, the
//! evidence in `report`, waiting for pending cleanups, and the two phases.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::Value;
use support::{World, builder};
use uuid::Uuid;
use wrapt_privacy::{StoreBucket, TaskOutcome};
use wrapt_privacy_api::{EraseMode, Phase, RequestType};

/// An erasure request whose ledger is written: its phase-1 tasks are pending.
async fn erasure(w: &World) -> Uuid {
    let request = w.verified(RequestType::Erasure).await;
    w.privacy.write_ledger(request.id).await.unwrap();
    request.id
}

async fn alpha_world() -> (World, std::sync::Arc<support::fake::Fake>) {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    (b.build().await, alpha.holds_rows(2))
}

#[tokio::test]
async fn an_unavailable_handler_is_retried_and_the_second_attempt_completes() {
    let (w, alpha) = alpha_world().await;
    alpha.fail_erase(1);
    let id = erasure(&w).await;

    let first = w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap();
    assert_eq!(first, TaskOutcome::Retry);
    assert_eq!(w.task_status(id, "alpha").await, "pending");
    assert_eq!(w.status(id).await, "in_progress");
    let detail = w.privacy.get(&w.admin(), id).await.unwrap();
    assert!(
        detail.tasks[0]
            .error
            .as_deref()
            .unwrap()
            .starts_with("unavailable")
    );

    let second = w.privacy.execute_task(id, "alpha", 2, 8).await.unwrap();
    assert_eq!(second, TaskOutcome::Done);
    assert_eq!(w.task_status(id, "alpha").await, "done");
    assert_eq!(w.status(id).await, "completed");
    let detail = w.privacy.get(&w.admin(), id).await.unwrap();
    assert_eq!(detail.tasks[0].attempts, 2);
    assert_eq!(detail.tasks[0].error, None);
    assert_eq!(
        w.privacy.metrics().snapshot().handler_failures.get("alpha"),
        Some(&1)
    );
}

#[tokio::test]
async fn the_last_failed_attempt_fails_the_task_and_the_request() {
    let (w, alpha) = alpha_world().await;
    alpha.fail_erase(100);
    let id = erasure(&w).await;
    let outcome = w.privacy.execute_task(id, "alpha", 8, 8).await.unwrap();
    assert_eq!(outcome, TaskOutcome::Failed);
    assert_eq!(w.task_status(id, "alpha").await, "failed");
    assert_eq!(w.status(id).await, "failed");
}

#[tokio::test]
async fn a_database_error_on_the_last_attempt_fails_the_task_and_the_request() {
    let (w, _alpha) = alpha_world().await;
    let id = erasure(&w).await;
    // Completing the task cannot be stored: an error, not a handler outcome.
    sqlx::query(
        "CREATE FUNCTION privacy.refuse_done() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN IF NEW.status = 'done' THEN RAISE EXCEPTION 'refused'; END IF; RETURN NEW; END $$",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse_done BEFORE UPDATE ON privacy.request_task \
         FOR EACH ROW EXECUTE FUNCTION privacy.refuse_done()",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    assert!(w.privacy.execute_task(id, "alpha", 1, 8).await.is_err());
    assert_eq!(w.status(id).await, "in_progress", "more attempts remain");
    assert!(w.privacy.execute_task(id, "alpha", 8, 8).await.is_err());
    assert_eq!(w.task_status(id, "alpha").await, "failed");
    assert_eq!(
        w.status(id).await,
        "failed",
        "the request is not left in progress"
    );
}

#[tokio::test]
async fn through_the_workers_eight_failed_attempts_discard_the_job_and_fail_the_request() {
    let (w, alpha) = alpha_world().await;
    alpha.fail_erase(100);
    let id = erasure(&w).await;
    let report = w.drain().await;
    assert_eq!(report.discarded, 1, "{report:?}");
    assert_eq!(alpha.erase_calls(), 8);
    assert_eq!(w.task_status(id, "alpha").await, "failed");
    assert_eq!(w.status(id).await, "failed");
}

#[tokio::test]
async fn an_invalid_error_fails_at_once() {
    let (w, alpha) = alpha_world().await;
    alpha.invalid_erase();
    let id = erasure(&w).await;
    let outcome = w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap();
    assert_eq!(outcome, TaskOutcome::Failed);
    assert_eq!(w.task_status(id, "alpha").await, "failed");
    assert_eq!(w.status(id).await, "failed");
    let detail = w.privacy.get(&w.admin(), id).await.unwrap();
    assert!(
        detail.tasks[0]
            .error
            .as_deref()
            .unwrap()
            .starts_with("invalid")
    );
    assert_eq!(alpha.erase_calls(), 1);
}

#[tokio::test]
async fn a_failing_find_is_retried_too() {
    let (w, alpha) = alpha_world().await;
    alpha.fail_find(1);
    let id = erasure(&w).await;
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap(),
        TaskOutcome::Retry
    );
    assert_eq!(
        alpha.erase_calls(),
        0,
        "nothing is erased before the first find is committed"
    );
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 2, 8).await.unwrap(),
        TaskOutcome::Done
    );
}

#[tokio::test]
async fn before_survives_a_crash_after_the_handler_committed() {
    let (w, alpha) = alpha_world().await;
    alpha.crash_after_commit();
    let id = erasure(&w).await;

    // Attempt 1: find (2 rows) is committed, the handler erases and then the connection drops.
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap(),
        TaskOutcome::Retry
    );
    assert!(alpha.committed());
    // Attempt 2: a re-run finds nothing left; `find` is not run again for `before`.
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 2, 8).await.unwrap(),
        TaskOutcome::Done
    );
    let report = w.task_report(id, "alpha").await;
    assert_eq!(
        report["before"][0]["count"], 2,
        "the first find is kept: {report}"
    );
    assert_eq!(report["after"][0]["count"], 0, "{report}");
    assert_eq!(report["attempts"], 2);
    assert_eq!(alpha.find_calls(), 2, "one for before, one for after");
}

#[tokio::test]
async fn erase_counts_accumulate_across_runs_but_retained_lines_are_not_added_up() {
    let (w, alpha) = alpha_world().await;
    alpha.pending_runs(1, None);
    let id = erasure(&w).await;
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap(),
        TaskOutcome::Waiting
    );
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap(),
        TaskOutcome::Done
    );
    let report = w.task_report(id, "alpha").await;
    let entries = report["erase"]["entries"].as_array().unwrap();
    let deleted = entries
        .iter()
        .find(|e| e["action"]["kind"] == "deleted")
        .unwrap();
    assert_eq!(deleted["count"], 2);
    let retained = entries
        .iter()
        .find(|e| e["action"]["kind"] == "retained")
        .unwrap();
    assert_eq!(
        retained["count"], 2,
        "a re-run replaces a retained line: {report}"
    );
    assert_eq!(report["erase"]["pending"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn a_pending_cleanup_waits_without_using_an_attempt_and_completes_when_it_clears() {
    let (w, alpha) = alpha_world().await;
    let until = wrapt_core::time::Timestamp::from_jiff(
        w.now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_hours(1))
            .unwrap(),
    );
    alpha.pending_runs(2, Some(until));
    let id = erasure(&w).await;

    for _ in 0..2 {
        assert_eq!(
            w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap(),
            TaskOutcome::Waiting
        );
        assert_eq!(w.task_status(id, "alpha").await, "waiting");
        assert_eq!(w.status(id).await, "in_progress");
    }
    let report = w.task_report(id, "alpha").await;
    assert_eq!(report["erase"]["pending"][0]["count"], 3);
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap(),
        TaskOutcome::Done
    );
    assert_eq!(w.status(id).await, "completed");
    let detail = w.privacy.get(&w.admin(), id).await.unwrap();
    assert_eq!(detail.tasks[0].attempts, 1, "waiting runs use no attempt");
    assert_eq!(alpha.erase_calls(), 3);
}

#[tokio::test]
async fn the_workers_snooze_a_waiting_task_and_finish_it_when_the_cleanup_clears() {
    let (w, alpha) = alpha_world().await;
    let until = wrapt_core::time::Timestamp::from_jiff(
        w.now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_hours(1))
            .unwrap(),
    );
    alpha.pending_runs(2, Some(until));
    let id = erasure(&w).await;
    let report = w.drain().await;
    assert_eq!(report.snoozed, 2, "{report:?}");
    assert_eq!(w.status(id).await, "completed");
    assert_eq!(w.privacy.metrics().snapshot().handler_failures.len(), 0);
}

#[tokio::test]
async fn a_cleanup_still_pending_after_its_deadline_fails_the_task() {
    let (w, alpha) = alpha_world().await;
    let until = wrapt_core::time::Timestamp::from_jiff(
        w.now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_mins(10))
            .unwrap(),
    );
    alpha.pending_runs(100, Some(until));
    let id = erasure(&w).await;
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap(),
        TaskOutcome::Waiting
    );
    w.advance_secs(11 * 60);
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap(),
        TaskOutcome::Failed
    );
    assert_eq!(w.task_status(id, "alpha").await, "failed");
    assert_eq!(w.status(id).await, "failed");
    let detail = w.privacy.get(&w.admin(), id).await.unwrap();
    assert!(
        detail.tasks[0]
            .error
            .as_deref()
            .unwrap()
            .contains("pending")
    );
}

/// A handler that restarts its window on every attempt (threads reports a leased seat as
/// `now + 30 days` each time) must not extend the deadline: the first pending deadline holds
/// across retries (review A3-2; ADR-0019 bounds the wait to 30 days).
#[tokio::test]
async fn seat_wait_deadline_is_not_reset_by_a_retry_that_reports_a_fresh_window() {
    let (w, alpha) = alpha_world().await;
    let window = jiff::SignedDuration::from_hours(24 * 30);
    alpha.pending_rolling(100, window);
    let id = erasure(&w).await;
    let started = w.now();
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap(),
        TaskOutcome::Waiting
    );
    let first = w.task_report(id, "alpha").await["erase"]["pending"][0]["until"].clone();
    assert!(!first.is_null(), "the handler reported a deadline");

    w.advance_days(15);
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap(),
        TaskOutcome::Waiting
    );
    let second = w.task_report(id, "alpha").await["erase"]["pending"][0]["until"].clone();
    assert_eq!(second, first, "a retry moved the deadline");

    w.advance_days(16);
    assert!(w.now().as_jiff() > started.as_jiff() + window);
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap(),
        TaskOutcome::Failed,
        "day 31: the original 30-day deadline has passed"
    );
    assert_eq!(w.task_status(id, "alpha").await, "failed");
    let detail = w.privacy.get(&w.admin(), id).await.unwrap();
    assert!(
        detail.tasks[0]
            .error
            .as_deref()
            .unwrap()
            .contains("pending cleanup was not confirmed before its deadline")
    );
}

#[tokio::test]
async fn phase_two_starts_only_after_every_phase_one_task_is_done() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, beta) = b.module("beta", Phase::Source);
    let (b, gamma) = b.module("gamma", Phase::Derived);
    let w = b.build().await;
    let (alpha, beta, gamma) = (alpha.holds_rows(1), beta.holds_rows(1), gamma.holds_rows(1));
    let id = erasure(&w).await;
    let keys = || w.unique_keys("privacy.handle_request");

    assert_eq!(
        keys().await,
        vec![
            format!("privacy.task:{id}:alpha:0"),
            format!("privacy.task:{id}:beta:0")
        ]
    );
    w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap();
    assert_eq!(
        keys().await.len(),
        2,
        "beta is still running: no phase-2 job yet"
    );
    assert_eq!(w.task_status(id, "gamma").await, "pending");
    w.privacy.execute_task(id, "beta", 1, 8).await.unwrap();
    assert_eq!(
        keys().await,
        vec![
            format!("privacy.task:{id}:alpha:0"),
            format!("privacy.task:{id}:beta:0"),
            format!("privacy.task:{id}:gamma:0"),
        ]
    );
    assert_eq!(gamma.erase_calls(), 0);
    assert_eq!(w.status(id).await, "in_progress");
    w.privacy.execute_task(id, "gamma", 1, 8).await.unwrap();
    assert_eq!(w.status(id).await, "completed");
    let _ = (alpha, beta);
}

#[tokio::test]
async fn a_failed_phase_one_task_keeps_phase_two_waiting() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, gamma) = b.module("gamma", Phase::Derived);
    let w = b.build().await;
    alpha.invalid_erase();
    let id = erasure(&w).await;
    w.drain().await;
    assert_eq!(w.task_status(id, "alpha").await, "failed");
    assert_eq!(w.task_status(id, "gamma").await, "pending");
    assert_eq!(gamma.erase_calls(), 0);
    assert_eq!(w.status(id).await, "failed");
}

#[tokio::test]
async fn running_a_finished_task_again_does_nothing() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, beta) = b.module("beta", Phase::Source);
    let w = b.build().await;
    let id = erasure(&w).await;
    w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap();
    assert_eq!(
        w.privacy.execute_task(id, "alpha", 1, 8).await.unwrap(),
        TaskOutcome::Skipped
    );
    assert_eq!(alpha.erase_calls(), 1);
    assert_eq!(beta.erase_calls(), 0);
    // A task of a request that is gone, or a module without a task, is skipped as well.
    assert_eq!(
        w.privacy
            .execute_task(Uuid::now_v7(), "alpha", 1, 8)
            .await
            .unwrap(),
        TaskOutcome::Skipped
    );
    assert_eq!(
        w.privacy.execute_task(id, "nobody", 1, 8).await.unwrap(),
        TaskOutcome::Skipped
    );
}

#[tokio::test]
async fn a_rejected_or_closed_request_runs_no_task() {
    let (w, alpha) = alpha_world().await;
    let request = w.verified(RequestType::Access).await;
    sqlx::query("UPDATE privacy.request SET status = 'closed' WHERE id = $1")
        .bind(request.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    assert_eq!(
        w.privacy
            .execute_task(request.id, "alpha", 1, 8)
            .await
            .unwrap(),
        TaskOutcome::Skipped
    );
    assert_eq!(alpha.find_calls(), 0);
}

#[tokio::test]
async fn the_task_sees_the_request_the_mode_and_the_legal_hold_snapshot() {
    let (w, alpha) = alpha_world().await;
    let (entity_id, entity_ref) = w.entity().await;
    w.privacy
        .place_hold(&w.admin(), &entity_ref.to_string(), "Fictional dispute")
        .await
        .unwrap();
    let id = erasure(&w).await;
    w.drain().await;
    assert_eq!(alpha.seen_requests(), vec![Some(id)]);
    assert_eq!(alpha.erase_modes(), vec![EraseMode::Delete]);
    let holds = alpha.erase_holds();
    assert_eq!(holds.len(), 1);
    assert!(holds[0].is_held(entity_id));
}

#[tokio::test]
async fn an_access_task_writes_its_part_to_the_store_and_records_counts() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    alpha.exports_plain(3);
    let request = w.verified(RequestType::Access).await;
    assert_eq!(
        w.privacy
            .execute_task(request.id, "alpha", 1, 8)
            .await
            .unwrap(),
        TaskOutcome::Done
    );
    let key = format!("exports/{}/alpha.json", request.id);
    let bundle: Value =
        serde_json::from_slice(&w.store.bytes(StoreBucket::Exports, &key).unwrap()).unwrap();
    assert_eq!(bundle["module"], "alpha");
    assert_eq!(bundle["sections"][0]["rows"].as_array().unwrap().len(), 3);
    let report = w.task_report(request.id, "alpha").await;
    assert_eq!(report["export"]["rows"], 3);
    assert_eq!(report["export"]["sections"], 1);
    assert_eq!(alpha.erase_calls(), 0, "an access request never erases");
}

#[tokio::test]
async fn a_failing_export_write_is_retried() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    alpha.exports_plain(1);
    let request = w.verified(RequestType::Access).await;
    w.store.set_fail_puts(true);
    assert_eq!(
        w.privacy
            .execute_task(request.id, "alpha", 1, 8)
            .await
            .unwrap(),
        TaskOutcome::Retry
    );
    w.store.set_fail_puts(false);
    assert_eq!(
        w.privacy
            .execute_task(request.id, "alpha", 2, 8)
            .await
            .unwrap(),
        TaskOutcome::Done
    );
}
