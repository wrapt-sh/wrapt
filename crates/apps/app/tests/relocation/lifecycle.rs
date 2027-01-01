//! Cancel, Retry and a restart in the middle of a step (OV4f Group E, plan D2, D11, failure
//! matrix): the source returns to normal and accepts writes, a failed step offers Retry from the
//! right step with the same write sequence, and an attempt found running at start is failed as
//! interrupted.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::http::StatusCode;
use uuid::Uuid;

use crate::mv::{ROWS, pg_bin, row, row_body, seat_key, seat_row};
use crate::rig::Rig;

const MOVE_BUCKET: &str = "hns-test-move";

/// The source accepts writes again and holds nothing of the move.
async fn assert_open_again(rig: &Rig, attempt: Uuid) {
    assert_eq!(rig.w.mode().await, "normal");
    assert_eq!(rig.w.attempt_state(attempt).await, "cancelled");
    let (status, body) = rig
        .post(ROWS, Some(row_body("written after the cancel")))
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
    rig.released().await;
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
    rig.held().await;

    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "cancelled");
    *rig.faults.hold.lock().unwrap() = None;
    assert_open_again(&rig, attempt).await;
    rig.released().await;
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
    rig.released().await;
}

#[tokio::test]
async fn a_ready_move_can_be_cancelled_and_the_target_is_released() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    row(&rig.w, "Written before the move").await;
    rig.tom_needs_a_link().await;
    let ready = rig.ready().await;
    assert_eq!(ready["attempt"]["state"], "ready");
    let attempt = rig.attempt_id().await;
    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["target_release_pending"], true);
    assert_open_again(&rig, attempt).await;
    rig.released().await;
    let links: i64 = sqlx::query_scalar("SELECT count(*) FROM relocation.link")
        .fetch_one(rig.w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        links, 0,
        "the links are forgotten with the attempt's bundle"
    );
}

/// The target empties itself for as long as it takes, or never answers. This computer does not
/// wait for it, and a target that has not heard of the cancel cannot go live: only a commit from
/// here opens it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_does_not_wait_for_the_target_which_stays_fenced_until_it_has_heard() {
    let Some(bin) = pg_bin() else { return };
    let mut rig = Rig::new(&bin).await;
    let ready = rig.ready().await;
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");
    let attempt = rig.attempt_id().await;
    *rig.faults.hold.lock().unwrap() = Some(":discard".to_owned());
    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "cancelled", "{body}");
    assert_eq!(body["attempt"]["target_release_pending"], true, "{body}");
    assert_open_again(&rig, attempt).await;
    rig.held().await;

    // This Wrapt serves, so the other one must not. It holds the whole verified copy, restarts,
    // and still serves nothing.
    assert_eq!(rig.dst.receive().await.0, "ready");
    rig.dst.restart().await;
    assert_eq!(rig.dst.receive().await.0, "ready");
    assert_eq!(rig.dst.mode().await, "receiving");
    crate::matrix::target_serves_nothing(&rig).await;
    // The switch, the only thing that makes this Wrapt send the commit, is refused, also with
    // the target within reach.
    let sent = rig.faults.sent.load(Ordering::SeqCst);
    let (status, body) = rig
        .post(
            "/api/v1/admin/move:switch",
            Some(serde_json::json!({"keep_fallback": true})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "wrong_state", "{body}");
    assert_eq!(rig.faults.sent.load(Ordering::SeqCst), sent);
    // Nor can its operator open it: it asks this Wrapt first, which serves.
    let origin = format!(
        "http://{}",
        crate::reverse::serve_http(rig.w.http.clone()).await
    );
    sqlx::query("UPDATE relocation.receive SET source_origin = $1")
        .bind(&origin)
        .execute(rig.dst.t.test.admin())
        .await
        .unwrap();
    for source_gone in [false, true] {
        let error = wrapt_app::relocation::host_cli::run_accept(
            &wrapt_app::relocation::target::services_for(&rig.dst.t.app),
            &wrapt_app::relocation::host_cli::HttpSourceProbe,
            source_gone,
        )
        .await
        .unwrap_err();
        assert!(error.contains("still serves"), "{error}");
    }
    assert_eq!(rig.dst.receive().await.0, "ready");
    assert_eq!(rig.dst.mode().await, "receiving");

    // The word gets through: it lets go.
    *rig.faults.hold.lock().unwrap() = None;
    rig.released().await;
    assert_eq!(rig.dst.mode().await, "normal");
}

#[tokio::test]
async fn a_restart_goes_on_telling_the_target_of_a_cancelled_move() {
    let Some(bin) = pg_bin() else { return };
    // The first try fails and the next one is an hour away: only the restart tells the target.
    let rig = Rig::tuned(&bin, &[], |tuning| {
        tuning.moved.commit_base = Duration::from_secs(3600);
        tuning.moved.commit_max = Duration::from_secs(3600);
    })
    .await;
    rig.connect().await;
    rig.faults.down.store(true, Ordering::SeqCst);
    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let failed = rig.w.t.app.platform.recover_move_attempts().await.unwrap();
    assert_eq!(failed, 0, "a cancelled attempt is not an interrupted one");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.dst.receive().await.0, "claimed");

    rig.faults.down.store(false, Ordering::SeqCst);
    rig.w.t.app.platform.recover_move_attempts().await.unwrap();
    rig.released().await;
}

#[tokio::test]
async fn cancel_with_the_target_down_tells_it_once_it_is_back() {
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
    // The target holds its fenced copy until it has heard.
    assert_eq!(rig.dst.receive().await.0, "ready");
    rig.faults.down.store(false, Ordering::SeqCst);
    rig.released().await;
}

/// The source is switched off or gone for good.
struct Gone;

#[async_trait::async_trait]
impl wrapt_relocation::protocol::SourceProbe for Gone {
    async fn probe(&self, _origin: &str) -> wrapt_relocation::protocol::SourceAnswer {
        wrapt_relocation::protocol::SourceAnswer::Unreachable
    }
}

#[tokio::test]
async fn a_target_that_its_operator_opened_is_not_told_for_ever() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.ready().await;
    let attempt = rig.attempt_id().await;
    // The operator of the new server says that this Wrapt is gone, which is wrong.
    wrapt_app::relocation::host_cli::run_accept(
        &wrapt_app::relocation::target::services_for(&rig.dst.t.app),
        &Gone,
        true,
    )
    .await
    .unwrap();
    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_open_again(&rig, attempt).await;
    for _ in 0..1200 {
        let attempts = rig.w.t.app.platform.move_attempts();
        if attempts.releases_pending().await.unwrap().is_empty() {
            assert_eq!(rig.dst.receive().await.0, "committed");
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the opened server is still being told");
}

/// Which cancelled attempts still have a target to tell.
#[tokio::test]
async fn a_target_is_told_until_it_confirms_or_there_is_nobody_to_tell() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    let admin = rig.w.t.test.admin();
    let cancelled = async |address: &str, via: Option<&str>, server: Option<Uuid>| -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO relocation.attempt (id, state, target_address, target_receive_id, via, \
               server_id, target_release_pending, created_at, updated_at, finished_at) \
             VALUES ($1, 'cancelled', $2, $1, $3, $4, true, now(), now(), now()) RETURNING id",
        )
        .bind(Uuid::now_v7())
        .bind(address)
        .bind(via)
        .bind(server)
        .fetch_one(admin)
        .await
        .unwrap()
    };
    let attempts = rig.w.t.app.platform.move_attempts();
    let pending = async || {
        let mut ids: Vec<Uuid> = attempts
            .releases_pending()
            .await
            .unwrap()
            .iter()
            .map(|a| a.id)
            .collect();
        ids.sort();
        ids
    };

    // A move to another server does not end the first one's release; one to the same does.
    let first = cancelled("https://one.example", None, None).await;
    let second = cancelled("https://two.example", None, None).await;
    assert_eq!(pending().await, [first, second]);
    let again = cancelled("https://one.example", None, None).await;
    assert_eq!(pending().await, [second, again]);
    attempts
        .set_target_release_pending(second, false)
        .await
        .unwrap();
    assert_eq!(pending().await, [again]);
    // There is one connection for computers that dial: the newer one has it.
    cancelled("http://a.example", Some("reverse"), None).await;
    let computer = cancelled("http://b.example", Some("reverse"), None).await;
    assert_eq!(pending().await, [again, computer]);
    // A server that was destroyed is not there to be told.
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO relocation.server (id, provider, name, address, files_address, address_kind, \
           state, code_expires_at, tag, created_at, updated_at) \
         VALUES ($1, 'digitalocean', 'three', 'https://three.example', \
           'https://files.three.example', 'domain', 'connected', now(), 'three', now(), now()) \
         RETURNING id",
    )
    .bind(Uuid::now_v7())
    .fetch_one(admin)
    .await
    .unwrap();
    let third = cancelled("https://three.example", None, Some(id)).await;
    assert_eq!(pending().await, [again, computer, third]);
    sqlx::query("UPDATE relocation.server SET state = 'destroyed' WHERE id = $1")
        .bind(id)
        .execute(admin)
        .await
        .unwrap();
    assert_eq!(pending().await, [again, computer]);
}

/// A move that failed at the upload: Retry has to reset the target first.
async fn failed_at_the_upload(rig: &Rig) {
    *rig.faults.block.lock().unwrap() = Some("/parts/".to_owned());
    rig.connect().await;
    let (status, body) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view = rig.until(&["failed"]).await;
    assert_eq!(view["attempt"]["failure"]["step"], "upload", "{view}");
    *rig.faults.block.lock().unwrap() = None;
}

#[tokio::test]
async fn retry_does_not_wait_for_the_reset_of_the_target() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    failed_at_the_upload(&rig).await;
    *rig.faults.hold.lock().unwrap() = Some(":discard".to_owned());
    let (status, body) = rig.post("/api/v1/admin/move:retry", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "exporting", "{body}");
    rig.held().await;
    assert_eq!(rig.state().await, "exporting");
    *rig.faults.hold.lock().unwrap() = None;
    let view = rig.until(&["ready", "failed"]).await;
    assert_eq!(view["attempt"]["state"], "ready", "{view}");
}

#[tokio::test]
async fn a_target_that_cannot_be_reset_fails_the_retry_and_the_next_retry_resets_it() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    failed_at_the_upload(&rig).await;
    *rig.faults.block.lock().unwrap() = Some(":discard".to_owned());
    let (status, body) = rig.post("/api/v1/admin/move:retry", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view = rig.until(&["failed", "ready"]).await;
    let failure = &view["attempt"]["failure"];
    assert_eq!(failure["step"], "export", "{view}");
    assert_eq!(failure["reason"], "target_unreachable", "{view}");
    *rig.faults.block.lock().unwrap() = None;
    let (status, body) = rig.post("/api/v1/admin/move:retry", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view = rig.until(&["ready", "failed"]).await;
    assert_eq!(view["attempt"]["state"], "ready", "{view}");
}

#[tokio::test]
async fn cancel_during_the_reset_of_a_retry_releases_the_target() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    failed_at_the_upload(&rig).await;
    let attempt = rig.attempt_id().await;
    *rig.faults.hold.lock().unwrap() = Some(":discard".to_owned());
    let (status, body) = rig.post("/api/v1/admin/move:retry", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.held().await;
    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_open_again(&rig, attempt).await;
    *rig.faults.hold.lock().unwrap() = None;
    rig.released().await;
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
