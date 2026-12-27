//! `wrapt-server move reopen` (OV4f Group E, plan D11): Wrapt returns to this computer
//! only with proof that the new server never served: its own answer to an abort. It is refused
//! after any confirmation or a `committed` answer, and, when the new server cannot be reached and
//! never confirmed, only on the operator's statement, which is recorded and followed by the erasure
//! replay.

use std::sync::atomic::Ordering;

use axum::http::StatusCode;
use serde_json::json;
use wrapt_app::relocation::host_cli::run_reopen;

use crate::mv::pg_bin;
use crate::rig::Rig;

async fn mode(rig: &Rig) -> String {
    rig.w.mode().await
}

async fn audit(rig: &Rig, action: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = $1")
        .bind(action)
        .fetch_one(rig.w.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn reopen_returns_to_normal_when_the_new_server_answers_aborted() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.ready().await;
    // The commit never reached the new server: it waits, fenced, and never served anyone.
    *rig.faults.block.lock().unwrap() = Some(":commit".to_owned());
    rig.switch(true).await;
    assert_eq!(mode(&rig).await, "moved");
    *rig.faults.block.lock().unwrap() = None;

    let lines = run_reopen(&rig.w.t.app, &rig.transports(), false)
        .await
        .unwrap();
    assert!(
        lines.iter().any(|l| l.contains("open on this computer")),
        "{lines:?}"
    );
    assert_eq!(mode(&rig).await, "normal");
    assert_eq!(
        rig.w.attempt_state(rig.attempt_id().await).await,
        "cancelled"
    );
    assert_eq!(audit(&rig, "move.reopened").await, 1);
    // Writes are accepted again, and the new server will never serve this copy.
    let (status, body) = rig
        .post("/api/v1/tasks", Some(json!({"title": "back home"})))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(rig.dst.receive().await.0, "aborted");
    assert_eq!(rig.dst.mode().await, "normal");
}

#[tokio::test]
async fn reopen_is_refused_after_the_new_server_confirmed_the_move() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.ready().await;
    let moved = rig.switch(true).await;
    assert_eq!(moved["moved"]["commit_acked"], true);
    let refused = run_reopen(&rig.w.t.app, &rig.transports(), false)
        .await
        .unwrap_err();
    assert!(refused.contains("confirmed"), "{refused}");
    // The statement does not open it either.
    assert!(
        run_reopen(&rig.w.t.app, &rig.transports(), true)
            .await
            .is_err()
    );
    assert_eq!(mode(&rig).await, "moved");
    assert_eq!(rig.dst.receive().await.0, "committed");
}

#[tokio::test]
async fn reopen_is_refused_when_the_new_server_answers_committed_without_a_confirmation() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.ready().await;
    // The commit arrived but its answers were lost: no confirmation here, the target serves.
    rig.faults
        .fail_after
        .lock()
        .unwrap()
        .replace(":commit".to_owned());
    let moved = rig.switch(true).await;
    assert_eq!(moved["moved"]["commit_acked"], false);
    rig.faults.down.store(false, Ordering::SeqCst);
    let refused = run_reopen(&rig.w.t.app, &rig.transports(), false)
        .await
        .unwrap_err();
    assert!(refused.contains("cannot be replayed"), "{refused}");
    assert!(
        run_reopen(&rig.w.t.app, &rig.transports(), true)
            .await
            .is_err()
    );
    assert_eq!(mode(&rig).await, "moved");
    assert_eq!(rig.dst.receive().await.0, "committed");
}

#[tokio::test]
async fn reopen_with_the_new_server_gone_needs_the_statement_which_is_recorded_and_replays_erasures()
 {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.ready().await;
    *rig.faults.block.lock().unwrap() = Some(":commit".to_owned());
    rig.switch(true).await;
    // The new server is destroyed before it served anyone.
    rig.faults.down.store(true, Ordering::SeqCst);

    let refused = run_reopen(&rig.w.t.app, &rig.transports(), false)
        .await
        .unwrap_err();
    assert!(refused.contains("--target-never-served"), "{refused}");
    assert_eq!(mode(&rig).await, "moved");
    assert_eq!(audit(&rig, "move.reopen_statement").await, 0);

    let lines = run_reopen(&rig.w.t.app, &rig.transports(), true)
        .await
        .unwrap();
    assert!(
        lines.iter().any(|l| l.contains("erasure(s) replayed")),
        "{lines:?}"
    );
    assert_eq!(mode(&rig).await, "normal");
    // The statement is in the audit log, with the reopening it allowed.
    assert_eq!(audit(&rig, "move.reopen_statement").await, 1);
    assert_eq!(audit(&rig, "move.reopened").await, 1);
    let (status, body) = rig
        .post("/api/v1/tasks", Some(json!({"title": "back home"})))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}
