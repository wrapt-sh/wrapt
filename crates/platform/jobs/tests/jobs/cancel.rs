//! Leases, heartbeats, self-fencing and cancellation (plan T7).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::json;
use sqlx::{Connection, query};
use support::fixtures::{Guard, WEnv, fast, wenv};
use wrapt_core::time::Clock;
use wrapt_jobs::CancelReason;
use wrapt_jobs::JobDraft;
use wrapt_jobs::WorkerConfig;
use wrapt_jobs::metrics::Outcome;

/// Runs one round of a fast worker in the background.
fn spawn_round(
    w: &WEnv,
) -> tokio::task::JoinHandle<Result<wrapt_jobs::RunReport, wrapt_jobs::JobsError>> {
    let worker = w.worker(&Guard::trusting());
    tokio::spawn(async move { worker.run_once().await })
}

async fn started(w: &WEnv, n: usize) {
    w.started(n).await;
}

#[tokio::test]
async fn heartbeats_extend_the_lease_while_a_job_runs_longer_than_it() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.hold").await;
    let round = spawn_round(&w);
    started(&w, 1).await;
    let first = w.row(id).await.lease_until.unwrap();
    assert_eq!(
        first,
        support::fixtures::plus(w.clock(), 0)
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_millis(300))
            .map(wrapt_core::time::Timestamp::from_jiff)
            .unwrap()
    );
    // The clock moves on; the next heartbeat (about every 100 ms of real time, however late on a
    // loaded machine) pushes the lease to now + 300 ms. Advance once, then wait for it to land.
    w.clock().advance(jiff::SignedDuration::from_millis(60));
    let extended = first
        .as_jiff()
        .checked_add(jiff::SignedDuration::from_millis(60))
        .map(wrapt_core::time::Timestamp::from_jiff)
        .unwrap();
    w.wait_for(30, || async {
        w.row(id).await.lease_until == Some(extended)
    })
    .await;
    let row = w.row(id).await;
    assert_eq!(row.state, "running");
    assert!(row.lease_until.unwrap() > w.clock().now());
    assert_eq!(w.probe.dropped.load(Ordering::SeqCst), 0);
    w.probe.release.notify_waiters();
    let report = round.await.unwrap().unwrap();
    assert_eq!(report.completed, 1);
    assert_eq!(w.row(id).await.state, "completed");
}

#[tokio::test]
async fn when_the_lease_is_taken_away_the_handler_is_dropped_and_nothing_is_written() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.hold").await;
    let round = spawn_round(&w);
    started(&w, 1).await;
    query("UPDATE jobs.job SET worker_id = 'someone-else' WHERE id = $1")
        .bind(id.as_uuid())
        .execute(w.admin())
        .await
        .unwrap();
    let report = round.await.unwrap().unwrap();
    assert_eq!(report.lease_lost, 1);
    assert_eq!(w.probe.dropped.load(Ordering::SeqCst), 1);
    let row = w.row(id).await;
    assert_eq!(row.state, "running");
    assert_eq!(row.worker_id.as_deref(), Some("someone-else"));
    assert_eq!(row.attempt, 1);
    assert_eq!(row.errors, json!([]));
    let snap = w.jobs().metrics().snapshot();
    assert_eq!(
        snap.attempts_total[&("fx.hold".to_owned(), Outcome::LeaseLost)],
        1
    );
}

/// Locks the job row from another connection, so heartbeats (and the relinquish) block.
async fn lock_row(w: &WEnv, id: wrapt_jobs::JobId) -> sqlx::PgConnection {
    let mut conn = w.env.test.connect_admin().await.unwrap();
    query("BEGIN").execute(&mut conn).await.unwrap();
    query("SELECT id FROM jobs.job WHERE id = $1 FOR UPDATE")
        .bind(id.as_uuid())
        .execute(&mut conn)
        .await
        .unwrap();
    conn
}

async fn self_fence(w: &WEnv, id: wrapt_jobs::JobId) -> wrapt_jobs::RunReport {
    // A long lease: the single relinquish attempt after fencing waits up to the lease (at least
    // one second) for the row lock, and the fencing itself is driven by the manual clock.
    let worker = w.worker_with(
        &Guard::trusting(),
        WorkerConfig {
            lease: Duration::from_secs(6),
            ..fast()
        },
    );
    let round = tokio::spawn(async move { worker.run_once().await });
    started(w, 1).await;
    // Heartbeats from now on block on the row lock, so none can extend the lease.
    let mut lock = lock_row(w, id).await;
    // The lease ends 6 s after the claim; self-fencing is due at lease_until - lease/3 = 4 s.
    w.clock().advance(jiff::SignedDuration::from_secs(5));
    w.dropped(1).await;
    // Connectivity is back before any reaper ran: the relinquish succeeds.
    query("COMMIT").execute(&mut lock).await.unwrap();
    lock.close().await.unwrap();
    round.await.unwrap().unwrap()
}

/// One failed heartbeat is retried after a short delay, not a full third of the lease later
/// (which is when the fence is due, so a single failure used to fence the job).
#[tokio::test]
async fn a_failed_heartbeat_is_retried_soon() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.hold").await;
    // Lease 9 s: heartbeats every 3 s. A 200 ms statement timeout turns a blocked heartbeat into
    // an error.
    let worker = w.worker_on(
        w.env.db.with_statement_timeout(Duration::from_millis(200)),
        &Guard::trusting(),
        WorkerConfig {
            lease: Duration::from_secs(9),
            ..fast()
        },
    );
    let round = tokio::spawn(async move { worker.run_once().await });
    started(&w, 1).await;
    let first = w.row(id).await.lease_until.unwrap();
    let mut lock = lock_row(&w, id).await;
    // Any heartbeat that lands from now on writes a different lease end.
    w.clock().advance(jiff::SignedDuration::from_secs(1));
    // The first heartbeat (3 s after the claim) blocks and fails at 3.2 s.
    tokio::time::sleep(Duration::from_millis(3_600)).await;
    query("COMMIT").execute(&mut lock).await.unwrap();
    lock.close().await.unwrap();
    // The retry lands within a second; without it the next heartbeat is due 3 s after the first.
    let started_at = std::time::Instant::now();
    loop {
        if w.row(id).await.lease_until.unwrap() != first {
            break;
        }
        assert!(
            started_at.elapsed() < Duration::from_millis(1_500),
            "no heartbeat retry after a failed one"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    w.probe.release.notify_waiters();
    let report = round.await.unwrap().unwrap();
    assert_eq!(report.completed, 1);
}

#[tokio::test]
async fn self_fencing_drops_the_handler_and_relinquishes_the_job_as_retryable() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.hold").await;
    let report = self_fence(&w, id).await;
    assert_eq!(report.lease_lost, 1);
    let row = w.row(id).await;
    // Never cancelled or completed by the fenced worker.
    assert_eq!(row.state, "retryable");
    assert_eq!(row.attempt, 1);
    assert_eq!(row.last_code().as_deref(), Some("lease_lost"));
    assert_eq!(row.run_at, w.clock().now());
    assert_eq!((row.lease_until, row.worker_id), (None, None));
    assert!(row.finished_at.is_none());
}

#[tokio::test]
async fn self_fencing_with_the_attempts_spent_discards_the_job() {
    let w = wenv().await;
    let id = w
        .enqueue(JobDraft::new("fx.hold", &json!({})).max_attempts(1))
        .await;
    let report = self_fence(&w, id).await;
    assert_eq!(report.lease_lost, 1);
    let row = w.row(id).await;
    assert_eq!(row.state, "discarded");
    assert_eq!(row.last_code().as_deref(), Some("lease_lost"));
    assert!(row.finished_at.is_some());
}

#[tokio::test]
async fn a_requested_cancellation_reaches_the_handler_at_the_next_heartbeat_and_cancels_the_job() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.sleep").await;
    let round = spawn_round(&w);
    started(&w, 1).await;
    // The admin function: a running job only gets the request.
    let state = w.jobs().cancel(&w.env.db, &w.env.cx, id).await.unwrap();
    assert_eq!(state, wrapt_jobs::JobState::Running);
    let report = round.await.unwrap().unwrap();
    assert_eq!(report.cancelled, 1);
    let row = w.row(id).await;
    assert_eq!(row.state, "cancelled");
    assert!(row.finished_at.is_some());
    assert_eq!(
        w.probe.reasons.lock().unwrap().get(&id),
        Some(&Some(CancelReason::Requested))
    );
}

#[tokio::test]
async fn a_handler_that_ignores_a_requested_cancellation_is_dropped_after_the_grace() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ignore").await;
    let round = spawn_round(&w);
    started(&w, 1).await;
    query("UPDATE jobs.job SET cancel_requested = true WHERE id = $1")
        .bind(id.as_uuid())
        .execute(w.admin())
        .await
        .unwrap();
    // The handler sleeps an hour and ignores its token: only the 200 ms grace after the next
    // heartbeat can end it. The 30 s is a failure guard, not the expected duration.
    let report = tokio::time::timeout(Duration::from_secs(30), round)
        .await
        .expect("the handler was not dropped after the grace")
        .unwrap()
        .unwrap();
    assert_eq!(report.cancelled, 1);
    assert_eq!(w.row(id).await.state, "cancelled");
    assert_eq!(w.probe.dropped.load(Ordering::SeqCst), 1);
}

/// A gated handler is cancelled through `Jobs::cancel` while it runs, with a heartbeat so slow that
/// none fires first, then released to return `then`. Returns the report of the round and the job.
async fn cancel_then_release(w: &WEnv, then: &str) -> (wrapt_jobs::RunReport, wrapt_jobs::JobId) {
    let id = w
        .enqueue(JobDraft::new("fx.gate", &json!({ "then": then })))
        .await;
    // A 30 s lease on the manual clock: the heartbeat is due every 10 s of real time.
    let worker = w.worker_with(
        &Guard::trusting(),
        WorkerConfig {
            lease: Duration::from_secs(30),
            ..fast()
        },
    );
    let round = tokio::spawn(async move { worker.run_once().await });
    started(w, 1).await;
    let state = w.jobs().cancel(&w.env.db, &w.env.cx, id).await.unwrap();
    assert_eq!(state, wrapt_jobs::JobState::Running);
    w.probe.release.notify_one();
    let report = tokio::time::timeout(Duration::from_secs(30), round)
        .await
        .expect("the round did not end")
        .unwrap()
        .unwrap();
    (report, id)
}

async fn assert_never_claimed_again(w: &WEnv, id: wrapt_jobs::JobId) {
    w.clock()
        .advance(jiff::SignedDuration::from_secs(24 * 3600));
    let report = w.worker(&Guard::trusting()).run_once().await.unwrap();
    assert_eq!(report.claimed, 0);
    assert_eq!(w.probe.calls_of(id), 1);
}

#[tokio::test]
async fn a_retry_after_a_cancellation_committed_cancels_the_job_instead_of_requeuing_it() {
    let w = wenv().await;
    let (report, id) = cancel_then_release(&w, "retry").await;
    assert_eq!((report.cancelled, report.retried), (1, 0));
    let row = w.row(id).await;
    assert_eq!(row.state, "cancelled");
    assert!(row.finished_at.is_some());
    assert_eq!((row.lease_until, row.worker_id), (None, None));
    assert_never_claimed_again(&w, id).await;
    let snap = w.jobs().metrics().snapshot();
    assert_eq!(
        snap.attempts_total[&("fx.gate".to_owned(), Outcome::Cancelled)],
        1
    );
}

#[tokio::test]
async fn a_snooze_after_a_cancellation_committed_cancels_the_job_instead_of_requeuing_it() {
    let w = wenv().await;
    let (report, id) = cancel_then_release(&w, "snooze").await;
    assert_eq!((report.cancelled, report.snoozed), (1, 0));
    assert_eq!(w.row(id).await.state, "cancelled");
    assert_never_claimed_again(&w, id).await;
}

#[tokio::test]
async fn a_handler_that_finishes_after_a_cancellation_committed_still_completes() {
    let w = wenv().await;
    let (report, id) = cancel_then_release(&w, "ok").await;
    assert_eq!((report.completed, report.cancelled), (1, 0));
    assert_eq!(w.row(id).await.state, "completed");
}

#[tokio::test]
async fn the_claim_skips_a_row_whose_cancellation_was_requested() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    query("UPDATE jobs.job SET cancel_requested = true WHERE id = $1")
        .bind(id.as_uuid())
        .execute(w.admin())
        .await
        .unwrap();
    let report = w.worker(&Guard::trusting()).run_once().await.unwrap();
    assert_eq!(report.claimed, 0);
    assert_eq!(w.row(id).await.state, "available");
}
