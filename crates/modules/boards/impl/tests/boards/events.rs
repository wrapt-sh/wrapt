//! The module's events and the kill switch.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_boards_api::{BoardPatch, BoardsError, CreateBoard, ListBoards};

use crate::support::Fx;

const MAYA: u128 = 2;

#[tokio::test]
async fn the_event_catalog_lists_the_adr_events() {
    let fx = Fx::new().await;
    let catalog = fx.events.catalog();
    let types: Vec<&str> = catalog
        .iter()
        .filter(|e| e.event_type.starts_with("boards."))
        .map(|e| &*e.event_type)
        .collect();
    for expected in [
        "boards.board.created",
        "boards.board.renamed",
        "boards.board.shared",
        "boards.board.archived",
        "boards.board.restored",
        "boards.board.deleted",
        "boards.board.moved",
    ] {
        assert!(types.contains(&expected), "{expected} in {types:?}");
    }
}

#[tokio::test]
async fn created_events_carry_a_snapshot_and_the_actor() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Plan").await;
    let created = fx.events_of("boards.board.created").await;
    assert_eq!(created.len(), 1);
    let e = &created[0];
    assert_eq!(e["subject_ref"], "B-1");
    assert_eq!(e["subject_id"], board.id.as_uuid().to_string());
    assert_eq!(e["module"], "boards");
    assert_eq!(e["payload"]["title"], "Plan");
    assert_eq!(e["payload"]["number"], 1);
    assert_eq!(e["acl"]["visibility"], "org");
    assert!(
        e["payload"].get("description").is_none(),
        "no content in payloads"
    );
}

#[tokio::test]
async fn the_kill_switch_turns_every_call_into_service_unavailable() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Plan").await;
    fx.gate(false).await;
    assert_eq!(
        fx.service.get(&cx, &board.key).await.unwrap_err(),
        BoardsError::Disabled
    );
    assert_eq!(
        fx.service
            .list(&cx, ListBoards::default())
            .await
            .unwrap_err(),
        BoardsError::Disabled
    );
    assert_eq!(
        fx.service
            .create(&cx, CreateBoard::default())
            .await
            .unwrap_err(),
        BoardsError::Disabled
    );
    assert_eq!(
        fx.service
            .update(&cx, &board.key, BoardPatch::default(), None)
            .await
            .unwrap_err(),
        BoardsError::Disabled
    );
    assert_eq!(
        fx.service.versions(&cx, &board.key).await.unwrap_err(),
        BoardsError::Disabled
    );
    // Jobs keep running while it is off (housekeeping purges).
    let report = fx.run_job("boards.housekeeping").await;
    assert_eq!(report.completed, 1, "{report:?}");
    fx.gate(true).await;
    assert!(fx.service.get(&cx, &board.key).await.is_ok());
}
