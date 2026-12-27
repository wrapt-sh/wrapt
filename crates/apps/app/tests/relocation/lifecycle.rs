//! Cancel, Retry and a restart in the middle of a step (OV4f Group E, plan D2, D11, failure
//! matrix): the source returns to normal and accepts writes, a failed step offers Retry from the
//! right step with the same write sequence, and an attempt found running at start is failed as
//! interrupted.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

use crate::mv::{pg_bin, seat_key, seat_row, task};
use crate::rig::Rig;

const MOVE_BUCKET: &str = "hns-test-move";

/// The source accepts writes again and holds nothing of the move.
async fn assert_open_again(rig: &Rig, attempt: Uuid) {
    assert_eq!(rig.w.mode().await, "normal");
    assert_eq!(rig.w.attempt_state(attempt).await, "cancelled");
    let (status, body) = rig
        .post(
            "/api/v1/tasks",
            Some(json!({"title": "written after the cancel"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let parts = rig
        .w
        .t
        .app
        .platform
        .files
        .store
        .list_keys(MOVE_BUCKET, "bundles/")
        .await
        .unwrap_or_default();
    assert!(
        parts.is_empty(),
        "the exported parts are deleted: {parts:?}"
    );
    let (dk, bundle): (bool, bool) = sqlx::query_as(
        "SELECT dk_sealed IS NOT NULL, bundle_id IS NOT NULL FROM relocation.attempt WHERE id = $1",
    )
    .bind(attempt)
    .fetch_one(rig.w.t.test.admin())
    .await
    .unwrap();
    assert!(!dk && !bundle, "the data key and the bundle are forgotten");
}

#[tokio::test]
async fn cancel_in_draft_releases_the_target_and_changes_nothing_on_the_source() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.connect().await;
    let attempt = rig.attempt_id().await;
    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "cancelled");
    assert_eq!(body["mode"], "normal");
    assert_eq!(rig.dst.receive().await.0, "released");
    assert_open_again(&rig, attempt).await;
}

#[tokio::test]
async fn cancel_during_the_upload_stops_the_step_and_returns_the_source_to_normal() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.connect().await;
    let attempt = rig.attempt_id().await;
    // The target holds every part: the upload is stuck in `uploading`.
    *rig.faults.hold.lock().unwrap() = Some("/parts/".to_owned());
    let (status, _) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::OK);
    rig.until(&["uploading"]).await;
    for _ in 0..200 {
        if rig.faults.held.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        rig.faults.held.load(Ordering::SeqCst) > 0,
        "a part is on its way"
    );

    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "cancelled");
    *rig.faults.hold.lock().unwrap() = None;
    assert_open_again(&rig, attempt).await;
    assert_eq!(rig.dst.receive().await.0, "released");
}

#[tokio::test]
async fn a_failed_move_can_be_cancelled_and_offers_retry_and_cancel_with_its_reason() {
    let Some(bin) = pg_bin() else { return };
    // The source cannot find pg_dump: the export fails.
    let rig = Rig::with(
        &bin,
        &[("WRAPT__RELOCATION__PG_BIN_DIR", "/nonexistent/pg")],
        &[],
    )
    .await;
    rig.connect().await;
    let attempt = rig.attempt_id().await;
    let (status, _) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::OK);
    let view = rig.until(&["failed"]).await;
    let failure = &view["attempt"]["failure"];
    assert_eq!(failure["step"], "export", "{view}");
    assert_eq!(failure["reason"], "pg_tool_missing", "{view}");
    let steps = view["attempt"]["steps"].as_array().unwrap();
    assert_eq!(steps[0]["status"], "done");
    assert_eq!(steps[1]["status"], "failed");
    assert_eq!(steps[2]["status"], "pending");
    // The source is frozen, nothing else changed.
    assert_eq!(view["mode"], "moving");

    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_open_again(&rig, attempt).await;
    assert_eq!(rig.dst.receive().await.0, "released");
}

#[tokio::test]
async fn a_ready_move_can_be_cancelled_and_the_target_is_released() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    task(&rig.w, "Written before the move").await;
    rig.tom_needs_a_link().await;
    let ready = rig.ready().await;
    assert_eq!(ready["attempt"]["state"], "ready");
    let attempt = rig.attempt_id().await;
    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["target_release_pending"], false);
    assert_open_again(&rig, attempt).await;
    assert_eq!(rig.dst.receive().await.0, "released");
    let links: i64 = sqlx::query_scalar("SELECT count(*) FROM relocation.link")
        .fetch_one(rig.w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        links, 0,
        "the links are forgotten with the attempt's bundle"
    );
}

#[tokio::test]
async fn cancel_with_the_target_down_records_a_pending_release() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.ready().await;
    let attempt = rig.attempt_id().await;
    rig.faults.down.store(true, Ordering::SeqCst);
    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "cancelled");
    assert_eq!(body["attempt"]["target_release_pending"], true, "{body}");
    assert_open_again(&rig, attempt).await;
    // The target still holds its fenced copy until its operator discards it.
    rig.faults.down.store(false, Ordering::SeqCst);
    assert_eq!(rig.dst.receive().await.0, "ready");
}

#[tokio::test]
async fn retry_after_a_verify_failure_restarts_from_a_fresh_export_and_reuses_the_sequence() {
    let Some(bin) = pg_bin() else { return };
    let key = seat_key(6);
    let wrong = seat_key(7);
    // The first export carries the wrong seat key: the target's verification refuses it.
    let first = Arc::new(AtomicBool::new(true));
    let flag = first.clone();
    let rig = Rig::tuned(&bin, &[("WRAPT__THREADS__SEAT_KEY", &key)], move |tuning| {
        tuning.export_adjust = Some(wrapt_app::relocation::source::ExportAdjust(Arc::new(
            move |request| {
                if flag.swap(false, Ordering::SeqCst) {
                    for (name, value) in &mut request.key_values {
                        if name == "threads_seat_key" {
                            *value = wrapt_config::Secret::new(wrong.clone());
                        }
                    }
                }
            },
        )));
    })
    .await;
    seat_row(&rig.w, 6).await;
    rig.connect().await;
    let attempt = rig.attempt_id().await;
    let (status, body) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view = rig.until(&["failed", "ready"]).await;
    assert_eq!(view["attempt"]["state"], "failed", "{view}");
    assert_eq!(view["attempt"]["failure"]["step"], "verify");
    assert_eq!(view["attempt"]["failure"]["reason"], "key_mismatch");
    assert_eq!(view["attempt"]["failure"]["detail"], "threads_seat_key");
    assert_eq!(
        rig.dst.mode().await,
        "receiving",
        "the target never left its fence"
    );
    crate::matrix::target_serves_nothing(&rig).await;
    let seq_before: i64 =
        sqlx::query_scalar("SELECT write_seq FROM relocation.attempt WHERE id = $1")
            .bind(attempt)
            .fetch_one(rig.w.t.test.admin())
            .await
            .unwrap();
    assert!(
        seq_before >= 3,
        "begin, parts and finish were sequenced: {seq_before}"
    );

    // Retry: the target is reset, a new bundle is made from the frozen source and the move
    // reaches `ready`; the sequence goes on from where it was.
    let (status, body) = rig.post("/api/v1/admin/move:retry", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "exporting");
    let view = rig.until(&["ready", "failed"]).await;
    assert_eq!(view["attempt"]["state"], "ready", "{view}");
    assert!(
        view["attempt"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["status"] == "done")
    );
    let seq_after: i64 =
        sqlx::query_scalar("SELECT write_seq FROM relocation.attempt WHERE id = $1")
            .bind(attempt)
            .fetch_one(rig.w.t.test.admin())
            .await
            .unwrap();
    assert!(seq_after > seq_before, "{seq_before} then {seq_after}");
    assert_eq!(rig.dst.receive().await.0, "ready");
    // One bundle only: the first one's parts were deleted.
    let parts = rig
        .w
        .t
        .app
        .platform
        .files
        .store
        .list_keys(MOVE_BUCKET, "bundles/")
        .await
        .unwrap();
    let bundles: std::collections::BTreeSet<&str> =
        parts.iter().filter_map(|k| k.split('/').nth(1)).collect();
    assert_eq!(bundles.len(), 1, "{parts:?}");
}

#[tokio::test]
async fn an_attempt_found_in_a_running_step_at_start_becomes_failed_interrupted_and_can_retry() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.connect().await;
    let attempt = rig.attempt_id().await;
    *rig.faults.hold.lock().unwrap() = Some("/parts/".to_owned());
    let (status, _) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::OK);
    rig.until(&["uploading"]).await;
    // The server stops: the step is gone and nothing recorded how it ended.
    rig.w.t.app.platform.move_runs.stop(attempt).await;
    *rig.faults.hold.lock().unwrap() = None;
    assert_eq!(rig.state().await, "uploading");

    // The next start finds it running.
    let found = rig.w.t.app.platform.recover_move_attempts().await.unwrap();
    assert_eq!(found, 1);
    let view = rig.view().await;
    assert_eq!(view["attempt"]["state"], "failed", "{view}");
    assert_eq!(view["attempt"]["failure"]["step"], "upload");
    assert_eq!(view["attempt"]["failure"]["reason"], "interrupted");
    // Retry and Cancel are offered: Retry resets the target and goes on to ready.
    let (status, body) = rig.post("/api/v1/admin/move:retry", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view = rig.until(&["ready", "failed"]).await;
    assert_eq!(view["attempt"]["state"], "ready", "{view}");
}
