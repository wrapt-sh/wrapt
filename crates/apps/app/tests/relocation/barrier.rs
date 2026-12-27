//! The admission barrier of the freeze: the snapshot is taken only when nothing that
//! writes or sends is in flight in any live process.

use std::time::Duration;

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_jobs::JobDraft;
use wrapt_relocation::RelocationError;
use wrapt_relocation::mode::{ModeWatcher, ProcessKind};
use wrapt_relocation_api::Mode;

use crate::fx::{World, opts};
use crate::support::{WIDGETS, send};

/// Waits until the instance mode in the database is `moving` (the freeze entered it).
async fn until_moving(w: &World) {
    for _ in 0..400 {
        if w.mode().await == "moving" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the freeze never entered moving");
}

/// Whether a spawned freeze is still waiting after `wait`.
async fn still_waiting<T>(task: &tokio::task::JoinHandle<T>, wait: Duration) -> bool {
    tokio::time::sleep(wait).await;
    !task.is_finished()
}

/// Keeps the second process beating, as its watcher does, until the freeze finishes: it must see
/// the internal admission close before the freeze completes.
async fn refresh_until_done(
    second: &ModeWatcher,
    freeze: tokio::task::JoinHandle<Result<(), RelocationError>>,
) {
    for _ in 0..600 {
        second.refresh().await.unwrap();
        if freeze.is_finished() {
            freeze.await.unwrap().unwrap();
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the freeze did not finish");
}

fn second_process(w: &World) -> ModeWatcher {
    ModeWatcher::new(
        w.t.test.db().clone(),
        w.t.app.platform.clock.clone(),
        ProcessKind::Worker,
    )
}

async fn barrier_rows(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.fx_barrier")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_admitted_just_before_the_freeze_completes_and_is_in_the_snapshot() {
    let w = World::new().await;
    let id = w.attempt().await;
    let slow = {
        let (http, request) = (
            w.http.clone(),
            w.maya.req("POST", "/api/v1/fx/slow", Some(json!({}))),
        );
        tokio::spawn(async move { send(&http, request, None).await.status() })
    };
    w.gates.slow_started.notified().await;
    assert_eq!(w.t.app.platform.mode.inflight().count(), 1);

    let freezer = w.freezer();
    let freeze = tokio::spawn(async move { freezer.freeze(id).await });
    until_moving(&w).await;
    // New writes are refused while the admitted one runs, and the freeze is not quiet.
    let res = w
        .send(w.maya.req("POST", "/api/v1/fx/slow", Some(json!({}))))
        .await;
    assert_eq!(res.status(), 503);
    assert!(still_waiting(&freeze, Duration::from_millis(400)).await);
    assert_eq!(w.attempt_state(id).await, "freezing");
    assert_eq!(barrier_rows(&w).await, 0);

    // The write finishes; only then does the freeze complete, and its row is visible.
    w.gates.slow_release.notify_one();
    assert_eq!(slow.await.unwrap(), 200);
    freeze.await.unwrap().unwrap();
    assert_eq!(w.attempt_state(id).await, "exporting");
    assert_eq!(
        barrier_rows(&w).await,
        1,
        "the admitted write is in the snapshot"
    );
    assert_eq!(w.t.app.platform.mode.inflight().count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_that_has_not_acknowledged_the_freeze_keeps_it_waiting() {
    let w = World::new().await;
    let id = w.attempt().await;
    let second = second_process(&w);
    second.refresh().await.unwrap();
    assert_eq!(second.mode(), Mode::Normal);

    let freezer = w.freezer();
    let freeze = tokio::spawn(async move { freezer.freeze(id).await });
    until_moving(&w).await;
    // The first process is quiet; the second has not read the new mode yet.
    assert!(still_waiting(&freeze, Duration::from_millis(500)).await);
    assert_eq!(w.attempt_state(id).await, "freezing");

    second.refresh().await.unwrap();
    assert_eq!(second.mode(), Mode::Moving);
    refresh_until_done(&second, freeze).await;
    assert_eq!(w.attempt_state(id).await, "exporting");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_whose_heartbeat_stopped_does_not_keep_the_freeze_waiting() {
    let w = World::new().await;
    let id = w.attempt().await;
    let dead = second_process(&w);
    dead.refresh().await.unwrap();
    // Its heartbeat stopped 30 seconds ago (the threshold is 10): its leases expire, its
    // uncommitted work rolled back.
    sqlx::query(
        "UPDATE relocation.process SET heartbeat_at = now() - interval '30 seconds' \
         WHERE process_id = $1",
    )
    .bind(dead.process_id())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    w.freeze(id).await;
    assert_eq!(w.attempt_state(id).await, "exporting");

    // The threshold is a knob: with a generous one the same process would count as alive.
    let id2 = {
        w.cancel(id).await;
        w.attempt().await
    };
    let mut options = opts();
    options.timeout = Duration::from_millis(400);
    options.heartbeat_stale = Duration::from_secs(3600);
    let err = w.t.app.freezer_with(options).freeze(id2).await.unwrap_err();
    assert!(
        matches!(&err, RelocationError::NotQuiet(text) if text.contains(&dead.process_id().to_string())),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_with_work_in_flight_is_not_quiet_until_it_finishes_and_admits_nothing_new() {
    let w = World::new().await;
    let id = w.attempt().await;
    let second = second_process(&w);
    second.refresh().await.unwrap();
    let guard = second.inflight().enter();

    let freezer = w.freezer();
    let freeze = tokio::spawn(async move { freezer.freeze(id).await });
    until_moving(&w).await;
    second.refresh().await.unwrap();
    assert_eq!(second.mode(), Mode::Moving);
    assert!(
        second.admit().is_err(),
        "nothing new is admitted while moving"
    );
    assert!(still_waiting(&freeze, Duration::from_millis(500)).await);
    second.refresh().await.unwrap();
    assert!(!freeze.is_finished(), "still one piece of work in flight");

    drop(guard);
    refresh_until_done(&second, freeze).await;
    assert_eq!(w.attempt_state(id).await, "exporting");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_job_holds_the_freeze_and_the_drain_fails_not_quiet_at_the_timeout() {
    let w = World::new().await;
    let id = w.attempt().await;
    let cx = Ctx::system("relocation.tests", w.t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(w.t.test.db(), WIDGETS, &cx)
        .await
        .unwrap();
    w.t.app
        .jobs
        .enqueue(&mut tx, JobDraft::new("widgets.hold", &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let drain = {
        let jobs = w.t.app.jobs.clone();
        let db = w.t.test.db().clone();
        let clock = w.t.clock.clone();
        let guard = std::sync::Arc::new(w.t.app.actor_guard());
        tokio::spawn(async move {
            wrapt_testkit::jobs::drain_until_idle(
                &jobs,
                &db,
                wrapt_testkit::jobs::DrainOptions::new()
                    .with_clock(clock)
                    .with_guard(guard),
            )
            .await
            .unwrap()
        })
    };
    w.gates.job_started.notified().await;

    let mut options = opts();
    options.timeout = Duration::from_millis(500);
    let err = w.t.app.freezer_with(options).freeze(id).await.unwrap_err();
    assert!(
        matches!(&err, RelocationError::NotQuiet(text) if text.contains("widgets.hold")),
        "the failure names the running kind: {err}"
    );
    assert_eq!(w.attempt_state(id).await, "failed");
    let (step, reason, detail): (String, String, String) = sqlx::query_as(
        "SELECT failed_step, failure_reason, failure_detail FROM relocation.attempt WHERE id = $1",
    )
    .bind(id)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!((step.as_str(), reason.as_str()), ("freezing", "not_quiet"));
    assert!(detail.contains("widgets.hold"), "{detail}");
    assert_eq!(w.mode().await, "moving", "the mode stays: Retry or Cancel");

    // The job ends; Retry completes the freeze.
    w.gates.job_release.notify_one();
    drain.await.unwrap();
    w.freeze(id).await;
    assert_eq!(w.attempt_state(id).await, "exporting");
}

async fn queue_paused(w: &World, name: &str) -> bool {
    sqlx::query_scalar("SELECT paused FROM jobs.queue WHERE name = $1")
        .bind(name)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

async fn erasure_status(w: &World, id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM privacy.request WHERE id = $1")
        .bind(id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_erasure_is_finished_before_the_privacy_queue_pauses_last() {
    let w = World::new().await;
    let id = w.attempt().await;
    let res = w
        .send(w.maya.req(
            "POST",
            "/api/v1/admin/privacy/requests",
            Some(json!({
                "request_type": "erasure",
                "subject_kind": "staff",
                "erase_mode": "delete",
                "identifiers": {
                    "emails": ["nobody@gone.example"],
                    "names": ["Nobody Gone"],
                    "handles": ["@nobody-gone"],
                },
            })),
        ))
        .await;
    let status = res.status();
    let body = crate::support::body_json(res).await;
    assert_eq!(status, 200, "{body}");
    let request = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let res = w
        .send(w.maya.req(
            "POST",
            &format!("/api/v1/admin/privacy/requests/{request}:verify"),
            None,
        ))
        .await;
    assert_eq!(res.status(), 200);
    assert_eq!(erasure_status(&w, request).await, "verified");

    let freezer = w.freezer();
    let freeze = tokio::spawn(async move { freezer.freeze(id).await });
    until_moving(&w).await;
    // The erasure is open: every other queue is paused, the privacy queue still runs.
    assert!(still_waiting(&freeze, Duration::from_millis(500)).await);
    assert!(!queue_paused(&w, "privacy").await, "privacy is paused last");
    assert!(queue_paused(&w, "default").await);

    // Its jobs run (the kind gate admits them); the freeze completes after the erasure.
    for _ in 0..12 {
        w.drain().await;
        if erasure_status(&w, request).await == "completed" {
            break;
        }
        w.t.clock.advance(jiff::SignedDuration::from_secs(86_400));
    }
    assert_eq!(erasure_status(&w, request).await, "completed");
    freeze.await.unwrap().unwrap();
    assert!(
        queue_paused(&w, "privacy").await,
        "paused once nothing is open"
    );
    assert_eq!(w.attempt_state(id).await, "exporting");
}

// Review M2: the runner control plane is counted, and closed before the final drain.

fn internal_slow(w: &World) -> axum::http::Request<axum::body::Body> {
    w.maya.req("POST", "/api/internal/fx/slow", Some(json!({})))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_internal_write_in_flight_keeps_the_freeze_waiting_until_it_finishes() {
    let w = World::new().await;
    let id = w.attempt().await;
    let slow = {
        let (http, request) = (w.http.clone(), internal_slow(&w));
        tokio::spawn(async move { send(&http, request, None).await.status() })
    };
    w.gates.slow_started.notified().await;
    assert_eq!(
        w.t.app.platform.mode.inflight().count(),
        1,
        "an internal write is counted"
    );

    let freezer = w.freezer();
    let freeze = tokio::spawn(async move { freezer.freeze(id).await });
    until_moving(&w).await;
    assert!(still_waiting(&freeze, Duration::from_millis(500)).await);
    assert_eq!(w.attempt_state(id).await, "freezing");
    assert_eq!(barrier_rows(&w).await, 0);

    w.gates.slow_release.notify_one();
    assert_eq!(slow.await.unwrap(), 200);
    freeze.await.unwrap().unwrap();
    assert_eq!(w.attempt_state(id).await, "exporting");
    assert_eq!(barrier_rows(&w).await, 1, "the write is in the snapshot");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_internal_write_passes_in_normal_mode_and_is_refused_once_the_freeze_is_complete() {
    let w = World::new().await;
    let id = w.attempt().await;
    let normal = {
        let (http, request) = (w.http.clone(), internal_slow(&w));
        tokio::spawn(async move { send(&http, request, None).await.status() })
    };
    w.gates.slow_started.notified().await;
    w.gates.slow_release.notify_one();
    assert_eq!(normal.await.unwrap(), 200, "no regression in normal mode");
    assert_eq!(barrier_rows(&w).await, 1);

    w.freezer().freeze(id).await.unwrap();
    assert_eq!(w.attempt_state(id).await, "exporting");
    let res = w.send(internal_slow(&w)).await;
    assert_eq!(res.status(), 503, "closed after the freeze");
    assert_eq!(barrier_rows(&w).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn internal_admission_closes_before_the_final_drain_in_every_process() {
    let w = World::new().await;
    let id = w.attempt().await;
    let second = second_process(&w);
    second.refresh().await.unwrap();

    let freezer = w.freezer();
    let freeze = tokio::spawn(async move { freezer.freeze(id).await });
    until_moving(&w).await;
    second.refresh().await.unwrap();
    // Both processes are quiet; teardown reports still arrive: admission is open.
    assert!(
        second.admit_internal().is_ok(),
        "open while the threads' reports can still arrive"
    );
    // The freeze closes admission, then waits for the second process to see it.
    assert!(still_waiting(&freeze, Duration::from_millis(600)).await);
    assert_eq!(w.attempt_state(id).await, "freezing");
    second.refresh().await.unwrap();
    assert!(second.admit_internal().is_err(), "closed after the refresh");
    freeze.await.unwrap().unwrap();
    assert_eq!(w.attempt_state(id).await, "exporting");
}

/// The app's hooks, except that the count of sandboxes still settling on their runners is the
/// test's (a thread being stopped on a runner that has not reported yet).
struct Settling {
    inner: std::sync::Arc<dyn wrapt_relocation::freeze::FreezeHooks>,
    count: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

#[async_trait::async_trait]
impl wrapt_relocation::freeze::FreezeHooks for Settling {
    async fn queue_states(&self) -> Result<Vec<wrapt_relocation::freeze::QueueState>, String> {
        self.inner.queue_states().await
    }
    async fn pause_queue(&self, name: &str) -> Result<(), String> {
        self.inner.pause_queue(name).await
    }
    async fn resume_queue(&self, name: &str) -> Result<(), String> {
        self.inner.resume_queue(name).await
    }
    async fn freeze_loops(&self) -> Result<u32, String> {
        self.inner.freeze_loops().await
    }
    async fn unfreeze_loops(&self) -> Result<u32, String> {
        self.inner.unfreeze_loops().await
    }
    async fn close_collab(&self) {
        self.inner.close_collab().await;
    }
    async fn end_marked_threads(&self) -> Result<u32, String> {
        self.inner.end_marked_threads().await
    }
    async fn stop_threads(&self) -> Result<u32, String> {
        self.inner.stop_threads().await
    }
    async fn settling_sandboxes(&self) -> Result<u32, String> {
        Ok(self.count.load(std::sync::atomic::Ordering::SeqCst))
    }
    async fn running_job_kinds(&self) -> Result<Vec<String>, String> {
        self.inner.running_job_kinds().await
    }
    async fn open_erasures(&self) -> Result<u32, String> {
        self.inner.open_erasures().await
    }
}

fn freezer_settling(
    w: &World,
    count: &std::sync::Arc<std::sync::atomic::AtomicU32>,
    options: wrapt_relocation::freeze::FreezeOptions,
) -> wrapt_relocation::freeze::Freezer {
    let platform = &w.t.app.platform;
    wrapt_relocation::freeze::Freezer::new(
        platform.db.clone(),
        platform.clock.clone(),
        platform.mode.clone(),
        std::sync::Arc::new(Settling {
            inner: w.t.app.freeze_hooks(),
            count: count.clone(),
        }),
        options,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn internal_admission_stays_open_while_a_runner_still_settles_a_sandbox_and_closes_after() {
    use std::sync::atomic::{AtomicU32, Ordering};
    let w = World::new().await;
    let id = w.attempt().await;
    let count = std::sync::Arc::new(AtomicU32::new(2));
    let freezer = freezer_settling(&w, &count, opts());
    let freeze = tokio::spawn(async move { freezer.freeze(id).await });
    until_moving(&w).await;
    // Everything else is quiet, but two threads are still stopping on their runners: their
    // final reports must still be admitted.
    assert!(still_waiting(&freeze, Duration::from_millis(600)).await);
    assert!(
        w.t.app.platform.mode.admit_internal().is_ok(),
        "internal admission stays open while sandboxes settle"
    );
    assert_eq!(w.attempt_state(id).await, "freezing");
    // The reports arrived: the freeze closes admission and completes.
    count.store(0, Ordering::SeqCst);
    freeze.await.unwrap().unwrap();
    assert_eq!(w.attempt_state(id).await, "exporting");
    assert!(w.t.app.platform.mode.admit_internal().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_runner_that_never_settles_times_the_freeze_out_with_a_plain_message() {
    let w = World::new().await;
    let id = w.attempt().await;
    let count = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(3));
    let mut options = opts();
    options.timeout = Duration::from_millis(500);
    let err = freezer_settling(&w, &count, options)
        .freeze(id)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, RelocationError::NotQuiet(text)
            if text.contains("3 thread(s) still stopping on their runners")),
        "the failure says what it waits for: {err}"
    );
    assert_eq!(w.attempt_state(id).await, "failed");
    assert!(
        w.t.app.platform.mode.admit_internal().is_ok(),
        "never closed on the way"
    );
}
