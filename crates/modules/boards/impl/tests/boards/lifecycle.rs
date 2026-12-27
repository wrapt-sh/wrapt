//! Archive, trash, restore and purge (plan BD1b task 4; ADR-0003 archive against delete).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_boards_api::{BoardFilter, BoardPatch, BoardsError, ListBoards};
use wrapt_core::time::Clock;

use crate::support::Fx;

const MAYA: u128 = 2;
const NOOR: u128 = 3;

fn only(filter: BoardFilter) -> ListBoards {
    ListBoards {
        filter,
        ..ListBoards::default()
    }
}

async fn graph_state(fx: &Fx, id: Uuid) -> String {
    fx.entity(id).await.0
}

#[tokio::test]
async fn an_archived_board_stays_resolvable_and_leaves_the_default_list() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Plan").await;
    let id = board.id.as_uuid();
    let archived = fx.service.archive(&cx, &board.key, None).await.unwrap();
    assert!(archived.archived_at.is_some());
    assert_eq!(archived.version.get(), 2);
    assert_eq!(graph_state(&fx, id).await, "archived");
    // Resolvable by anyone who can read it, and listed under Archived only.
    let other = fx.cx_of(NOOR).await;
    assert!(fx.service.get(&other, &board.key).await.is_ok());
    assert!(
        fx.service
            .list(&cx, only(BoardFilter::All))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        fx.service
            .list(&cx, only(BoardFilter::Archived))
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    // It is read-only: edits wait for unarchive; archiving again changes nothing.
    let error = fx
        .service
        .update(
            &cx,
            &board.key,
            BoardPatch {
                title: Some("Nope".to_owned()),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Conflict(_)), "{error:?}");
    let again = fx.service.archive(&cx, &board.key, None).await.unwrap();
    assert_eq!(again.version, archived.version);
    assert_eq!(fx.events_of("boards.board.archived").await.len(), 1);

    let back = fx.service.unarchive(&cx, &board.key, None).await.unwrap();
    assert!(back.archived_at.is_none());
    assert_eq!(graph_state(&fx, id).await, "active");
    let restored = fx.events_of("boards.board.restored").await;
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0]["payload"]["from"], "archived");
    assert_eq!(
        fx.service
            .list(&cx, only(BoardFilter::All))
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    // Unarchiving a live board is a no-op.
    let same = fx.service.unarchive(&cx, &board.key, None).await.unwrap();
    assert_eq!(same.version, back.version);
}

#[tokio::test]
async fn a_deleted_board_is_hidden_listed_in_the_trash_and_restorable() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let other = fx.cx_of(NOOR).await;
    let board = fx.board(MAYA, "Plan").await;
    let id = board.id.as_uuid();
    fx.service
        .delete(&cx, &board.key, Some(board.version))
        .await
        .unwrap();
    assert_eq!(graph_state(&fx, id).await, "deleted");
    // Hidden from get and every list but the owner's trash.
    for who in [&cx, &other] {
        assert_eq!(
            fx.service.get(who, &board.key).await.unwrap_err(),
            BoardsError::NotFound
        );
    }
    assert!(
        fx.service
            .list(&cx, ListBoards::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let trash = fx
        .service
        .list(&cx, only(BoardFilter::Trash))
        .await
        .unwrap();
    assert_eq!(trash.items.len(), 1);
    assert!(trash.items[0].deleted_at.is_some());
    assert!(
        fx.service
            .list(&other, only(BoardFilter::Trash))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    // A second delete is a no-op for the owner and a stranger still finds nothing.
    fx.service.delete(&cx, &board.key, None).await.unwrap();
    assert_eq!(
        fx.service
            .delete(&other, &board.key, None)
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    assert_eq!(fx.events_of("boards.board.deleted").await.len(), 1);
    // Only the owner restores.
    assert_eq!(
        fx.service.restore(&other, &board.key).await.unwrap_err(),
        BoardsError::NotFound
    );
    let back = fx.service.restore(&cx, &board.key).await.unwrap();
    assert!(back.deleted_at.is_none());
    assert_eq!(graph_state(&fx, id).await, "active");
    assert!(fx.service.get(&other, &board.key).await.is_ok());
    let restored = fx.events_of("boards.board.restored").await;
    assert_eq!(restored.last().unwrap()["payload"]["from"], "deleted");
    // Restoring a live board changes nothing.
    assert_eq!(
        fx.service.restore(&cx, &board.key).await.unwrap().version,
        back.version
    );
}

#[tokio::test]
async fn deleting_an_archived_board_and_restoring_it_makes_it_live() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Plan").await;
    fx.service.archive(&cx, &board.key, None).await.unwrap();
    fx.service.delete(&cx, &board.key, None).await.unwrap();
    let back = fx.service.restore(&cx, &board.key).await.unwrap();
    assert!(back.archived_at.is_none() && back.deleted_at.is_none());
    assert_eq!(graph_state(&fx, board.id.as_uuid()).await, "active");
}

#[tokio::test]
async fn restore_is_refused_after_thirty_days() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Plan").await;
    fx.service.delete(&cx, &board.key, None).await.unwrap();
    fx.days(29);
    assert!(fx.service.restore(&cx, &board.key).await.is_ok());
    fx.service.delete(&cx, &board.key, None).await.unwrap();
    fx.days(31);
    let error = fx.service.restore(&cx, &board.key).await.unwrap_err();
    assert!(matches!(error, BoardsError::Conflict(_)), "{error:?}");
}

async fn rows(fx: &Fx, board: Uuid) -> i64 {
    let mut total = 0;
    for table in [
        "boards.board WHERE id",
        "boards.board_member WHERE board_id",
        "boards.version WHERE board_id",
        "boards.doc_update WHERE doc_id",
    ] {
        let sql = format!("SELECT count(*) FROM {table} = $1");
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(board)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        total += n;
    }
    total
}

#[tokio::test]
async fn the_sweeper_purges_boards_trashed_for_thirty_days() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let old = fx.board(MAYA, "Old").await;
    let recent = fx.board(MAYA, "Recent").await;
    let live = fx.board(MAYA, "Live").await;
    fx.service
        .create_version(&cx, &old.key, "Keep")
        .await
        .unwrap();
    fx.service.delete(&cx, &old.key, None).await.unwrap();
    fx.days(20);
    fx.service.delete(&cx, &recent.key, None).await.unwrap();
    fx.days(11);
    // `old` is 31 days in the trash, `recent` 11.
    let report = crate::support::expire(&fx, Default::default()).await;
    assert_eq!(report.total_deleted(), 1, "{report:?}");
    assert_eq!(
        rows(&fx, old.id.as_uuid()).await,
        0,
        "the board and its rows are gone"
    );
    assert!(rows(&fx, recent.id.as_uuid()).await > 0);
    assert!(rows(&fx, live.id.as_uuid()).await > 0);
    assert_eq!(graph_state(&fx, old.id.as_uuid()).await, "purged");
    assert_eq!(graph_state(&fx, recent.id.as_uuid()).await, "deleted");
    // A rerun does nothing, and later the recent one goes too.
    crate::support::expire(&fx, Default::default()).await;
    assert!(rows(&fx, recent.id.as_uuid()).await > 0);
    fx.days(20);
    crate::support::expire(&fx, Default::default()).await;
    assert_eq!(rows(&fx, recent.id.as_uuid()).await, 0);
    assert_eq!(graph_state(&fx, recent.id.as_uuid()).await, "purged");
    assert_eq!(
        fx.service.get(&cx, &old.key).await.unwrap_err(),
        BoardsError::NotFound
    );
}

#[tokio::test]
async fn an_erasure_purges_a_board_at_any_age_and_state_but_holds_are_kept() {
    let fx = Fx::new().await;
    let live = fx.board(MAYA, "Live").await;
    let held = fx.board(MAYA, "Held").await;
    let purged = wrapt_boards::purge_now(
        &fx.deps,
        &[live.id.as_uuid(), held.id.as_uuid()],
        &[held.id.as_uuid()],
    )
    .await
    .unwrap();
    assert_eq!(purged, 1);
    assert_eq!(rows(&fx, live.id.as_uuid()).await, 0);
    assert_eq!(graph_state(&fx, live.id.as_uuid()).await, "purged");
    assert!(rows(&fx, held.id.as_uuid()).await > 0);
    assert_eq!(graph_state(&fx, held.id.as_uuid()).await, "active");
}

#[tokio::test]
async fn a_held_board_survives_the_thirty_day_purge() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Held").await;
    fx.service.delete(&cx, &board.key, None).await.unwrap();
    fx.days(40);
    let cutoff = wrapt_core::time::Timestamp::from_jiff(
        fx.clock.now().as_jiff() - jiff::SignedDuration::from_hours(24 * 30),
    );
    let n = wrapt_boards::purge_due(&fx.deps, cutoff, &[board.id.as_uuid()])
        .await
        .unwrap();
    assert_eq!(n, 0);
    assert!(rows(&fx, board.id.as_uuid()).await > 0);
    let n = wrapt_boards::purge_due(&fx.deps, cutoff, &[])
        .await
        .unwrap();
    assert_eq!(n, 1);
}
