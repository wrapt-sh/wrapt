//! Who may open and edit a board's document: the verdicts of the batch check and the check
//! inside the leader's transaction, over organisation and restricted boards (ADR-0101 sections 1
//! and 3, ADR-0009).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use uuid::Uuid;
use wrapt_collab::{
    AccessEvent, AuthzError, ClosedReason, CollabAuthority, DocAccess, Need, Verdict,
};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, SystemClock};
use wrapt_db::Tx;

use crate::collab::support::{Fixture, OWNER, READER, STRANGER, WRITER, principal, user};

async fn verdict(f: &Fixture, who: &Principal, board: Uuid) -> Option<Verdict> {
    f.authority()
        .verdicts(who, &[board])
        .await
        .unwrap()
        .remove(&board)
}

fn open(role: &str, may_write: bool) -> Option<Verdict> {
    Some(Verdict::Open(DocAccess {
        role: role.to_owned(),
        may_write,
        scope: None,
    }))
}

fn as_role(n: u128, role: Role) -> Principal {
    Principal::new(UserId::from_uuid(user(n)), role, PrincipalKind::Session)
}

#[tokio::test]
async fn an_organisation_board_gives_every_member_its_org_role() {
    let f = Fixture::new().await;
    for (org_role, role, may_write) in [
        ("viewer", "viewer", false),
        ("commenter", "commenter", false),
        ("editor", "editor", true),
    ] {
        let board = f.org_board(org_role).await;
        assert_eq!(
            verdict(&f, &principal(STRANGER), board).await,
            open(role, may_write),
            "{org_role}"
        );
    }
    // Organisation admins own organisation boards; guests see only what a row gives.
    let board = f.org_board("viewer").await;
    assert_eq!(
        verdict(&f, &as_role(STRANGER, Role::Admin), board).await,
        open("owner", true)
    );
    assert_eq!(
        verdict(&f, &as_role(STRANGER, Role::Guest), board).await,
        Some(Verdict::Closed(ClosedReason::Removed))
    );
}

#[tokio::test]
async fn a_restricted_board_gives_only_its_rows_and_not_even_admins() {
    let f = Fixture::new().await;
    let board = f.restricted_board().await;
    assert_eq!(
        verdict(&f, &principal(WRITER), board).await,
        open("editor", true)
    );
    assert_eq!(
        verdict(&f, &principal(READER), board).await,
        open("viewer", false)
    );
    assert_eq!(
        verdict(&f, &principal(OWNER), board).await,
        open("owner", true)
    );
    for outsider in [principal(STRANGER), as_role(STRANGER, Role::Admin)] {
        assert_eq!(
            verdict(&f, &outsider, board).await,
            Some(Verdict::Closed(ClosedReason::Removed))
        );
    }
}

#[tokio::test]
async fn trashed_archived_and_missing_boards() {
    let f = Fixture::new().await;
    let board = f.restricted_board().await;
    sqlx::query("UPDATE boards.board SET archived_at = now() WHERE id = $1")
        .bind(board)
        .execute(f.test.admin())
        .await
        .unwrap();
    // An archived board stays readable and stops accepting edits.
    assert_eq!(
        verdict(&f, &principal(WRITER), board).await,
        open("editor", false)
    );
    sqlx::query("UPDATE boards.board SET deleted_at = now(), deleted_by = owner_id WHERE id = $1")
        .bind(board)
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        verdict(&f, &principal(WRITER), board).await,
        Some(Verdict::Closed(ClosedReason::Trashed))
    );
    // A board that does not exist has no entry.
    assert_eq!(verdict(&f, &principal(WRITER), Uuid::now_v7()).await, None);
}

#[tokio::test]
async fn an_agent_writes_only_where_the_board_lets_agents_edit_directly() {
    let f = Fixture::new().await;
    let board = f.restricted_board().await;
    let agent = Principal::new(
        UserId::from_uuid(user(WRITER)),
        Role::Member,
        PrincipalKind::Agent,
    );
    // The policy column narrows what the grant's ceiling leaves.
    for policy in ["review", "read_only"] {
        sqlx::query("UPDATE boards.board SET agent_policy = $2 WHERE id = $1")
            .bind(board)
            .bind(policy)
            .execute(f.test.admin())
            .await
            .unwrap();
        if let Some(Verdict::Open(access)) = verdict(&f, &agent, board).await {
            assert!(
                !access.may_write,
                "a {policy} board never takes an agent's frames"
            );
        }
    }
    // People are not affected by the agent policy.
    assert_eq!(
        verdict(&f, &principal(WRITER), board).await,
        open("editor", true)
    );
}

#[tokio::test]
async fn the_transactional_check_separates_reading_from_writing_and_hides_the_rest() {
    let f = Fixture::new().await;
    let board = f.restricted_board().await;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let cx = Ctx::system("boards.tests", clock);
    let check = |who: Principal, need: Need| {
        let (f, cx) = (&f, &cx);
        async move {
            let mut tx = Tx::begin(f.test.db(), wrapt_boards::SCHEMA, cx)
                .await
                .unwrap();
            let result = f
                .authority()
                .authorize_in_tx(&mut tx, &who, board, need)
                .await;
            tx.rollback().await.unwrap();
            result
        }
    };
    assert_eq!(check(principal(WRITER), Need::Write).await, Ok(()));
    assert_eq!(check(principal(READER), Need::Read).await, Ok(()));
    assert_eq!(
        check(principal(READER), Need::Write).await,
        Err(AuthzError::Forbidden)
    );
    assert_eq!(
        check(principal(STRANGER), Need::Read).await,
        Err(AuthzError::NotFound)
    );
    assert_eq!(check(Principal::system(), Need::Write).await, Ok(()));
    // The row is locked for the length of the transaction: a role change waits for the write.
    let mut tx = Tx::begin(f.test.db(), wrapt_boards::SCHEMA, &cx)
        .await
        .unwrap();
    f.authority()
        .authorize_in_tx(&mut tx, &principal(WRITER), board, Need::Write)
        .await
        .unwrap();
    let mut guard = f.test.admin().begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '200ms'")
        .execute(&mut *guard)
        .await
        .unwrap();
    let waited = sqlx::query("UPDATE boards.board SET org_role = 'viewer' WHERE id = $1")
        .bind(board)
        .execute(&mut *guard)
        .await;
    assert!(
        waited.is_err(),
        "the update waits on the row lock the check took"
    );
    drop(guard);
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn notices_name_the_board_and_the_module_switch_is_on() {
    let f = Fixture::new().await;
    let authority = f.authority();
    let board = Uuid::now_v7();
    assert_eq!(
        authority.parse_notice(&board.to_string()),
        AccessEvent::Doc(board)
    );
    assert_eq!(authority.parse_notice("all"), AccessEvent::All);
    assert_eq!(authority.access_channel(), "boards_access");
    assert!(authority.enabled(&principal(WRITER)));
}
