//! Every write path of Boards asks the project registry whether the board's project is archived
//! before its transaction opens, and reads the user directory before it too: on a pool of one
//! connection none of them may need a second connection while it holds one.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::sync::Arc;

use serde_json::json;
use wrapt_boards::{LateBoards, attachment_policy};
use wrapt_boards_api::{
    AddBoardMember, AgentBatch, AgentWriteOptions, BoardPatch, BoardRecord, BoardRole,
    BoardVisibility, BoardsAgent, BoardsError, CreateBoard, SaveAsTemplate,
};
use wrapt_files_api::{
    AttachmentAction, AttachmentPolicy, Owner, PolicyDenial, Purpose, UploadFacts,
};

use crate::support::{Fx, user};

const MAYA: u128 = 2;
const NOOR: u128 = 3;

async fn board_in(fx: &Fx, project: &str, visibility: BoardVisibility) -> BoardRecord {
    let cx = fx.cx_of(MAYA).await;
    fx.service
        .create(
            &cx,
            CreateBoard {
                title: Some("Fictional retro".to_owned()),
                project: Some(project.to_owned()),
                visibility: Some(visibility),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap()
}

fn sticky(text: &str) -> AgentBatch {
    serde_json::from_value(json!({"items": [{"t": "sticky", "x": 0.0, "y": 0.0, "text": text}]}))
        .unwrap()
}

fn owner_of(board: &BoardRecord) -> Owner {
    Owner {
        id: board.id.as_uuid(),
        reference: board.key.parse().unwrap(),
        module: "boards".to_owned(),
        visibility: wrapt_authz::Visibility::Org,
        acl_principals: Vec::new(),
        data_class: None,
    }
}

fn upload() -> AttachmentAction {
    AttachmentAction::Upload(UploadFacts {
        purpose: Purpose::Image,
        size: 1_000,
        content_type: "image/png".to_owned(),
        filename: "fictional.png".to_owned(),
        verified: false,
    })
}

#[tokio::test]
async fn board_writes_need_one_connection_at_a_time() {
    let fx = Fx::new().await;
    fx.pproject("Alpha").await;
    let board = board_in(&fx, "alpha", BoardVisibility::Restricted).await;
    let svc = wrapt_boards::service(fx.pool_of_one());
    let cx = fx.cx_of(MAYA).await;
    let rename = BoardPatch {
        title: Some("Renamed".to_owned()),
        ..BoardPatch::default()
    };
    svc.update(&cx, &board.key, rename, None).await.unwrap();
    let copy = svc
        .duplicate(&cx, &board.key, wrapt_boards_api::DuplicateBoard::default())
        .await
        .unwrap();
    svc.archive(&cx, &copy.key, None).await.unwrap();
    svc.unarchive(&cx, &copy.key, None).await.unwrap();
    svc.delete(&cx, &copy.key, None).await.unwrap();
    svc.restore(&cx, &copy.key).await.unwrap();
}

#[tokio::test]
async fn sharing_needs_one_connection_at_a_time() {
    let fx = Fx::new().await;
    fx.pproject("Alpha").await;
    let board = board_in(&fx, "alpha", BoardVisibility::Restricted).await;
    let svc = wrapt_boards::service(fx.pool_of_one());
    let cx = fx.cx_of(MAYA).await;
    svc.add_member(
        &cx,
        &board.key,
        AddBoardMember {
            principal: user(NOOR).as_uuid(),
            role: BoardRole::Editor,
        },
    )
    .await
    .unwrap();
    svc.update_member(
        &cx,
        &board.key,
        user(NOOR).as_uuid(),
        wrapt_boards_api::BoardMemberPatch {
            role: BoardRole::Viewer,
        },
    )
    .await
    .unwrap();
    svc.remove_member(&cx, &board.key, user(NOOR).as_uuid())
        .await
        .unwrap();
}

#[tokio::test]
async fn versions_need_one_connection_at_a_time() {
    let fx = Fx::new().await;
    fx.pproject("Alpha").await;
    let board = board_in(&fx, "alpha", BoardVisibility::Org).await;
    let svc = wrapt_boards::service(fx.pool_of_one());
    let cx = fx.cx_of(MAYA).await;
    let version = svc.create_version(&cx, &board.key, "First").await.unwrap();
    svc.restore_version(&cx, &board.key, version.id)
        .await
        .unwrap();
    svc.delete_version(&cx, &board.key, version.id)
        .await
        .unwrap();
}

#[tokio::test]
async fn saving_a_template_needs_one_connection_at_a_time() {
    let fx = Fx::new().await;
    fx.pproject("Alpha").await;
    let board = board_in(&fx, "alpha", BoardVisibility::Org).await;
    let svc = wrapt_boards::service(fx.pool_of_one());
    let cx = fx.cx_of(MAYA).await;
    svc.save_as_template(&cx, &board.key, SaveAsTemplate::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn setting_a_thumbnail_needs_one_connection_at_a_time() {
    let fx = Fx::new().await;
    fx.pproject("Alpha").await;
    let board = board_in(&fx, "alpha", BoardVisibility::Org).await;
    let svc = wrapt_boards::service(fx.pool_of_one());
    let cx = fx.cx_of(MAYA).await;
    let file = uuid::Uuid::now_v7();
    let saved = svc.set_thumbnail(&cx, &board.key, file).await.unwrap();
    assert_eq!(saved.key, board.key);
}

#[tokio::test]
async fn the_attachment_policy_needs_one_connection_at_a_time() {
    let fx = Fx::new().await;
    fx.pproject("Alpha").await;
    let board = board_in(&fx, "alpha", BoardVisibility::Org).await;
    let late = LateBoards::new();
    late.set(fx.pool_of_one());
    let policy: Arc<dyn AttachmentPolicy> = attachment_policy(late);
    let cx = fx.cx_of(MAYA).await;
    assert_eq!(
        policy.authorize(&cx, &owner_of(&board), upload()).await,
        Ok(())
    );
}

#[tokio::test]
async fn the_agent_write_path_needs_one_connection_at_a_time() {
    let fx = Fx::new().await;
    fx.pproject("Alpha").await;
    let board = board_in(&fx, "alpha", BoardVisibility::Org).await;
    let agent: Arc<dyn BoardsAgent> = wrapt_boards::boards_agent(fx.pool_of_one());
    let cx = fx.cx_of(MAYA).await;
    agent
        .add_items(&cx, &board.key, sticky("One"), AgentWriteOptions::default())
        .await
        .unwrap();
}

/// An archived project still refuses every write family, through the pool of one connection.
#[tokio::test]
async fn an_archived_project_still_refuses_writes_on_a_pool_of_one() {
    let fx = Fx::new().await;
    let alpha = fx.pproject("Alpha").await;
    let board = board_in(&fx, "alpha", BoardVisibility::Org).await;
    fx.projects.archive(alpha);
    let deps = fx.pool_of_one();
    let svc = wrapt_boards::service(deps.clone());
    let cx = fx.cx_of(MAYA).await;
    assert_eq!(
        svc.update(
            &cx,
            &board.key,
            BoardPatch {
                title: Some("X".to_owned()),
                ..BoardPatch::default()
            },
            None
        )
        .await
        .unwrap_err(),
        BoardsError::ProjectArchived
    );
    assert_eq!(
        svc.create_version(&cx, &board.key, "V").await.unwrap_err(),
        BoardsError::ProjectArchived
    );
    assert_eq!(
        svc.archive(&cx, &board.key, None).await.unwrap_err(),
        BoardsError::ProjectArchived
    );
    assert_eq!(
        svc.save_as_template(&cx, &board.key, SaveAsTemplate::default())
            .await
            .unwrap_err(),
        BoardsError::ProjectArchived
    );
    let late = LateBoards::new();
    late.set(deps);
    assert_eq!(
        attachment_policy(late)
            .authorize(&cx, &owner_of(&board), upload())
            .await,
        Err(PolicyDenial::Forbidden)
    );
    assert!(svc.get(&cx, &board.key).await.is_ok());
}
