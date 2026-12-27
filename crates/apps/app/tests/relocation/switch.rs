//! The switch (OV4f Group E, plan D10): the links must outlast the move, the new
//! server's sign-in configuration is read again at the switch, and a commit whose answer is lost
//! is retried until the new server confirms, or stops when the new server says the move is over.

use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::http::StatusCode;
use jiff::SignedDuration;
use serde_json::json;
use wrapt_relocation::target::ReexecReason;

use crate::mv::pg_bin;
use crate::rig::Rig;

const SWITCH: &str = "/api/v1/admin/move:switch";

#[tokio::test]
async fn the_switch_is_refused_while_a_link_expires_within_12_hours_until_the_links_are_refreshed()
{
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.tom_needs_a_link().await;
    let ready = rig.ready().await;
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");

    // The administrator waits: 13 hours later the links (24 hours from `ready`) are valid for
    // only 11 more.
    rig.w.t.clock.advance(SignedDuration::from_hours(13));
    let maya = rig.maya_again().await;
    let (status, body) = rig
        .call_as(&maya, "POST", SWITCH, Some(json!({"keep_fallback": true})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "links_expiring", "{body}");
    assert_eq!(rig.w.attempt_state(rig.attempt_id().await).await, "ready");
    assert_eq!(rig.w.mode().await, "moving");

    // Refresh: the target issues them again, with its own clock.
    rig.dst.t.clock.advance(SignedDuration::from_hours(13));
    let (status, body) = rig
        .call_as(
            &maya,
            "POST",
            "/api/v1/admin/move/links:refresh",
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["links"][0]["user"]["name"], "Tom Becker");
    let (status, body) = rig
        .call_as(&maya, "POST", SWITCH, Some(json!({"keep_fallback": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "moved");
}

#[tokio::test]
async fn a_sign_in_change_on_the_target_between_the_checks_and_the_switch_refuses_the_switch() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.tom_needs_a_link().await;
    let ready = rig.ready().await;
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");

    // The new server's password sign-in is switched off after the checks passed: Tom's link
    // would not work there.
    let off =
        sqlx::query("UPDATE identity.auth_provider SET enabled = false WHERE kind = 'password'")
            .execute(rig.dst.t.test.admin())
            .await
            .unwrap();
    assert!(
        off.rows_affected() >= 1,
        "the restored sign-in settings are on the target"
    );
    let (status, body) = rig.post(SWITCH, Some(json!({"keep_fallback": true}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "checks_failed", "{body}");
    assert_eq!(rig.state().await, "ready");
    assert_eq!(rig.w.mode().await, "moving");
    assert!(rig.restarts.all().is_empty(), "nothing restarted");

    // Turned back on, the switch goes through.
    sqlx::query("UPDATE identity.auth_provider SET enabled = true WHERE kind = 'password'")
        .execute(rig.dst.t.test.admin())
        .await
        .unwrap();
    let (status, body) = rig.post(SWITCH, Some(json!({"keep_fallback": true}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_lost_commit_answer_is_retried_until_the_new_server_confirms() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.ready().await;
    // The commit reaches the target but both answers are lost: the source cannot know.
    let before = rig.faults.sent.load(Ordering::SeqCst);
    rig.faults
        .fail_after
        .lock()
        .unwrap()
        .replace(":commit".to_owned());
    let (status, body) = rig.post(SWITCH, Some(json!({"keep_fallback": true}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "moved");
    assert_eq!(body["moved"]["commit_acked"], false, "{body}");
    assert!(rig.faults.sent.load(Ordering::SeqCst) > before);
    assert!(rig.restarts.all().contains(&ReexecReason::Moved));
    // The target did commit.
    assert_eq!(rig.dst.receive().await.0, "committed");
    // The target is reachable again; the moved server's loop sends the same commit (same
    // sequence number), gets the recorded answer, and records the confirmation.
    rig.faults.down.store(false, Ordering::SeqCst);
    let stop = rig.start_moved_tasks();
    let mut acked = false;
    for _ in 0..200 {
        acked = sqlx::query_scalar::<_, bool>(
            "SELECT commit_acked_at IS NOT NULL FROM relocation.instance",
        )
        .fetch_one(rig.w.t.test.admin())
        .await
        .unwrap();
        if acked {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop.cancel();
    assert!(acked, "the loop got the confirmation");
}

#[tokio::test]
async fn a_discarded_answer_stops_the_commit_loop_without_a_confirmation() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.ready().await;
    // The commit never reaches the target.
    *rig.faults.block.lock().unwrap() = Some(":commit".to_owned());
    let (status, body) = rig.post(SWITCH, Some(json!({"keep_fallback": true}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["moved"]["commit_acked"], false);

    // Its operator gives the copy up on the new server.
    let services = wrapt_app::relocation::target::services_for(&rig.dst.t.app);
    wrapt_relocation::protocol::host_discard(&services)
        .await
        .unwrap();
    assert_eq!(rig.dst.receive().await.0, "released");

    // The moved server's loop reaches it: `discarded`, so it stops and records that.
    *rig.faults.block.lock().unwrap() = None;
    let stop = rig.start_moved_tasks();
    let mut stopped = false;
    for _ in 0..200 {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM relocation.attempt_event WHERE kind = 'commit_stopped'",
        )
        .fetch_one(rig.w.t.test.admin())
        .await
        .unwrap();
        if n > 0 {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop.cancel();
    assert!(stopped, "the loop recorded the answer and stopped");
    let acked: bool =
        sqlx::query_scalar("SELECT commit_acked_at IS NOT NULL FROM relocation.instance")
            .fetch_one(rig.w.t.test.admin())
            .await
            .unwrap();
    assert!(!acked, "a discarded move is not a confirmed one");
    // The source is moved all the same; the operator decides what to do (move reopen).
    assert_eq!(rig.w.mode().await, "moved");
}

// Review M1: Cancel and Switch reserve the attempt row before their side effects, so only one
// of them wins and a cancelled target is never switched to.

#[tokio::test]
async fn a_switch_is_refused_once_a_cancel_was_requested_on_the_ready_attempt() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.ready().await;
    let id = rig.attempt_id().await;
    // Cancel won the reservation and is about to release the target; the switch had already
    // read the target's ready status.
    let attempts = rig.w.t.app.platform.move_attempts();
    attempts.set_cancel_requested(id, true).await.unwrap();
    let (status, body) = rig.post(SWITCH, Some(json!({"keep_fallback": true}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(rig.state().await, "ready");
    assert_eq!(
        rig.w.mode().await,
        "moving",
        "the source did not become moved"
    );
    assert!(rig.restarts.all().is_empty(), "nothing restarted");
}

#[tokio::test]
async fn a_cancel_of_a_moved_attempt_neither_flags_it_nor_releases_the_target() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.ready().await;
    let id = rig.attempt_id().await;
    let (status, body) = rig.post(SWITCH, Some(json!({"keep_fallback": true}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // A cancel that read the attempt as ready before the switch committed reaches its
    // reservation now: it must lose.
    let attempts = rig.w.t.app.platform.move_attempts();
    attempts.set_cancel_requested(id, true).await.unwrap();
    let flagged: bool =
        sqlx::query_scalar("SELECT cancel_requested FROM relocation.attempt WHERE id = $1")
            .bind(id)
            .fetch_one(rig.w.t.test.admin())
            .await
            .unwrap();
    assert!(!flagged, "a moved attempt cannot be flagged for cancel");
    // And the whole action refuses without touching the target.
    let (status, body) = rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(rig.dst.receive().await.0, "committed");
    assert_eq!(rig.w.mode().await, "moved");
}
