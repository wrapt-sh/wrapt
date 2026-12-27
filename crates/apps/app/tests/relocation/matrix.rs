//! The failure matrix (OV4f Group E2, plan "Failure matrix"): a failure at each step of a move
//! offers Retry and Cancel, leaves the source's data exactly as it was (a digest of every table
//! but the move's own), serves nothing on the target, and Cancel opens the source again with the
//! send that was held during the freeze going out. Also Cancel in the middle of the freeze, and
//! the upload resuming after a restart of the target.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use wrapt_jobs::JobDraft;

use crate::mv::{pg_bin, task};
use crate::proof::{Tool, differing, digest, tools};
use crate::rig::Rig;
use crate::support::{WIDGETS, body_json, send};

/// What the source has before the move: a task and a mail waiting in the queue.
async fn seed(rig: &Rig) -> BTreeMap<String, String> {
    task(&rig.w, "Written before the move").await;
    wrapt_app::send_test_email(&rig.w.t.app, "ada@recipient.example")
        .await
        .unwrap();
    digest(rig.w.t.test.admin()).await
}

/// The fenced server the target would restart into answers nothing but its fence: every route
/// of the product is `503 receiving`.
pub(crate) async fn target_serves_nothing(rig: &Rig) {
    let web = crate::fenced::web_dir();
    let pairs: Vec<(&str, &str)> = rig
        .dst
        .source
        .settings
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut cfg = crate::support::config(&rig.dst.t.test, &pairs);
    cfg.web.dir = Some(web.path().to_path_buf());
    cfg.files = None;
    let state = wrapt_app::relocation::startup::prepare(&mut cfg)
        .await
        .unwrap();
    assert_eq!(state.mode, wrapt_relocation_api::Mode::Receiving);
    let (runtime, services) = wrapt_app::relocation::host_cli::host_services(
        &mut cfg,
        &wrapt_app::relocation::MoveHooks::default(),
    )
    .await
    .unwrap();
    let router = wrapt_app::relocation::serve::fenced_router(
        services,
        runtime.identity.clone(),
        runtime.db.clone(),
        cfg.release.clone(),
    );
    let app = wrapt_app::relocation::serve::http_app(&cfg, &runtime, router).unwrap();
    for path in ["/api/v1/tasks", "/api/v1/bootstrap", "/auth/options"] {
        let response = send(
            &app,
            Request::builder().uri(path).body(Body::empty()).unwrap(),
            Some("203.0.113.5"),
        )
        .await;
        let status = response.status();
        let body = body_json(response).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {body}");
        assert_eq!(body["reason"], "receiving", "{path}: {body}");
    }
}

/// The source is open again: nothing of the move is left in its data, the held send goes out and
/// writes are accepted.
async fn assert_source_intact_and_open(rig: &Rig, before: &BTreeMap<String, String>, what: &str) {
    assert_eq!(rig.w.mode().await, "normal", "{what}");
    let after = digest(rig.w.t.test.admin()).await;
    assert_eq!(
        differing(before, &after),
        Vec::<String>::new(),
        "{what}: the source's data changed"
    );
    assert_eq!(
        rig.w.capture.count(),
        0,
        "{what}: nothing went out while moving"
    );
    let report = rig.w.drain().await;
    assert!(report.pending.is_empty(), "{what}: {report:?}");
    assert_eq!(
        rig.w.capture.count(),
        1,
        "{what}: the send held during the freeze goes out after Cancel"
    );
    let (status, body) = rig
        .post("/api/v1/tasks", Some(json!({"title": "after the cancel"})))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{what}: {body}");
}

/// The failed attempt offers Retry and Cancel: Retry runs the step again (the fault is still
/// there, so it fails at the same step), Cancel returns the source to normal.
async fn retry_and_cancel_are_offered(rig: &Rig, step: &str, what: &str) -> Value {
    let view = rig.until(&["failed"]).await;
    let failure = view["attempt"]["failure"].clone();
    assert_eq!(failure["step"], step, "{what}: {view}");
    let reason = failure["reason"].as_str().unwrap_or_default().to_owned();
    assert!(
        !reason.is_empty(),
        "{what}: a failure names its reason: {view}"
    );
    assert_eq!(view["mode"], "moving", "{what}: the source stays frozen");
    // Writes are refused while it is.
    let (status, body) = rig
        .post("/api/v1/tasks", Some(json!({"title": "during the freeze"})))
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{what}: {body}");
    target_serves_nothing(rig).await;

    let (status, body) = rig.post("/api/v1/admin/move:retry", None).await;
    assert_eq!(status, StatusCode::OK, "{what}: Retry is accepted: {body}");
    let again = rig.until(&["failed"]).await;
    assert_eq!(
        again["attempt"]["failure"]["step"], step,
        "{what}: the step ran again: {again}"
    );
    target_serves_nothing(rig).await;

    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{what}: Cancel is accepted: {body}");
    assert_eq!(body["attempt"]["state"], "cancelled", "{what}: {body}");
    failure
}

async fn started(rig: &Rig) {
    rig.connect().await;
    let (status, body) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_dump_that_dies_midway_fails_the_export_with_retry_and_cancel_and_the_source_is_intact() {
    let Some(bin) = pg_bin() else { return };
    let (dir, _log) = tools(&bin, &Tool::DiesMidway, &Tool::Real);
    let path = dir.path().to_str().unwrap().to_owned();
    let rig = Rig::with(&bin, &[("WRAPT__RELOCATION__PG_BIN_DIR", &path)], &[]).await;
    let before = seed(&rig).await;
    started(&rig).await;
    let failure = retry_and_cancel_are_offered(&rig, "export", "export").await;
    assert!(
        !failure["detail"].to_string().contains("password"),
        "{failure}"
    );
    // The parts that were written are deleted.
    let parts = rig
        .w
        .t
        .app
        .platform
        .files
        .store
        .list_keys("hns-test-move", "bundles/")
        .await
        .unwrap_or_default();
    assert!(parts.is_empty(), "{parts:?}");
    assert_eq!(rig.dst.receive().await.0, "released");
    assert_source_intact_and_open(&rig, &before, "export").await;
}

#[tokio::test]
async fn an_unreachable_target_fails_the_upload_with_retry_and_cancel_and_the_source_is_intact() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    let before = seed(&rig).await;
    // Every part is turned away on the wire, for as long as the test lasts.
    *rig.faults.block.lock().unwrap() = Some("/parts/".to_owned());
    started(&rig).await;
    let failure = retry_and_cancel_are_offered(&rig, "upload", "upload").await;
    assert_eq!(failure["reason"], "target_unreachable", "{failure}");
    *rig.faults.block.lock().unwrap() = None;
    assert_source_intact_and_open(&rig, &before, "upload").await;
}

#[tokio::test]
async fn a_restore_that_fails_on_the_target_fails_the_step_with_retry_and_cancel() {
    let Some(bin) = pg_bin() else { return };
    let (dir, log) = tools(&bin, &Tool::Real, &Tool::Fails);
    let path = dir.path().to_str().unwrap().to_owned();
    let rig = Rig::with(&bin, &[], &[("WRAPT__RELOCATION__PG_BIN_DIR", &path)]).await;
    let before = seed(&rig).await;
    started(&rig).await;
    let failure = retry_and_cancel_are_offered(&rig, "restore", "restore").await;
    assert!(
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("pg_restore"),
        "the restore ran and failed: {failure}"
    );
    assert_source_intact_and_open(&rig, &before, "restore").await;
}

#[tokio::test]
async fn a_restart_of_either_side_while_ready_keeps_the_move_ready_and_cancel_opens_the_source() {
    let Some(bin) = pg_bin() else { return };
    let mut rig = Rig::new(&bin).await;
    let before = seed(&rig).await;
    let ready = rig.ready().await;
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");
    let attempt = rig.attempt_id().await;

    // The source restarts: nothing is running, the attempt stays ready and frozen.
    rig.w.t.app.platform.move_runs.stop(attempt).await;
    assert_eq!(
        rig.w.t.app.platform.recover_move_attempts().await.unwrap(),
        0
    );
    assert_eq!(rig.state().await, "ready");
    assert_eq!(rig.view().await["mode"], "moving");
    // The target restarts: its receive is still ready and it is still fenced.
    rig.dst.restart().await;
    assert_eq!(rig.dst.receive().await.0, "ready");
    assert_eq!(rig.dst.mode().await, "receiving");
    target_serves_nothing(&rig).await;
    assert_eq!(rig.state().await, "ready");
    let (status, body) = rig
        .post("/api/v1/tasks", Some(json!({"title": "during the freeze"})))
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");

    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "cancelled");
    assert_eq!(rig.dst.receive().await.0, "released");
    assert_source_intact_and_open(&rig, &before, "ready").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_the_freeze_drops_it_and_undoes_it_exactly() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    // A job is running: the freeze waits for it.
    let cx = wrapt_core::Ctx::system("relocation.tests", rig.w.t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(rig.w.t.test.db(), WIDGETS, &cx)
        .await
        .unwrap();
    rig.w
        .t
        .app
        .jobs
        .enqueue(&mut tx, JobDraft::new("widgets.hold", &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let drain = {
        let jobs = rig.w.t.app.jobs.clone();
        let db = rig.w.t.test.db().clone();
        let clock = rig.w.t.clock.clone();
        let guard = Arc::new(rig.w.t.app.actor_guard());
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
    rig.w.gates.job_started.notified().await;
    let before = digest(rig.w.t.test.admin()).await;
    assert_eq!(rig.w.capture.count(), 0);

    rig.connect().await;
    let (status, body) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "freezing", "{body}");
    // The freeze has entered `moving` and waits for the job.
    for _ in 0..400 {
        if rig.w.mode().await == "moving" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(rig.w.mode().await, "moving");
    assert_eq!(rig.state().await, "freezing");
    // A send queued during the freeze is held (the queues are paused).
    wrapt_app::send_test_email(&rig.w.t.app, "ada@recipient.example")
        .await
        .unwrap();
    let (status, _) = rig
        .post("/api/v1/tasks", Some(json!({"title": "during the freeze"})))
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "cancelled", "{body}");
    assert_eq!(rig.w.mode().await, "normal");
    // The job that was running ends by itself, the queues are open again, nothing else moved.
    rig.w.gates.job_release.notify_one();
    drain.await.unwrap();
    let queues: Vec<String> = sqlx::query_scalar("SELECT name FROM jobs.queue WHERE paused")
        .fetch_all(rig.w.t.test.admin())
        .await
        .unwrap();
    assert!(
        queues.is_empty(),
        "the freeze's pauses are undone: {queues:?}"
    );
    let after = digest(rig.w.t.test.admin()).await;
    // What the job that was running did and the send that was held (it went out when the queues
    // opened) are not the freeze's doing: only their rows differ.
    let changed = differing(&before, &after);
    assert!(
        changed
            .iter()
            .all(|t| t.starts_with("jobs.") || t.starts_with("mail.")),
        "only the job and the held send changed: {changed:?}"
    );
    // The held send went out, writes are accepted.
    rig.w.drain().await;
    assert_eq!(rig.w.capture.count(), 1);
    let (status, body) = rig
        .post("/api/v1/tasks", Some(json!({"title": "after the cancel"})))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(rig.dst.receive().await.0, "released");
}

#[tokio::test]
async fn an_upload_resumes_after_the_target_restarts_without_a_duplicate_or_a_gap() {
    let Some(bin) = pg_bin() else { return };
    let mut rig = Rig::tuned(&bin, &[], |tuning| {
        // Long enough for the target to come back.
        tuning.resumes = 40;
        tuning.resume_wait = Duration::from_millis(250);
    })
    .await;
    // A few parts: some objects of a size that makes the bundle more than two parts of 256 KiB.
    task(&rig.w, "Written before the move").await;
    for i in 0..3 {
        rig.w
            .t
            .app
            .platform
            .files
            .store
            .put_object(
                "hns-test-files",
                &format!("a/blob-{i}.bin"),
                "application/octet-stream",
                (0..300_000u32)
                    .map(|n| (n * 31 + i).to_le_bytes()[0])
                    .collect(),
            )
            .await
            .unwrap();
    }
    // The third part is applied by the target; then the target goes down.
    rig.faults
        .fail_after
        .lock()
        .unwrap()
        .replace("/parts/2".to_owned());
    started(&rig).await;
    for _ in 0..1200 {
        if rig.faults.down.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        rig.faults.down.load(Ordering::SeqCst),
        "the target went down mid-upload"
    );
    assert_eq!(rig.state().await, "uploading");
    // It restarts: a new process over the same database and store, nothing in memory.
    rig.dst.restart().await;
    rig.faults.down.store(false, Ordering::SeqCst);

    let view = rig.until(&["ready", "failed"]).await;
    assert_eq!(view["attempt"]["state"], "ready", "{view}");
    let resumed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM relocation.attempt_event WHERE kind = 'resumed'")
            .fetch_one(rig.w.t.test.admin())
            .await
            .unwrap();
    assert!(resumed >= 1, "the upload resumed at least once");
    // The target holds exactly the bundle's parts, once each, and restored them.
    let (count, bundle): (i32, String) = sqlx::query_as(
        "SELECT bundle_part_count, bundle_id::text FROM relocation.attempt \
         ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(rig.w.t.test.admin())
    .await
    .unwrap();
    assert!(count >= 3, "the bundle has several parts: {count}");
    let staged = rig
        .dst
        .store
        .list_keys("hns-test-move", "")
        .await
        .unwrap_or_default();
    let mine: Vec<&String> = staged.iter().filter(|k| k.contains(&bundle)).collect();
    assert_eq!(
        mine.len(),
        usize::try_from(count).unwrap(),
        "no duplicate and no gap: {staged:?}"
    );
    assert_eq!(rig.dst.receive().await.0, "ready");
}
