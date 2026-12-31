//! Queue wakes (ADR-0007 amendment 2026-12-02, performance audit F12): enqueues notify after
//! commit, and a worker with wakes sleeps until a wake, the earliest `run_at` or the fallback poll
//! instead of probing every `poll_interval`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use sqlx::PgPool;
use sqlx::postgres::{PgListener, PgPoolOptions};
use support::fixtures::{Guard, WEnv, advance, fast, wenv, wenv_with};
use support::workflows::{Definition, Fixture};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use wrapt_db::Tx;
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::{JobDraft, JobId, JobWakes, WAKE_CHANNEL, WorkerConfig};
use wrapt_testkit::statements::capture;

/// Listens to `jobs_wake` on a connection of its own, records every payload and feeds the given
/// registries as the events crate's listener does.
struct Wire {
    seen: Arc<Mutex<Vec<String>>>,
    task: JoinHandle<()>,
    _pool: PgPool,
}

impl Wire {
    async fn start(w: &WEnv, feeds: Vec<JobWakes>) -> Wire {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(w.env.test.connect_options())
            .await
            .unwrap();
        let mut listener = PgListener::connect_with(&pool).await.unwrap();
        listener.listen(WAKE_CHANNEL).await.unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let task = tokio::spawn(async move {
            while let Ok(n) = listener.recv().await {
                log.lock().unwrap().push(n.payload().to_owned());
                for wakes in &feeds {
                    wakes.handle_notification(n.payload());
                }
            }
        });
        Wire {
            seen,
            task,
            _pool: pool,
        }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    fn clear(&self) {
        self.seen.lock().unwrap().clear();
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A worker over the `default` queue with a long fallback, so only a wake or a known `run_at`
/// can start a job in time.
fn config(fallback: Duration) -> WorkerConfig {
    WorkerConfig {
        queues: vec!["default".to_owned()],
        fallback_poll: fallback,
        ..fast()
    }
}

struct Running {
    stop: Option<oneshot::Sender<()>>,
    run: JoinHandle<()>,
}

impl Running {
    fn start(w: &WEnv, wakes: &JobWakes, config: WorkerConfig) -> Running {
        Self::start_on(w, w.env.db.clone(), wakes, config)
    }

    fn start_on(w: &WEnv, db: wrapt_db::Db, wakes: &JobWakes, config: WorkerConfig) -> Running {
        let worker = w
            .worker_on(db, &Guard::trusting(), config)
            .with_wakes(wakes.clone());
        let (stop, rx) = oneshot::channel::<()>();
        let run = tokio::spawn(async move {
            worker
                .run(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
        Running {
            stop: Some(stop),
            run,
        }
    }

    /// Stops the worker and waits for it (the 30 s is only a failure guard).
    async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        tokio::time::timeout(Duration::from_secs(30), self.run)
            .await
            .expect("the worker did not stop")
            .unwrap();
    }
}

/// How many statements read the pending queue (the probe), ignoring BEGIN and COMMIT.
fn probes(statements: &[String]) -> usize {
    statements
        .iter()
        .filter(|s| s.contains("job_next_due("))
        .count()
}

fn notifies(statements: &[String]) -> usize {
    statements
        .iter()
        .filter(|s| s.contains("pg_notify"))
        .count()
}

async fn state(w: &WEnv, id: JobId) -> String {
    w.row(id).await.state
}

async fn completed(w: &WEnv, id: JobId) {
    w.wait_for(30, || async { state(w, id).await == "completed" })
        .await;
}

async fn pause(w: &WEnv, queue: &str, paused: bool) {
    if paused {
        w.jobs()
            .pause_queue(&w.env.db, &w.env.cx, queue)
            .await
            .unwrap();
    } else {
        w.jobs()
            .resume_queue(&w.env.db, &w.env.cx, queue)
            .await
            .unwrap();
    }
}

/// Real time for a flush (20 ms) and the notification to arrive.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(300)).await;
}

// ---- T1: senders ----

#[tokio::test]
async fn an_enqueue_notifies_after_commit_never_in_the_callers_transaction() {
    let w = wenv().await;
    let wire = Wire::start(&w, vec![]).await;
    let mut tx = Tx::begin(&w.env.db, WIDGETS, &w.env.cx).await.unwrap();
    let before = capture();
    w.jobs()
        .enqueue(&mut tx, JobDraft::new("fx.ok", &json!({})))
        .await
        .unwrap();
    let in_tx = before.finish();
    assert_eq!(notifies(&in_tx), 0, "{in_tx:#?}");
    settle().await;
    assert!(wire.seen().is_empty(), "nothing before the commit");

    tx.commit().await.unwrap();
    settle().await;
    assert_eq!(wire.seen(), vec!["default".to_owned()]);
}

#[tokio::test]
async fn a_rolled_back_or_dropped_enqueue_sends_nothing() {
    let w = wenv().await;
    let wire = Wire::start(&w, vec![]).await;
    let cap = capture();
    let mut tx = Tx::begin(&w.env.db, WIDGETS, &w.env.cx).await.unwrap();
    w.jobs()
        .enqueue(&mut tx, JobDraft::new("fx.ok", &json!({})))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let mut tx = Tx::begin(&w.env.db, WIDGETS, &w.env.cx).await.unwrap();
    w.jobs()
        .enqueue(&mut tx, JobDraft::new("fx.ok", &json!({})))
        .await
        .unwrap();
    drop(tx);
    settle().await;
    let statements = cap.finish();
    assert_eq!(notifies(&statements), 0, "{statements:#?}");
    assert!(wire.seen().is_empty());
}

#[tokio::test]
async fn a_unique_key_hit_sends_nothing() {
    let w = wenv().await;
    let draft = || JobDraft::new("fx.ok", &json!({})).unique_key("only-one");
    w.enqueue(draft()).await;
    settle().await;
    let wire = Wire::start(&w, vec![]).await;
    let cap = capture();
    w.enqueue(draft()).await;
    settle().await;
    let statements = cap.finish();
    assert_eq!(notifies(&statements), 0, "{statements:#?}");
    assert!(wire.seen().is_empty());
}

#[tokio::test]
async fn a_burst_of_enqueues_sends_one_notifying_statement() {
    let w = wenv().await;
    let wire = Wire::start(&w, vec![]).await;
    let mut tx = Tx::begin(&w.env.db, WIDGETS, &w.env.cx).await.unwrap();
    for n in 0..50 {
        w.jobs()
            .enqueue(&mut tx, JobDraft::new("fx.ok", &json!({"n": n})))
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    settle().await;
    // One statement, one payload (the wake's own statement is kept out of statement captures).
    assert_eq!(wire.seen(), vec!["default".to_owned()]);
}

#[tokio::test]
async fn admin_retry_and_queue_resume_each_send_one_wake() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    sqlx::query(
        "UPDATE jobs.job SET state = 'discarded', attempt = 1, finished_at = run_at WHERE id = $1",
    )
    .bind(id.as_uuid())
    .execute(w.admin())
    .await
    .unwrap();
    settle().await;
    let wire = Wire::start(&w, vec![]).await;

    w.jobs().retry(&w.env.db, &w.env.cx, id).await.unwrap();
    settle().await;
    assert_eq!(wire.seen(), vec!["default".to_owned()], "retry");

    pause(&w, "default", true).await;
    settle().await;
    assert_eq!(wire.seen().len(), 1, "pausing sends nothing");
    wire.clear();
    pause(&w, "default", false).await;
    settle().await;
    assert_eq!(wire.seen(), vec!["default".to_owned()], "resume");
}

struct OnQ1;
impl Definition for OnQ1 {
    const KIND: &'static str = "widgets.q1flow";
    const STEPS: &'static [&'static str] = &["prepare"];
    const COMPENSATE: Option<&'static str> = None;
    fn queue(_: &str) -> &'static str {
        "q1"
    }
}

#[tokio::test]
async fn a_workflow_start_sends_one_wake_for_its_step_queue() {
    let w = wenv_with(|b| b.workflow(Arc::new(Fixture::<OnQ1>::new()))).await;
    let wire = Wire::start(&w, vec![]).await;
    let mut tx = Tx::begin(&w.env.db, WIDGETS, &w.env.cx).await.unwrap();
    let cap = capture();
    w.jobs()
        .workflows()
        .start::<Fixture<OnQ1>>(&mut tx, "W-1", &json!({}))
        .await
        .unwrap();
    assert_eq!(notifies(&cap.finish()), 0, "not in the callers transaction");
    tx.commit().await.unwrap();
    settle().await;
    assert_eq!(wire.seen(), vec!["q1".to_owned()]);
}

// ---- T2: the loop ----

#[tokio::test]
async fn an_idle_worker_with_wakes_does_not_probe() {
    let w = wenv().await;
    let wakes = JobWakes::new();
    let cap = capture();
    let running = Running::start(&w, &wakes, config(Duration::from_secs(30)));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let statements = cap.finish();
    // The start-up probe only; a 5 ms poll would send hundreds.
    assert!(probes(&statements) <= 1, "{statements:#?}");
    running.stop().await;
}

#[tokio::test]
async fn an_enqueue_wakes_a_sleeping_worker_before_the_fallback() {
    let w = wenv().await;
    let wakes = JobWakes::new();
    let _wire = Wire::start(&w, vec![wakes.clone()]).await;
    let running = Running::start(&w, &wakes, config(Duration::from_secs(60)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = Instant::now();
    let id = w.enqueue_kind("fx.ok").await;
    completed(&w, id).await;
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the job waited for the fallback"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_delayed_job_runs_after_its_run_at_with_few_probes_and_never_before() {
    let w = wenv().await;
    let wakes = JobWakes::new();
    let id = w
        .enqueue(JobDraft::new("fx.ok", &json!({})).delay(Duration::from_millis(400)))
        .await;
    let cap = capture();
    let running = Running::start(&w, &wakes, config(Duration::from_secs(60)));
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(state(&w, id).await, "available", "not before its run_at");
    // The manual clock reaches run_at before the worker's timer (about 400 ms in) fires.
    let advanced = Instant::now();
    w.clock().advance(jiff::SignedDuration::from_millis(400));
    completed(&w, id).await;
    let statements = cap.finish();
    let run = &w.probe.runs()[0];
    assert!(run.started >= advanced, "ran before its run_at");
    assert!(probes(&statements) <= 6, "{statements:#?}");
    running.stop().await;
}

#[tokio::test]
async fn an_enqueue_whose_wake_never_arrives_is_claimed_by_the_fallback_poll() {
    let w = wenv().await;
    // No listener feeds the registry: as with an older binary, nothing wakes the queue.
    let wakes = JobWakes::new();
    let running = Running::start(&w, &wakes, config(Duration::from_millis(300)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let id = w.enqueue_kind("fx.ok").await;
    completed(&w, id).await;
    running.stop().await;
}

#[tokio::test]
async fn a_due_job_blocked_by_an_ordering_key_is_retried_after_the_poll_interval() {
    let w = wenv().await;
    let key = |n| JobDraft::new("fx.ok", &json!({"n": n})).ordering_key("K");
    let held = w.enqueue(key(1)).await;
    let blocked = w.enqueue(key(2)).await;
    // The first job of the key is running on another worker.
    sqlx::query(
        "UPDATE jobs.job SET state = 'running', attempt = 1, worker_id = 'elsewhere', \
           lease_until = run_at + interval '1 hour' WHERE id = $1",
    )
    .bind(held.as_uuid())
    .execute(w.admin())
    .await
    .unwrap();
    let wakes = JobWakes::new();
    let running = Running::start(
        &w,
        &wakes,
        WorkerConfig {
            poll_interval: Duration::from_millis(50),
            ..config(Duration::from_secs(60))
        },
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(state(&w, blocked).await, "available");
    // It finishes elsewhere, and nothing notifies this worker.
    sqlx::query("UPDATE jobs.job SET state = 'completed', finished_at = run_at WHERE id = $1")
        .bind(held.as_uuid())
        .execute(w.admin())
        .await
        .unwrap();
    completed(&w, blocked).await;
    running.stop().await;
}

#[tokio::test]
async fn two_workers_with_wakes_run_every_job_exactly_once() {
    let w = wenv().await;
    let (wakes_a, wakes_b) = (JobWakes::new(), JobWakes::new());
    let _wire = Wire::start(&w, vec![wakes_a.clone(), wakes_b.clone()]).await;
    let a = Running::start(&w, &wakes_a, config(Duration::from_secs(60)));
    let b = Running::start_on(&w, w.extra_db(), &wakes_b, config(Duration::from_secs(60)));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut ids = Vec::new();
    for n in 0..50 {
        ids.push(w.enqueue(JobDraft::new("fx.ok", &json!({"n": n}))).await);
    }
    w.wait_for(30, || async { w.count_state("completed").await == 50 })
        .await;
    for id in ids {
        assert_eq!(w.probe.calls_of(id), 1, "{id:?}");
    }
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn a_paused_queue_wakes_on_resume() {
    let w = wenv().await;
    pause(&w, "default", true).await;
    let id = w.enqueue_kind("fx.ok").await;
    let wakes = JobWakes::new();
    let _wire = Wire::start(&w, vec![wakes.clone()]).await;
    let running = Running::start(&w, &wakes, config(Duration::from_secs(60)));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(state(&w, id).await, "available");
    let started = Instant::now();
    pause(&w, "default", false).await;
    completed(&w, id).await;
    assert!(started.elapsed() < Duration::from_secs(20));
    running.stop().await;
}

#[tokio::test]
async fn shutdown_ends_the_wait_at_once() {
    let w = wenv().await;
    let wakes = JobWakes::new();
    let running = Running::start(&w, &wakes, config(Duration::from_secs(600)));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    running.stop().await;
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "shutdown waited for the fallback"
    );
}

#[tokio::test]
async fn without_wakes_the_loop_still_polls() {
    let w = wenv().await;
    let worker = w.worker_with(&Guard::trusting(), config(Duration::from_secs(600)));
    let (stop, rx) = oneshot::channel::<()>();
    let run = tokio::spawn(async move {
        worker
            .run(async move {
                let _ = rx.await;
            })
            .await
            .unwrap();
    });
    let id = w.enqueue_kind("fx.ok").await;
    completed(&w, id).await;
    advance(w.clock(), 1);
    let _ = stop.send(());
    run.await.unwrap();
}
