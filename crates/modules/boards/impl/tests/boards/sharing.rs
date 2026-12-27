//! Members and sharing (plan BD1b task 4): the ACL mirror to `graph.entity` and the
//! `boards.board.shared` event are written in the same transaction as every ACL-changing write.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_boards_api::{
    AddBoardMember, BoardMemberPatch, BoardPatch, BoardRole, BoardVisibility, BoardsError,
    CreateBoard,
};

use crate::support::{Fx, user};

const MAYA: u128 = 2;
const NOOR: u128 = 3;
const OMAR: u128 = 4;

fn add(n: u128, role: BoardRole) -> AddBoardMember {
    AddBoardMember {
        principal: user(n).as_uuid(),
        role,
    }
}

async fn restricted(fx: &Fx) -> wrapt_boards_api::BoardRecord {
    let cx = fx.cx_of(MAYA).await;
    fx.service
        .create(
            &cx,
            CreateBoard {
                title: Some("Team board".to_owned()),
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap()
}

fn sorted(mut ids: Vec<Uuid>) -> Vec<Uuid> {
    ids.sort_unstable();
    ids
}

#[tokio::test]
async fn every_acl_change_updates_the_entity_and_writes_one_shared_event() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = restricted(&fx).await;
    let id = board.id.as_uuid();
    let shared = |reason: &'static str| {
        let fx = &fx;
        async move {
            let events = fx.events_of("boards.board.shared").await;
            events
                .iter()
                .filter(|e| e["payload"]["reason"] == reason)
                .count()
        }
    };
    assert_eq!(shared("created").await, 1);
    fx.assert_mirrored(id).await;

    fx.service
        .add_member(&cx, &board.key, add(NOOR, BoardRole::Viewer))
        .await
        .unwrap();
    fx.assert_mirrored(id).await;
    assert_eq!(
        sorted(fx.entity(id).await.2),
        sorted(vec![user(MAYA).as_uuid(), user(NOOR).as_uuid()])
    );
    assert_eq!(shared("member_added").await, 1);

    let changed = fx
        .service
        .update_member(
            &cx,
            &board.key,
            user(NOOR).as_uuid(),
            BoardMemberPatch {
                role: BoardRole::Editor,
            },
        )
        .await
        .unwrap();
    assert_eq!(changed.role, BoardRole::Editor);
    assert_eq!(shared("member_changed").await, 1);

    fx.service
        .update(
            &cx,
            &board.key,
            BoardPatch {
                visibility: Some(BoardVisibility::Org),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    fx.assert_mirrored(id).await;
    assert_eq!(fx.entity(id).await.1, "org");
    assert_eq!(shared("visibility").await, 1);

    fx.service
        .update(
            &cx,
            &board.key,
            BoardPatch {
                org_role: Some(BoardRole::Viewer),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(shared("org_role").await, 1);

    fx.service
        .remove_member(&cx, &board.key, user(NOOR).as_uuid())
        .await
        .unwrap();
    fx.assert_mirrored(id).await;
    assert_eq!(fx.entity(id).await.2, vec![user(MAYA).as_uuid()]);
    assert_eq!(shared("member_removed").await, 1);

    // Archive, delete and restore are ACL-relevant too (the graph state changes for readers).
    fx.service.archive(&cx, &board.key, None).await.unwrap();
    fx.service.unarchive(&cx, &board.key, None).await.unwrap();
    fx.service.delete(&cx, &board.key, None).await.unwrap();
    fx.service.restore(&cx, &board.key).await.unwrap();
    for reason in ["archived", "unarchived", "deleted", "restored"] {
        assert_eq!(shared(reason).await, 1, "{reason}");
    }

    // The payload carries the access state after the change; the envelope the ACL snapshot.
    let last = fx.events_of("boards.board.shared").await.pop().unwrap();
    assert_eq!(last["payload"]["visibility"], "org");
    assert_eq!(last["payload"]["org_role"], "viewer");
    assert_eq!(last["payload"]["members"].as_array().unwrap().len(), 1);
    assert_eq!(last["acl"]["visibility"], "org");
    assert_eq!(last["subject_ref"], "B-1");
}

#[tokio::test]
async fn a_failed_event_rolls_the_member_row_and_the_acl_mirror_back() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = restricted(&fx).await;
    let id = board.id.as_uuid();
    // Make the shared event of an added member fail inside the transaction.
    sqlx::raw_sql(
        "CREATE FUNCTION public.refuse_shared() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF NEW.type = 'boards.board.shared' AND NEW.payload->>'reason' = 'member_added' THEN
             RAISE EXCEPTION 'refused for the test';
           END IF;
           RETURN NEW;
         END $$;
         CREATE TRIGGER refuse_shared BEFORE INSERT ON events.outbox
           FOR EACH ROW EXECUTE FUNCTION public.refuse_shared();",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let error = fx
        .service
        .add_member(&cx, &board.key, add(NOOR, BoardRole::Editor))
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::Unavailable);
    let members = fx.service.members(&cx, &board.key).await.unwrap();
    assert_eq!(members.len(), 1, "no member row survived");
    assert_eq!(fx.entity(id).await.2, vec![user(MAYA).as_uuid()]);
    fx.assert_mirrored(id).await;
    let after = fx.service.get(&cx, &board.key).await.unwrap();
    assert_eq!(after.version, board.version, "the version did not move");
}

#[tokio::test]
async fn a_member_gains_and_loses_access_with_the_row() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let board = restricted(&fx).await;
    assert_eq!(
        fx.service.get(&noor, &board.key).await.unwrap_err(),
        BoardsError::NotFound
    );
    fx.service
        .add_member(&maya, &board.key, add(NOOR, BoardRole::Commenter))
        .await
        .unwrap();
    // Noor's principal comes from identity; a fresh one holds the user id, which is the row.
    let noor = fx.cx_of(NOOR).await;
    assert_eq!(
        fx.service.get(&noor, &board.key).await.unwrap().my_role,
        Some(BoardRole::Commenter)
    );
    let listed = fx
        .service
        .list(&noor, wrapt_boards_api::ListBoards::default())
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    fx.service
        .remove_member(&maya, &board.key, user(NOOR).as_uuid())
        .await
        .unwrap();
    assert_eq!(
        fx.service.get(&noor, &board.key).await.unwrap_err(),
        BoardsError::NotFound
    );
}

#[tokio::test]
async fn member_input_is_checked() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let board = restricted(&fx).await;
    // Unknown user, a duplicate row, the owner as a member, the system user.
    let unknown = fx
        .service
        .add_member(
            &maya,
            &board.key,
            AddBoardMember {
                principal: Uuid::now_v7(),
                role: BoardRole::Viewer,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(unknown, BoardsError::Invalid(_)), "{unknown:?}");
    fx.service
        .add_member(&maya, &board.key, add(NOOR, BoardRole::Viewer))
        .await
        .unwrap();
    let duplicate = fx
        .service
        .add_member(&maya, &board.key, add(NOOR, BoardRole::Editor))
        .await
        .unwrap_err();
    assert!(
        matches!(duplicate, BoardsError::Conflict(_)),
        "{duplicate:?}"
    );
    let owner = fx
        .service
        .add_member(&maya, &board.key, add(MAYA, BoardRole::Viewer))
        .await
        .unwrap_err();
    assert!(matches!(owner, BoardsError::Conflict(_)), "{owner:?}");
    // Changing a role to the same role is a no-op; a row that is not there is not found.
    let same = fx
        .service
        .update_member(
            &maya,
            &board.key,
            user(NOOR).as_uuid(),
            BoardMemberPatch {
                role: BoardRole::Viewer,
            },
        )
        .await
        .unwrap();
    assert_eq!(same.role, BoardRole::Viewer);
    assert_eq!(
        fx.service
            .update_member(
                &maya,
                &board.key,
                user(OMAR).as_uuid(),
                BoardMemberPatch {
                    role: BoardRole::Viewer,
                },
            )
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    // The member list names every row, owner first.
    let members = fx.service.members(&maya, &board.key).await.unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].role, BoardRole::Owner);
}
