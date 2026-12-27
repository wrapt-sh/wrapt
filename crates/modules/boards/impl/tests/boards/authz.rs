//! Authorization through the service (ADR-0009, plan BD1b task 4): the four board roles, org
//! against restricted boards, guests, the agent ceiling, data classes and token scopes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_boards_api::{
    AddBoardMember, AgentPolicy, BoardMemberPatch, BoardPatch, BoardRecord, BoardRole,
    BoardVisibility, BoardsError, CreateBoard,
};

use crate::support::{ADMIN, Fx, GUEST, user};

const OWNER: u128 = 2;
const VIEWER: u128 = 3;
const COMMENTER: u128 = 4;
const EDITOR: u128 = 5;
const OUTSIDER: u128 = 6;

/// A restricted board owned by OWNER with one member per role.
async fn restricted(fx: &Fx) -> BoardRecord {
    let cx = fx.cx_of(OWNER).await;
    let board = fx
        .service
        .create(
            &cx,
            CreateBoard {
                title: Some("Fictional roadmap".to_owned()),
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    for (n, role) in [
        (VIEWER, BoardRole::Viewer),
        (COMMENTER, BoardRole::Commenter),
        (EDITOR, BoardRole::Editor),
    ] {
        fx.service
            .add_member(
                &cx,
                &board.key,
                AddBoardMember {
                    principal: user(n).as_uuid(),
                    role,
                },
            )
            .await
            .unwrap();
    }
    board
}

fn rename(title: &str) -> BoardPatch {
    BoardPatch {
        title: Some(title.to_owned()),
        ..BoardPatch::default()
    }
}

#[tokio::test]
async fn every_role_reads_and_a_stranger_finds_nothing() {
    let fx = Fx::new().await;
    let board = restricted(&fx).await;
    for (n, role) in [
        (OWNER, BoardRole::Owner),
        (VIEWER, BoardRole::Viewer),
        (COMMENTER, BoardRole::Commenter),
        (EDITOR, BoardRole::Editor),
    ] {
        let cx = fx.cx_of(n).await;
        let got = fx.service.get(&cx, &board.key).await.unwrap();
        assert_eq!(got.my_role, Some(role), "user {n}");
    }
    // Neither another member nor an organisation admin sees a restricted board they are not on.
    for n in [OUTSIDER, ADMIN] {
        let cx = fx.cx_of(n).await;
        assert_eq!(
            fx.service.get(&cx, &board.key).await.unwrap_err(),
            BoardsError::NotFound,
            "user {n}"
        );
    }
}

#[tokio::test]
async fn only_editors_and_owners_change_the_title_and_save_versions() {
    let fx = Fx::new().await;
    let board = restricted(&fx).await;
    for (n, allowed) in [
        (VIEWER, false),
        (COMMENTER, false),
        (EDITOR, true),
        (OWNER, true),
    ] {
        let cx = fx.cx_of(n).await;
        let renamed = fx
            .service
            .update(&cx, &board.key, rename(&format!("By {n}")), None)
            .await;
        let saved = fx
            .service
            .create_version(&cx, &board.key, "Checkpoint")
            .await;
        if allowed {
            assert_eq!(renamed.unwrap().title, format!("By {n}"));
            assert!(saved.is_ok(), "user {n}");
        } else {
            assert_eq!(renamed.unwrap_err(), BoardsError::Forbidden, "user {n}");
            assert_eq!(saved.unwrap_err(), BoardsError::Forbidden, "user {n}");
        }
    }
}

#[tokio::test]
async fn only_the_owner_shares_archives_and_deletes() {
    let fx = Fx::new().await;
    let board = restricted(&fx).await;
    let sharing = BoardPatch {
        org_role: Some(BoardRole::Viewer),
        ..BoardPatch::default()
    };
    for n in [VIEWER, COMMENTER, EDITOR] {
        let cx = fx.cx_of(n).await;
        let key = &board.key;
        assert_eq!(
            fx.service
                .update(&cx, key, sharing.clone(), None)
                .await
                .unwrap_err(),
            BoardsError::Forbidden
        );
        assert_eq!(
            fx.service
                .add_member(
                    &cx,
                    key,
                    AddBoardMember {
                        principal: user(OUTSIDER).as_uuid(),
                        role: BoardRole::Viewer,
                    }
                )
                .await
                .unwrap_err(),
            BoardsError::Forbidden
        );
        assert_eq!(
            fx.service
                .update_member(
                    &cx,
                    key,
                    user(VIEWER).as_uuid(),
                    BoardMemberPatch {
                        role: BoardRole::Editor
                    }
                )
                .await
                .unwrap_err(),
            BoardsError::Forbidden
        );
        assert_eq!(
            fx.service.archive(&cx, key, None).await.unwrap_err(),
            BoardsError::Forbidden
        );
        assert_eq!(
            fx.service.delete(&cx, key, None).await.unwrap_err(),
            BoardsError::Forbidden
        );
    }
    let cx = fx.cx_of(OWNER).await;
    fx.service
        .update(&cx, &board.key, sharing, None)
        .await
        .unwrap();
    fx.service.archive(&cx, &board.key, None).await.unwrap();
    fx.service.unarchive(&cx, &board.key, None).await.unwrap();
    fx.service.delete(&cx, &board.key, None).await.unwrap();
}

#[tokio::test]
async fn a_member_may_leave_but_not_remove_others() {
    let fx = Fx::new().await;
    let board = restricted(&fx).await;
    let editor = fx.cx_of(EDITOR).await;
    assert_eq!(
        fx.service
            .remove_member(&editor, &board.key, user(VIEWER).as_uuid())
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    fx.service
        .remove_member(&editor, &board.key, user(EDITOR).as_uuid())
        .await
        .unwrap();
    assert_eq!(
        fx.service.get(&editor, &board.key).await.unwrap_err(),
        BoardsError::NotFound
    );
    // The owner stays: its row cannot be removed or lowered.
    let owner = fx.cx_of(OWNER).await;
    for result in [
        fx.service
            .remove_member(&owner, &board.key, user(OWNER).as_uuid())
            .await,
        fx.service
            .update_member(
                &owner,
                &board.key,
                user(OWNER).as_uuid(),
                BoardMemberPatch {
                    role: BoardRole::Viewer,
                },
            )
            .await
            .map(|_| ()),
    ] {
        assert!(matches!(result.unwrap_err(), BoardsError::Conflict(_)));
    }
}

#[tokio::test]
async fn an_org_board_gives_everyone_its_org_role_and_admins_own_it() {
    let fx = Fx::new().await;
    let board = fx.board(OWNER, "Fictional retro").await;
    assert_eq!(board.visibility, BoardVisibility::Org);
    assert_eq!(board.org_role, BoardRole::Editor);
    let owner = fx.cx_of(OWNER).await;
    for (org_role, rename_allowed) in [
        (BoardRole::Viewer, false),
        (BoardRole::Commenter, false),
        (BoardRole::Editor, true),
    ] {
        fx.service
            .update(
                &owner,
                &board.key,
                BoardPatch {
                    org_role: Some(org_role),
                    ..BoardPatch::default()
                },
                None,
            )
            .await
            .unwrap();
        let other = fx.cx_of(OUTSIDER).await;
        let got = fx.service.get(&other, &board.key).await.unwrap();
        assert_eq!(got.my_role, Some(org_role));
        let result = fx
            .service
            .update(&other, &board.key, rename("Hijacked"), None)
            .await;
        assert_eq!(result.is_ok(), rename_allowed, "{org_role:?}");
        // Whatever the org role, a plain member never deletes.
        assert_eq!(
            fx.service
                .delete(&other, &board.key, None)
                .await
                .unwrap_err(),
            BoardsError::Forbidden
        );
    }
    // An organisation admin manages an org board.
    let admin = fx.cx_of(ADMIN).await;
    assert_eq!(
        fx.service.get(&admin, &board.key).await.unwrap().my_role,
        Some(BoardRole::Owner)
    );
    fx.service.delete(&admin, &board.key, None).await.unwrap();
}

#[tokio::test]
async fn guests_see_nothing_and_cannot_be_members() {
    let fx = Fx::new().await;
    let org = fx.board(OWNER, "Fictional org board").await;
    let guest = fx.cx_of(GUEST).await;
    assert_eq!(
        fx.service.get(&guest, &org.key).await.unwrap_err(),
        BoardsError::NotFound
    );
    let listed = fx
        .service
        .list(&guest, wrapt_boards_api::ListBoards::default())
        .await
        .unwrap();
    assert!(listed.items.is_empty());
    assert_eq!(
        fx.service
            .create(&guest, CreateBoard::default())
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    let owner = fx.cx_of(OWNER).await;
    let error = fx
        .service
        .add_member(
            &owner,
            &org.key,
            AddBoardMember {
                principal: user(GUEST).as_uuid(),
                role: BoardRole::Viewer,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
}

#[tokio::test]
async fn agents_edit_the_title_but_never_delete_archive_or_share() {
    let fx = Fx::new().await;
    let board = fx.board(OWNER, "Fictional plan").await;
    let agent = fx.agent_cx(OWNER);
    let key = &board.key;
    // The agent reads and renames like its person.
    assert!(fx.service.get(&agent, key).await.is_ok());
    assert_eq!(
        fx.service
            .update(&agent, key, rename("By agent"), Some(board.version))
            .await
            .unwrap()
            .title,
        "By agent"
    );
    // The ceiling: no delete, archive, restore, share, member change.
    assert_eq!(
        fx.service.delete(&agent, key, None).await.unwrap_err(),
        BoardsError::Forbidden
    );
    assert_eq!(
        fx.service.archive(&agent, key, None).await.unwrap_err(),
        BoardsError::Forbidden
    );
    assert_eq!(
        fx.service
            .update(
                &agent,
                key,
                BoardPatch {
                    visibility: Some(BoardVisibility::Restricted),
                    ..BoardPatch::default()
                },
                None
            )
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    assert_eq!(
        fx.service
            .add_member(
                &agent,
                key,
                AddBoardMember {
                    principal: user(VIEWER).as_uuid(),
                    role: BoardRole::Viewer
                }
            )
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    assert_eq!(
        fx.service
            .delete_version(&agent, key, uuid::Uuid::now_v7())
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    // An agent whose grant holds writes for review never writes through REST.
    let review = fx.agent_cx_review(OWNER);
    assert!(matches!(
        fx.service
            .update(&review, key, rename("Held"), None)
            .await
            .unwrap_err(),
        BoardsError::Denied(_)
    ));
    // A board that is review-only or read-only for agents refuses their direct writes.
    let owner = fx.cx_of(OWNER).await;
    for policy in [AgentPolicy::Review, AgentPolicy::ReadOnly] {
        fx.service
            .update(
                &owner,
                key,
                BoardPatch {
                    agent_policy: Some(policy),
                    ..BoardPatch::default()
                },
                None,
            )
            .await
            .unwrap();
        let error = fx
            .service
            .update(&agent, key, rename("Nope"), None)
            .await
            .unwrap_err();
        assert!(
            matches!(error, BoardsError::Denied(_)),
            "{policy:?}: {error:?}"
        );
        assert!(fx.service.get(&agent, key).await.is_ok());
    }
}

#[tokio::test]
async fn a_data_class_hides_the_board_from_people_without_it() {
    use wrapt_core::principal::{DataClass, DataClassSet};
    let fx = Fx::new().await;
    let board = fx.board(OWNER, "Fictional payroll").await;
    let owner = fx.cx_of(OWNER).await;
    // The owner cannot set a class they do not hold.
    let patch = BoardPatch {
        data_class: Some(Some("crm.pii".to_owned())),
        ..BoardPatch::default()
    };
    assert_eq!(
        fx.service
            .update(&owner, &board.key, patch.clone(), None)
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    let classed = fx.cx(owner
        .principal()
        .clone()
        .with_data_classes(DataClassSet::from_iter([DataClass::CrmPii])));
    let updated = fx
        .service
        .update(&classed, &board.key, patch, None)
        .await
        .unwrap();
    assert_eq!(updated.data_class.as_deref(), Some("crm.pii"));
    fx.assert_mirrored(board.id.as_uuid()).await;
    // Without the class the board does not exist for the caller, even on an org board.
    let other = fx.cx_of(OUTSIDER).await;
    assert_eq!(
        fx.service.get(&other, &board.key).await.unwrap_err(),
        BoardsError::NotFound
    );
    let listed = fx
        .service
        .list(&other, wrapt_boards_api::ListBoards::default())
        .await
        .unwrap();
    assert!(listed.items.is_empty());
    // The graph entity carries the class, so an org-level search post-filter hides it too.
    assert_eq!(
        fx.entity(board.id.as_uuid()).await.3.as_deref(),
        Some("crm.pii")
    );
}

#[tokio::test]
async fn token_scopes_narrow_what_the_person_may_do() {
    let fx = Fx::new().await;
    let board = fx.board(OWNER, "Fictional scoped board").await;
    let read_only = fx.pat_cx(OWNER, &["boards:read"]);
    assert!(fx.service.get(&read_only, &board.key).await.is_ok());
    assert_eq!(
        fx.service
            .update(&read_only, &board.key, rename("No"), None)
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    assert_eq!(
        fx.service
            .create(&read_only, CreateBoard::default())
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    let other_module = fx.pat_cx(OWNER, &["tasks:read", "tasks:write"]);
    assert_eq!(
        fx.service.get(&other_module, &board.key).await.unwrap_err(),
        BoardsError::NotFound
    );
    let writer = fx.pat_cx(OWNER, &["boards:read", "boards:write"]);
    assert!(
        fx.service
            .update(&writer, &board.key, rename("Yes"), None)
            .await
            .is_ok()
    );
}

#[allow(dead_code)]
fn _unused(_: &BoardRecord) {}

/// BRD-FR-04: deleting a board is the owner's. An editor never deletes (on an org or a
/// restricted board), an organisation admin deletes an `org` board, and an admin without a member
/// row on a `restricted` board cannot even see it.
#[tokio::test]
async fn delete_is_for_the_owner_and_org_admins_only() {
    let fx = Fx::new().await;
    let editor = fx.cx_of(EDITOR).await;
    // An editor of an org board.
    let org = fx.board(OWNER, "Fictional org board").await;
    assert_eq!(org.org_role, BoardRole::Editor);
    assert_eq!(
        fx.service
            .delete(&editor, &org.key, None)
            .await
            .unwrap_err(),
        BoardsError::Forbidden,
        "an editor of an org board"
    );
    // An editor member of a restricted board.
    let restricted = restricted(&fx).await;
    assert_eq!(
        fx.service
            .delete(&editor, &restricted.key, None)
            .await
            .unwrap_err(),
        BoardsError::Forbidden,
        "an editor member of a restricted board"
    );
    // An admin with no row on a restricted board does not find it, so cannot delete it.
    let admin = fx.cx_of(ADMIN).await;
    assert!(
        fx.service
            .delete(&admin, &restricted.key, None)
            .await
            .is_err(),
        "an admin without a member row"
    );
    let owner = fx.cx_of(OWNER).await;
    assert!(
        fx.service
            .get(&owner, &restricted.key)
            .await
            .unwrap()
            .deleted_at
            .is_none(),
        "the restricted board is still there"
    );
    // The owner and an org admin delete.
    fx.service
        .delete(&owner, &restricted.key, None)
        .await
        .unwrap();
    fx.service.delete(&admin, &org.key, None).await.unwrap();
}
