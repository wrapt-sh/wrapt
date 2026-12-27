//! Ordering keys (plan T8, D8): one at a time, in commit order, across queues and workers.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::json;
use sqlx::query;
use support::fixtures::{Guard, WEnv, advance, fast, wenv};
use tokio::sync::oneshot;
use wrapt_db::Tx;
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::{JobDraft, JobId, WorkerConfig};

fn on(queue: &str) -> WorkerConfig {
    WorkerConfig {
        queues: vec![queue.to_owned()],
        ..fast()
    }
}

async fn ordered(w: &WEnv, key: &str, seq: i64, queue: Option<&str>) -> JobId {
    let mut draft = JobDraft::new("fx.order", &json!({"key": key, "seq": seq})).ordering_key(key);
    if let Some(q) = queue {
        draft = draft.queue(q);
    }
    w.enqueue(draft).await
}

#[tokio::test]
async fn thirty_jobs_over_three_keys_run_one_at_a_time_per_key_in_position_order() {
    let w = wenv().await;
    let keys = ["alpha", "beta", "gamma"];
    for i in 0..30 {
        let key = keys[i % 3];
        ordered(&w, key, i64::try_from(i).unwrap(), None).await;
    }
    let guard = Guard::trusting();
    let mut stops = Vec::new();
    let mut runs = Vec::new();
    for _ in 0..4 {
        let worker = w.worker_on(w.extra_db(), &guard, on("default"));
        let (tx, rx) = oneshot::channel::<()>();
        stops.push(tx);
        runs.push(tokio::spawn(worker.run(async move {
            let _ = rx.await;
        })));
    }
    w.wait_for(20, || async { w.count_state("completed").await == 30 })
        .await;
    for tx in stops {
        tx.send(()).unwrap();
    }
    for r in runs {
        r.await.unwrap().unwrap();
    }
    for key in keys {
        let (_, max) = w.probe.key_in_flight.lock().unwrap()[key];
        assert_eq!(max, 1, "{key} ran concurrently");
        let order = w.probe.key_order.lock().unwrap()[key].clone();
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(order, sorted, "{key} ran out of order");
        assert_eq!(order.len(), 10);
    }
    // Different keys overlap.
    assert!(w.probe.max_in_flight.load(Ordering::SeqCst) >= 2);
}

#[tokio::test]
async fn a_retried_older_job_blocks_newer_jobs_of_its_key_until_it_is_final_and_others_run() {
    let w = wenv().await;
    let older = w
        .enqueue(
            JobDraft::new("fx.fail", &json!({}))
                .ordering_key("K")
                .max_attempts(2),
        )
        .await;
    let newer = ordered(&w, "K", 2, None).await;
    let free = w.enqueue_kind("fx.ok").await;
    let worker = w.worker(&Guard::trusting());

    let r = worker.run_once().await.unwrap();
    // The older job failed (its retry waits for the backoff) and the unkeyed job ran; the newer
    // job of the key is blocked behind the retrying older one.
    assert_eq!((r.retried, r.completed), (1, 1));
    assert_eq!(w.row(older).await.state, "retryable");
    assert_eq!(w.row(newer).await.state, "available");
    assert_eq!(w.row(free).await.state, "completed");
    assert_eq!(worker.run_once().await.unwrap().claimed, 0);

    advance(w.clock(), 13);
    let r = worker.run_once().await.unwrap();
    assert_eq!(r.discarded, 1);
    assert_eq!(w.row(older).await.state, "discarded");
    // A discarded job is final and no longer blocks.
    assert_eq!(worker.run_once().await.unwrap().completed, 1);
    assert_eq!(w.row(newer).await.state, "completed");
}

#[tokio::test]
async fn a_transaction_that_commits_later_gets_the_later_position_and_runs_later() {
    let w = wenv().await;
    // A enqueues key K and stays open; B's enqueue of K waits for it.
    let mut a = Tx::begin(&w.env.db, WIDGETS, &w.env.cx).await.unwrap();
    let a_id = w
        .jobs()
        .enqueue(
            &mut a,
            JobDraft::new("fx.order", &json!({"key": "K", "seq": 1})).ordering_key("K"),
        )
        .await
        .unwrap()
        .id();
    let b = {
        let (jobs, db, cx) = (w.jobs().clone(), w.extra_db(), w.env.cx.clone());
        tokio::spawn(async move {
            let mut tx = Tx::begin(&db, WIDGETS, &cx).await.unwrap();
            let id = jobs
                .enqueue(
                    &mut tx,
                    JobDraft::new("fx.order", &json!({"key": "K", "seq": 2})).ordering_key("K"),
                )
                .await
                .unwrap()
                .id();
            tx.commit().await.unwrap();
            id
        })
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!b.is_finished(), "B enqueued while A still held the key");
    // Nothing is visible yet, so a worker has nothing to run.
    assert_eq!(
        w.worker(&Guard::trusting())
            .run_once()
            .await
            .unwrap()
            .claimed,
        0
    );
    a.commit().await.unwrap();
    let b_id = b.await.unwrap();
    assert_eq!(w.row(a_id).await.ordering_seq, Some(1));
    assert_eq!(w.row(b_id).await.ordering_seq, Some(2));

    // Two workers: A's job runs before B's, never together.
    let guard = Guard::trusting();
    let (w1, w2) = (
        w.worker_on(w.extra_db(), &guard, on("default")),
        w.worker_on(w.extra_db(), &guard, on("default")),
    );
    let (r1, r2) = tokio::join!(w1.run_once(), w2.run_once());
    assert_eq!(r1.unwrap().claimed + r2.unwrap().claimed, 1);
    assert_eq!(w.row(a_id).await.state, "completed");
    assert_eq!(w.row(b_id).await.state, "available");
    w.worker(&guard).run_once().await.unwrap();
    assert_eq!(w.row(b_id).await.state, "completed");
    assert_eq!(w.probe.key_order.lock().unwrap()["K"], vec![1, 2]);
}

#[tokio::test]
async fn two_queues_claiming_at_once_never_run_one_key_together() {
    let w = wenv().await;
    let guard = Guard::trusting();
    let (wa, wb) = (
        w.worker_on(w.extra_db(), &guard, on("q1")),
        w.worker_on(w.extra_db(), &guard, on("q2")),
    );
    let mut total = 0;
    for i in 0..20 {
        let key = format!("key{i}");
        ordered(&w, &key, 1, Some("q1")).await;
        ordered(&w, &key, 2, Some("q2")).await;
        total += 2;
    }
    // Both workers claim at the same moment, round after round, until everything has run.
    for _ in 0..60 {
        let (a, b) = tokio::join!(wa.run_once(), wb.run_once());
        a.unwrap();
        b.unwrap();
        if w.count_state("completed").await == total {
            break;
        }
    }
    assert_eq!(w.count_state("completed").await, total);
    for i in 0..20 {
        let key = format!("key{i}");
        assert_eq!(w.probe.key_in_flight.lock().unwrap()[&key].1, 1, "{key}");
        assert_eq!(w.probe.key_order.lock().unwrap()[&key], vec![1, 2], "{key}");
    }
}

#[tokio::test]
async fn an_older_job_put_back_behind_a_running_successor_waits_for_it() {
    let w = wenv().await;
    // The older job is discarded; its successor is running (held).
    let older = ordered(&w, "K", 1, None).await;
    query(
        "UPDATE jobs.job SET state = 'discarded', attempt = 1, finished_at = run_at WHERE id = $1",
    )
    .bind(older.as_uuid())
    .execute(w.admin())
    .await
    .unwrap();
    let held = w
        .enqueue(JobDraft::new("fx.hold", &json!({})).ordering_key("K"))
        .await;
    let first = w.worker(&Guard::trusting());
    let first = tokio::spawn(async move { first.run_once().await });
    w.started(1).await;
    assert_eq!(w.row(held).await.state, "running");
    // An admin retries the older job: it goes to the back of the line (the next position).
    query(
        "UPDATE jobs.job SET state = 'available', finished_at = NULL, \
           ordering_seq = (SELECT max(ordering_seq) + 1 FROM jobs.job WHERE ordering_key = 'K') \
         WHERE id = $1",
    )
    .bind(older.as_uuid())
    .execute(w.admin())
    .await
    .unwrap();
    let second = w.worker_on(w.extra_db(), &Guard::trusting(), on("default"));
    assert_eq!(second.run_once().await.unwrap().claimed, 0);
    assert_eq!(w.row(older).await.state, "available");
    w.probe.release.notify_waiters();
    first.await.unwrap().unwrap();
    assert_eq!(second.run_once().await.unwrap().completed, 1);
    assert_eq!(w.row(older).await.state, "completed");
    assert_eq!(w.row(older).await.attempt, 2);
}

#[tokio::test]
async fn the_database_refuses_a_second_running_row_for_a_key() {
    let w = wenv().await;
    let a = ordered(&w, "K", 1, None).await;
    let b = ordered(&w, "K", 2, None).await;
    query("UPDATE jobs.job SET state = 'running', worker_id = 'w', lease_until = run_at WHERE id = $1")
        .bind(a.as_uuid())
        .execute(w.admin())
        .await
        .unwrap();
    let err = query("UPDATE jobs.job SET state = 'running', worker_id = 'w2', lease_until = run_at WHERE id = $1")
        .bind(b.as_uuid())
        .execute(w.admin())
        .await
        .unwrap_err();
    assert_eq!(support::sqlstate(&err), "23505");
}
