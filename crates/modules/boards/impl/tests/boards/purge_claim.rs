//! The Boards purge and the redaction pass keep no transaction open across Files calls (database
//! audit P4, plan 2026-12-02-db-external-calls-rest, D4): a purge commits a claim first, a claimed
//! board cannot be restored, an expired claim is taken over, and a thumbnail obligation recorded by
//! an erasure is settled by the erasure's retry.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use uuid::Uuid;
use wrapt_boards::{BoardsDeps, BoardsPrivacy};
use wrapt_boards_api::{BoardItem, BoardsError, CreateBoard};
use wrapt_core::time::Clock;
use wrapt_privacy_api::{EraseMode, LegalHolds, PrivacyHandler, SubjectIdentifiers, SubjectKind};

use crate::support::{Fx, GatedFiles, pcx};

const OWNER: u128 = 2;

struct World {
    fx: Fx,
    files: Arc<GatedFiles>,
    deps: BoardsDeps,
}

async fn world() -> World {
    let fx = Fx::new().await;
    let files = Arc::new(GatedFiles::default());
    let mut deps = fx.deps.clone();
    deps.files_eraser = files.clone();
    World { fx, files, deps }
}

async fn claim_of(fx: &Fx, id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT purge_claim FROM boards.board WHERE id = $1")
        .bind(id)
        .fetch_optional(fx.test.admin())
        .await
        .unwrap()
        .flatten()
}

async fn exists(fx: &Fx, id: Uuid) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM boards.board WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
        == 1
}

async fn expire_claim(fx: &Fx, id: Uuid) {
    sqlx::query(
        "UPDATE boards.board SET purge_claim_until = clock_timestamp() - interval '1 minute' \
         WHERE id = $1",
    )
    .bind(id)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn idle_in_transaction(fx: &Fx) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity \
         WHERE datname = current_database() AND state LIKE 'idle in transaction%'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

/// A background forced purge of `id`; resolves with the purge's result.
fn spawn_purge(deps: &BoardsDeps, id: Uuid) -> tokio::task::JoinHandle<Result<u32, BoardsError>> {
    let deps = deps.clone();
    tokio::spawn(async move { wrapt_boards::purge_now(&deps, &[id], &[]).await })
}

#[tokio::test]
async fn p1_no_transaction_is_open_while_the_files_are_erased() {
    let w = world().await;
    let id = w.fx.board(OWNER, "Doomed").await.id.as_uuid();
    w.files.erase_gate.arm();
    let purge = spawn_purge(&w.deps, id);
    w.files.erase_gate.wait_entered().await;

    let mut conn = w.fx.test.admin().acquire().await.unwrap();
    sqlx::query("SELECT 1 FROM boards.board WHERE id = $1 FOR UPDATE NOWAIT")
        .bind(id)
        .fetch_one(&mut *conn)
        .await
        .expect("the board row is not locked during the Files call");
    drop(conn);
    let mut tx = w.fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM boards.purge_fence WHERE id FOR UPDATE NOWAIT")
        .fetch_one(&mut *tx)
        .await
        .expect("the purge fence is not held during the Files call");
    tx.rollback().await.unwrap();
    assert_eq!(idle_in_transaction(&w.fx).await, 0, "no idle transaction");
    assert!(claim_of(&w.fx, id).await.is_some(), "the claim is set");

    w.files.erase_gate.open();
    assert_eq!(purge.await.unwrap().unwrap(), 1);
    assert!(!exists(&w.fx, id).await);
}

#[tokio::test]
async fn p2_a_restore_during_a_claimed_purge_is_a_conflict() {
    let w = world().await;
    let board = w.fx.board(OWNER, "Doomed").await;
    let id = board.id.as_uuid();
    let cx = w.fx.cx_of(OWNER).await;
    w.fx.service.delete(&cx, &board.key, None).await.unwrap();
    w.files.erase_gate.arm();
    let purge = spawn_purge(&w.deps, id);
    w.files.erase_gate.wait_entered().await;

    let error = w.fx.service.restore(&cx, &board.key).await.unwrap_err();
    assert!(
        matches!(error, BoardsError::Conflict(ref m) if m == "The board is being deleted for good."),
        "{error:?}"
    );
    w.files.erase_gate.open();
    assert_eq!(purge.await.unwrap().unwrap(), 1);
    assert!(!exists(&w.fx, id).await);
}

#[tokio::test]
async fn p3_a_crash_after_the_files_call_is_completed_by_the_next_purge_due() {
    let w = world().await;
    let id = w.fx.board(OWNER, "Doomed").await.id.as_uuid();
    // The purge claims, trashes the board, then its future is dropped in the Files call.
    w.files.erase_gate.arm();
    let purge = spawn_purge(&w.deps, id);
    w.files.erase_gate.wait_entered().await;
    purge.abort();
    let _ = purge.await;
    w.files.erase_gate.disarm();
    assert!(claim_of(&w.fx, id).await.is_some());
    assert!(exists(&w.fx, id).await);

    // A live claim is skipped; once it expires the board is due whatever its trash age.
    let cutoff = w.fx.clock.now();
    assert_eq!(
        wrapt_boards::purge_due(&w.deps, cutoff, &[]).await.unwrap(),
        0
    );
    assert!(exists(&w.fx, id).await);
    expire_claim(&w.fx, id).await;
    assert_eq!(
        wrapt_boards::purge_due(&w.deps, cutoff, &[]).await.unwrap(),
        1
    );
    assert!(!exists(&w.fx, id).await);
}

#[tokio::test]
async fn p4_a_files_call_that_erases_and_then_fails_keeps_the_claim() {
    let w = world().await;
    let board = w.fx.board(OWNER, "Doomed").await;
    let id = board.id.as_uuid();
    w.files.script_erase(&[false]);
    assert!(wrapt_boards::purge_now(&w.deps, &[id], &[]).await.is_err());
    assert!(exists(&w.fx, id).await);
    let claim = claim_of(&w.fx, id).await;
    assert!(claim.is_some(), "the claim stays after a failed Files call");
    let cx = w.fx.cx_of(OWNER).await;
    assert!(matches!(
        w.fx.service.restore(&cx, &board.key).await.unwrap_err(),
        BoardsError::Conflict(_)
    ));

    // The failure moved the lease to now: the next run takes it over; a recovery whose Files
    // call fails again keeps the claim, and the one after completes.
    w.files.script_erase(&[false]);
    let cutoff = w.fx.clock.now();
    assert!(wrapt_boards::purge_due(&w.deps, cutoff, &[]).await.is_err());
    assert!(claim_of(&w.fx, id).await.is_some());
    assert!(exists(&w.fx, id).await);
    assert_eq!(
        wrapt_boards::purge_due(&w.deps, cutoff, &[]).await.unwrap(),
        1
    );
    assert!(!exists(&w.fx, id).await);
    assert_eq!(w.files.erased().len(), 3, "idempotent calls, each recorded");
}

fn note() -> BoardItem {
    serde_json::from_value(serde_json::json!({
        "id": "aaaaaaaaaaaa", "t": "sticky", "x": 10.0, "y": 20.0, "w": 100.0, "h": 100.0,
        "z": "a0", "s": {"c": "yellow"}, "text": "Ask Rowan Vale about the launch",
    }))
    .unwrap()
}

fn subject() -> SubjectIdentifiers {
    let mut subject = SubjectIdentifiers::new(SubjectKind::Staff);
    subject.names = vec!["Rowan Vale".to_owned()];
    subject.normalized()
}

/// A board with a thumbnail and the subject's name in its content.
async fn board_with_thumbnail(w: &World) -> (Uuid, String, Uuid) {
    let cx = w.fx.cx_of(OWNER).await;
    let board =
        w.fx.service
            .create(
                &cx,
                CreateBoard {
                    title: Some("Planning with Rowan Vale".to_owned()),
                    ..CreateBoard::default()
                },
            )
            .await
            .unwrap();
    let id = board.id.as_uuid();
    let file = Uuid::now_v7();
    w.fx.service
        .set_thumbnail(&cx, &board.key, file)
        .await
        .unwrap();
    w.fx.docs.seed(id, &[note()]);
    w.fx.project(id).await;
    (id, board.key, file)
}

async fn obligations(fx: &Fx, id: Uuid) -> Vec<(Uuid, Option<Uuid>)> {
    sqlx::query_as(
        "SELECT file_id, erasure_request FROM boards.thumbnail_retirement WHERE board_id = $1",
    )
    .bind(id)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn p5_the_redaction_calls_files_with_no_transaction_open() {
    let w = world().await;
    let (id, _, file) = board_with_thumbnail(&w).await;
    let request = Uuid::now_v7();
    let mut p = pcx(&w.fx, LegalHolds::empty());
    p.request = Some(request);
    let handler = BoardsPrivacy::new(w.deps.clone());

    w.files.retire_gate.arm();
    let erasing = {
        let handler = handler.clone();
        let p = p.clone();
        tokio::spawn(async move { handler.erase(&p, &subject(), EraseMode::Pseudonymize).await })
    };
    w.files.retire_gate.wait_entered().await;
    let mut conn = w.fx.test.admin().acquire().await.unwrap();
    sqlx::query("SELECT 1 FROM boards.board WHERE id = $1 FOR UPDATE NOWAIT")
        .bind(id)
        .fetch_one(&mut *conn)
        .await
        .expect("the board row is free during the Files call");
    drop(conn);
    assert_eq!(idle_in_transaction(&w.fx).await, 0);
    assert_eq!(
        obligations(&w.fx, id).await,
        vec![(file, Some(request))],
        "the obligation is committed, with the request, before the call"
    );
    w.files.retire_gate.open();
    erasing.await.unwrap().unwrap();
    assert!(obligations(&w.fx, id).await.is_empty(), "settled");
    assert_eq!(w.files.retired(), vec![file]);
}

#[tokio::test]
async fn p5_a_failing_retirement_counts_pending_and_keeps_the_obligation() {
    let w = world().await;
    let (id, _, file) = board_with_thumbnail(&w).await;
    w.files
        .retire_fails
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let handler = BoardsPrivacy::new(w.deps.clone());
    let p = pcx(&w.fx, LegalHolds::empty());
    let report = handler
        .erase(&p, &subject(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert!(
        format!("{report:?}").contains("files cleanup pending"),
        "{report:?}"
    );
    assert_eq!(obligations(&w.fx, id).await.len(), 1);
    assert_eq!(obligations(&w.fx, id).await[0].0, file);
}

#[tokio::test]
async fn p6_a_retried_erasure_settles_what_a_crashed_one_committed() {
    let w = world().await;
    let (id, _, file) = board_with_thumbnail(&w).await;
    let request = Uuid::now_v7();
    let mut p = pcx(&w.fx, LegalHolds::empty());
    p.request = Some(request);
    let handler = BoardsPrivacy::new(w.deps.clone());

    // The first run commits the redaction, then its future is dropped in the Files call.
    w.files.retire_gate.arm();
    let first = {
        let handler = handler.clone();
        let p = p.clone();
        tokio::spawn(async move { handler.erase(&p, &subject(), EraseMode::Pseudonymize).await })
    };
    w.files.retire_gate.wait_entered().await;
    first.abort();
    let _ = first.await;
    w.files.retire_gate.disarm();
    assert_eq!(obligations(&w.fx, id).await, vec![(file, Some(request))]);

    // The retry finds no text of the subject any more, yet reports the obligation pending while
    // Files fails, and settles it once Files is back, before any housekeeping run.
    w.files
        .retire_fails
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let report = handler
        .erase(&p, &subject(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert!(
        format!("{report:?}").contains("files cleanup pending"),
        "{report:?}"
    );
    assert_eq!(obligations(&w.fx, id).await.len(), 1);

    w.files
        .retire_fails
        .store(false, std::sync::atomic::Ordering::SeqCst);
    handler
        .erase(&p, &subject(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert!(obligations(&w.fx, id).await.is_empty());
    assert_eq!(w.files.retired(), vec![file]);
}

#[tokio::test]
async fn p7_a_hold_placed_after_the_redaction_stops_the_retried_settlement() {
    let w = world().await;
    let (id, _, file) = board_with_thumbnail(&w).await;
    let request = Uuid::now_v7();
    let mut p = pcx(&w.fx, LegalHolds::empty());
    p.request = Some(request);
    let handler = BoardsPrivacy::new(w.deps.clone());

    // The first run commits the redaction and the obligation, then dies in the Files call.
    w.files.retire_gate.arm();
    let first = {
        let handler = handler.clone();
        let p = p.clone();
        tokio::spawn(async move { handler.erase(&p, &subject(), EraseMode::Pseudonymize).await })
    };
    w.files.retire_gate.wait_entered().await;
    first.abort();
    let _ = first.await;
    w.files.retire_gate.disarm();
    let calls_before = w.files.retired().len();
    assert_eq!(obligations(&w.fx, id).await, vec![(file, Some(request))]);

    // A legal hold is placed on the board, then the same request is retried.
    let mut held = pcx(&w.fx, LegalHolds::new([id]));
    held.request = Some(request);
    let report = handler
        .erase(&held, &subject(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(
        w.files.retired().len(),
        calls_before,
        "no Files call is made for a held board"
    );
    assert_eq!(obligations(&w.fx, id).await, vec![(file, Some(request))]);
    assert!(format!("{report:?}").contains("legal hold"), "{report:?}");
}
