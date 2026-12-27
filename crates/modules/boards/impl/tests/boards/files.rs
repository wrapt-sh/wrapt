//! Boards' attachment policy (plan BD1b task 8b, ADR-0014): what the files service may do for a
//! board after its base check, and the erasure of a purged board's files.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_boards::{
    FilesEraseError, FilesEraser, FilesErasure, LateBoards, MAX_FILE_BYTES, attachment_policy,
};
use wrapt_boards_api::{AddBoardMember, BoardRecord, BoardRole, BoardVisibility, CreateBoard};
use wrapt_files_api::{
    AttachmentAction, AttachmentPolicy, Owner, PolicyDenial, Purpose, UploadFacts,
};

use crate::support::{Fx, user};

const OWNER: u128 = 2;
const EDITOR: u128 = 3;
const COMMENTER: u128 = 4;
const VIEWER: u128 = 5;
const OUTSIDER: u128 = 6;

fn upload(size: u64) -> AttachmentAction {
    AttachmentAction::Upload(UploadFacts {
        purpose: Purpose::Image,
        size,
        content_type: "image/png".to_owned(),
        filename: "fictional.png".to_owned(),
        verified: false,
    })
}

fn owner_of(board: &BoardRecord) -> Owner {
    Owner {
        id: board.id.as_uuid(),
        reference: board.key.parse().unwrap(),
        module: "boards".to_owned(),
        visibility: wrapt_authz::Visibility::Restricted,
        acl_principals: Vec::new(),
        data_class: None,
    }
}

struct World {
    fx: Fx,
    policy: Arc<dyn AttachmentPolicy>,
    board: BoardRecord,
    owner: Owner,
}

async fn world() -> World {
    let fx = Fx::new().await;
    let cx = fx.cx_of(OWNER).await;
    let board = fx
        .service
        .create(
            &cx,
            CreateBoard {
                title: Some("Fictional retro".to_owned()),
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    for (who, role) in [
        (EDITOR, BoardRole::Editor),
        (COMMENTER, BoardRole::Commenter),
        (VIEWER, BoardRole::Viewer),
    ] {
        fx.service
            .add_member(
                &cx,
                &board.key,
                AddBoardMember {
                    principal: user(who).as_uuid(),
                    role,
                },
            )
            .await
            .unwrap();
    }
    let late = LateBoards::new();
    assert!(late.set(fx.deps.clone()));
    assert!(!late.set(fx.deps.clone()));
    let owner = owner_of(&board);
    World {
        policy: attachment_policy(late),
        fx,
        board,
        owner,
    }
}

impl World {
    async fn ask(&self, who: u128, action: AttachmentAction) -> Result<(), PolicyDenial> {
        let cx = self.fx.cx_of(who).await;
        self.policy.authorize(&cx, &self.owner, action).await
    }
}

#[tokio::test]
async fn owners_and_editors_attach_viewers_and_commenters_only_read() {
    let w = world().await;
    for who in [OWNER, EDITOR, COMMENTER, VIEWER] {
        assert_eq!(w.ask(who, AttachmentAction::Read).await, Ok(()), "{who}");
    }
    for who in [OWNER, EDITOR] {
        assert_eq!(w.ask(who, upload(1_000)).await, Ok(()), "{who}");
        assert_eq!(w.ask(who, AttachmentAction::Delete).await, Ok(()), "{who}");
    }
    for who in [COMMENTER, VIEWER] {
        assert_eq!(
            w.ask(who, upload(1_000)).await,
            Err(PolicyDenial::Forbidden),
            "{who}"
        );
        assert_eq!(
            w.ask(who, AttachmentAction::Delete).await,
            Err(PolicyDenial::Forbidden),
            "{who}"
        );
    }
    // A stranger cannot even see the restricted board.
    for action in [AttachmentAction::Read, upload(1), AttachmentAction::Delete] {
        assert_eq!(w.ask(OUTSIDER, action).await, Err(PolicyDenial::NotFound));
    }
}

#[tokio::test]
async fn an_image_over_100_mb_is_refused_with_its_size_pointed_at() {
    let w = world().await;
    assert_eq!(MAX_FILE_BYTES, 100 * 1024 * 1024);
    assert_eq!(w.ask(EDITOR, upload(MAX_FILE_BYTES)).await, Ok(()));
    match w.ask(EDITOR, upload(MAX_FILE_BYTES + 1)).await.unwrap_err() {
        PolicyDenial::Invalid { pointer, message } => {
            assert_eq!(pointer, "/size");
            assert!(message.contains("100 MB"));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn trashed_foreign_and_unknown_owners_are_not_found_and_off_means_forbidden() {
    let w = world().await;
    let cx = w.fx.cx_of(OWNER).await;
    let mut foreign = w.owner.clone();
    foreign.module = "tasks".to_owned();
    assert_eq!(
        w.policy
            .authorize(&cx, &foreign, AttachmentAction::Read)
            .await,
        Err(PolicyDenial::NotFound)
    );
    let mut unknown = w.owner.clone();
    unknown.id = Uuid::now_v7();
    assert_eq!(
        w.policy
            .authorize(&cx, &unknown, AttachmentAction::Read)
            .await,
        Err(PolicyDenial::NotFound)
    );
    w.fx.gate(false).await;
    assert_eq!(w.ask(OWNER, upload(1)).await, Err(PolicyDenial::Forbidden));
    w.fx.gate(true).await;
    w.fx.service.delete(&cx, &w.board.key, None).await.unwrap();
    assert_eq!(
        w.ask(OWNER, upload(1)).await,
        Err(PolicyDenial::NotFound),
        "the trash takes no files"
    );
}

#[tokio::test]
async fn an_agent_attaches_only_where_its_policies_apply_and_never_deletes() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(OWNER).await;
    let board = fx
        .service
        .create(&cx, CreateBoard::default())
        .await
        .unwrap();
    let late = LateBoards::new();
    late.set(fx.deps.clone());
    let policy = attachment_policy(late);
    let owner = owner_of(&board);
    let direct = fx.agent_cx(OWNER);
    assert_eq!(policy.authorize(&direct, &owner, upload(1)).await, Ok(()));
    assert_eq!(
        policy
            .authorize(&direct, &owner, AttachmentAction::Delete)
            .await,
        Err(PolicyDenial::Forbidden)
    );
    let review = fx.agent_cx_review(OWNER);
    assert_eq!(
        policy.authorize(&review, &owner, upload(1)).await,
        Err(PolicyDenial::Forbidden),
        "no review path exists for a file"
    );
}

#[tokio::test]
async fn an_unfilled_handle_fails_closed() {
    let w = world().await;
    let policy = attachment_policy(LateBoards::new());
    let cx = w.fx.cx_of(OWNER).await;
    assert_eq!(
        policy
            .authorize(&cx, &w.owner, AttachmentAction::Read)
            .await,
        Err(PolicyDenial::Forbidden)
    );
}

#[derive(Default)]
struct Recorder(Mutex<Vec<Uuid>>);

impl FilesEraser for Recorder {
    fn erase_owners<'a>(
        &'a self,
        owner_ids: &'a [Uuid],
    ) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>> {
        Box::pin(async move {
            self.0.lock().unwrap().extend_from_slice(owner_ids);
            Ok(FilesErasure::default())
        })
    }

    fn retire<'a>(&'a self, _: Uuid) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>> {
        Box::pin(async { Ok(FilesErasure::default()) })
    }

    fn is_board_thumbnail<'a>(
        &'a self,
        _: Uuid,
        _: &'a str,
    ) -> BoxFuture<'a, Result<bool, FilesEraseError>> {
        Box::pin(async { Ok(true) })
    }
}

struct Failing;

impl FilesEraser for Failing {
    fn erase_owners<'a>(
        &'a self,
        _: &'a [Uuid],
    ) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>> {
        Box::pin(async { Err(FilesEraseError("the files service is down".to_owned())) })
    }

    fn retire<'a>(&'a self, _: Uuid) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>> {
        Box::pin(async { Err(FilesEraseError("the files service is down".to_owned())) })
    }

    fn is_board_thumbnail<'a>(
        &'a self,
        _: Uuid,
        _: &'a str,
    ) -> BoxFuture<'a, Result<bool, FilesEraseError>> {
        Box::pin(async { Ok(true) })
    }
}

#[tokio::test]
async fn purging_a_board_erases_its_files_first_and_a_failure_keeps_the_board() {
    let fx = Fx::new().await;
    let board = fx.board(OWNER, "Doomed").await;
    let id = board.id.as_uuid();

    let mut deps = fx.deps.clone();
    deps.files_eraser = Arc::new(Failing);
    assert!(wrapt_boards::purge_now(&deps, &[id], &[]).await.is_err());
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.board WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        left, 1,
        "nothing is deleted when the files cannot be erased"
    );

    let recorder = Arc::new(Recorder::default());
    deps.files_eraser = recorder.clone();
    assert_eq!(wrapt_boards::purge_now(&deps, &[id], &[]).await.unwrap(), 1);
    assert_eq!(*recorder.0.lock().unwrap(), vec![id]);
}
