//! Folders against the fake service: names, counts, filters, moves and the cap. The same rules
//! are checked against Postgres in `wrapt-boards`' `folders` tests.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, ManualClock};
use wrapt_core::{Ctx, Version};

use crate::{
    BoardFolderPatch, BoardPatch, BoardRecord, BoardsError, BoardsService, CreateBoard,
    CreateBoardFolder, FakeBoards, FolderFilter, ListBoards, MAX_FOLDERS,
};

/// The fake never waits, so one poll finishes every call.
fn run<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("the fake service waited"),
    }
}

fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}

fn cx_as(n: u128, role: Role) -> Ctx {
    let mut principal = Principal::new(user(n), role, PrincipalKind::Session);
    principal.principal_ids = vec![user(n).as_uuid()];
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new("2026-11-02T12:00:00Z".parse().unwrap()));
    Ctx::builder(
        Actor::User {
            user_id: principal.user_id,
        },
        principal,
        clock,
    )
    .build()
    .unwrap()
}

fn member(n: u128) -> Ctx {
    cx_as(n, Role::Member)
}

fn folder(svc: &FakeBoards, cx: &Ctx, name: &str) -> crate::BoardFolder {
    run(svc.create_folder(
        cx,
        CreateBoardFolder {
            name: name.to_owned(),
            project: None,
        },
    ))
    .unwrap()
}

fn board(svc: &FakeBoards, cx: &Ctx, title: &str, restricted: bool) -> BoardRecord {
    run(svc.create(
        cx,
        CreateBoard {
            title: Some(title.to_owned()),
            visibility: restricted.then_some(crate::BoardVisibility::Restricted),
            ..CreateBoard::default()
        },
    ))
    .unwrap()
}

fn file(
    svc: &FakeBoards,
    cx: &Ctx,
    key: &str,
    folder: Option<Uuid>,
) -> Result<BoardRecord, BoardsError> {
    run(svc.update(
        cx,
        key,
        BoardPatch {
            folder_id: Some(folder),
            ..BoardPatch::default()
        },
        None,
    ))
}

fn titles(svc: &FakeBoards, cx: &Ctx, folder: Option<FolderFilter>) -> Vec<String> {
    let mut found: Vec<String> = run(svc.list(
        cx,
        ListBoards {
            folder,
            ..ListBoards::default()
        },
    ))
    .unwrap()
    .items
    .into_iter()
    .map(|b| b.title)
    .collect();
    found.sort();
    found
}

#[test]
fn a_folder_is_created_listed_and_renamed() {
    let svc = FakeBoards::new();
    let cx = member(2);
    let b = folder(&svc, &cx, "  Roadmaps ");
    assert_eq!(b.name, "Roadmaps");
    assert_eq!((b.version, b.board_count), (Version::INITIAL, 0));
    folder(&svc, &cx, "Archive of ideas");
    let names: Vec<String> = run(svc.folders(&cx, None))
        .unwrap()
        .into_iter()
        .map(|f| f.name)
        .collect();
    assert_eq!(names, ["Archive of ideas", "Roadmaps"]);

    let renamed = run(svc.rename_folder(
        &cx,
        b.id,
        BoardFolderPatch {
            name: "Plans".into(),
        },
        Some(Version::INITIAL),
    ))
    .unwrap();
    assert_eq!(renamed.name, "Plans");
    assert_eq!(renamed.version.get(), 2);
    // The same name again changes nothing.
    let same = run(svc.rename_folder(
        &cx,
        b.id,
        BoardFolderPatch {
            name: "plans".into(),
        },
        None,
    ))
    .unwrap();
    assert_eq!(same.version.get(), 3, "a case change is a rename");
    // A stale version is refused.
    assert!(matches!(
        run(svc.rename_folder(
            &cx,
            b.id,
            BoardFolderPatch { name: "X".into() },
            Some(Version::INITIAL)
        )),
        Err(BoardsError::VersionConflict { .. })
    ));
}

#[test]
fn names_are_checked_and_unique_ignoring_case() {
    let svc = FakeBoards::new();
    let cx = member(2);
    folder(&svc, &cx, "Roadmaps");
    for bad in ["", "   ", &"x".repeat(81)] {
        assert!(matches!(
            run(svc.create_folder(
                &cx,
                CreateBoardFolder {
                    name: bad.to_owned(),
                    project: None
                }
            )),
            Err(BoardsError::Invalid(_))
        ));
    }
    assert!(
        run(svc.create_folder(
            &cx,
            CreateBoardFolder {
                name: "x".repeat(80),
                project: None
            }
        ))
        .is_ok()
    );
    assert!(matches!(
        run(svc.create_folder(
            &cx,
            CreateBoardFolder {
                name: "ROADMAPS".into(),
                project: None
            }
        )),
        Err(BoardsError::Invalid(_))
    ));
    let other = folder(&svc, &cx, "Plans");
    assert!(matches!(
        run(svc.rename_folder(
            &cx,
            other.id,
            BoardFolderPatch {
                name: "roadmaps".into()
            },
            None
        )),
        Err(BoardsError::Invalid(_))
    ));
    assert!(matches!(
        run(svc.rename_folder(
            &cx,
            Uuid::nil(),
            BoardFolderPatch { name: "Q".into() },
            None
        )),
        Err(BoardsError::NotFound)
    ));
}

#[test]
fn a_workspace_holds_at_most_two_hundred_folders() {
    let svc = FakeBoards::new();
    let cx = member(2);
    for n in 0..MAX_FOLDERS {
        folder(&svc, &cx, &format!("Folder {n}"));
    }
    assert!(matches!(
        run(svc.create_folder(
            &cx,
            CreateBoardFolder {
                name: "One more".into(),
                project: None
            }
        )),
        Err(BoardsError::Conflict(_))
    ));
}

#[test]
fn guests_cannot_use_folders() {
    let svc = FakeBoards::new();
    let owner = member(2);
    let f = folder(&svc, &owner, "Roadmaps");
    let b = board(&svc, &owner, "Plan", false);
    let guest = cx_as(7, Role::Guest);
    assert_eq!(run(svc.folders(&guest, None)), Err(BoardsError::Forbidden));
    assert_eq!(
        run(svc.create_folder(
            &guest,
            CreateBoardFolder {
                name: "G".into(),
                project: None
            }
        )),
        Err(BoardsError::Forbidden)
    );
    assert_eq!(
        file(&svc, &guest, &b.key, Some(f.id)).unwrap_err(),
        BoardsError::Forbidden
    );
    assert_eq!(
        run(svc.delete_folder(&guest, f.id, None)),
        Err(BoardsError::Forbidden)
    );
}

#[test]
fn counts_hold_only_boards_the_caller_can_see() {
    let svc = FakeBoards::new();
    let (alice, bob) = (member(2), member(3));
    let f = folder(&svc, &alice, "Roadmaps");
    let open = board(&svc, &alice, "Open", false);
    let secret = board(&svc, &alice, "Secret", true);
    let archived = board(&svc, &alice, "Archived", false);
    let trashed = board(&svc, &alice, "Trashed", false);
    for b in [&open, &secret, &archived, &trashed] {
        file(&svc, &alice, &b.key, Some(f.id)).unwrap();
    }
    run(svc.archive(&alice, &archived.key, None)).unwrap();
    run(svc.delete(&alice, &trashed.key, None)).unwrap();
    let count = |cx: &Ctx| run(svc.folders(cx, None)).unwrap()[0].board_count;
    assert_eq!(count(&alice), 2, "open and secret");
    assert_eq!(count(&bob), 1, "only the open board");
}

#[test]
fn a_board_is_filed_moved_and_taken_out() {
    let svc = FakeBoards::new();
    let cx = member(2);
    let (a, b) = (folder(&svc, &cx, "A"), folder(&svc, &cx, "B"));
    let one = board(&svc, &cx, "One", false);
    board(&svc, &cx, "Two", false);
    assert_eq!(one.folder_id, None);

    let filed = file(&svc, &cx, &one.key, Some(a.id)).unwrap();
    assert_eq!(filed.folder_id, Some(a.id));
    assert_eq!(filed.version.get(), one.version.get() + 1);
    // The same folder again changes nothing.
    let again = file(&svc, &cx, &one.key, Some(a.id)).unwrap();
    assert_eq!(again.version, filed.version);

    assert_eq!(titles(&svc, &cx, Some(FolderFilter::In(a.id))), ["One"]);
    assert_eq!(
        titles(&svc, &cx, Some(FolderFilter::In(b.id))),
        Vec::<String>::new()
    );
    assert_eq!(titles(&svc, &cx, Some(FolderFilter::Unfiled)), ["Two"]);
    assert_eq!(titles(&svc, &cx, None), ["One", "Two"]);

    let moved = file(&svc, &cx, &one.key, Some(b.id)).unwrap();
    assert_eq!(moved.folder_id, Some(b.id));
    let out = file(&svc, &cx, &one.key, None).unwrap();
    assert_eq!(out.folder_id, None);
    assert!(out.version > moved.version);
    // Taking it out again is also nothing.
    assert_eq!(
        file(&svc, &cx, &one.key, None).unwrap().version,
        out.version
    );
}

#[test]
fn filing_in_an_unknown_folder_is_invalid_and_needs_the_editor_role() {
    let svc = FakeBoards::new();
    let (alice, bob) = (member(2), member(3));
    let f = folder(&svc, &alice, "A");
    let b = board(&svc, &alice, "One", false);
    match file(&svc, &alice, &b.key, Some(Uuid::from_u128(9))) {
        Err(BoardsError::Invalid(errors)) => {
            assert_eq!(errors.len(), 1);
        }
        other => panic!("{other:?}"),
    }
    // On an org board everyone is an editor; a viewer-only board refuses.
    let viewer_only = run(svc.create(
        &alice,
        CreateBoard {
            title: Some("Read only".into()),
            org_role: Some(crate::BoardRole::Viewer),
            ..CreateBoard::default()
        },
    ))
    .unwrap();
    assert_eq!(
        file(&svc, &bob, &viewer_only.key, Some(f.id)).unwrap_err(),
        BoardsError::Forbidden
    );
    assert!(file(&svc, &bob, &b.key, Some(f.id)).is_ok());
}

#[test]
fn deleting_a_folder_files_its_boards_under_no_folder() {
    let svc = FakeBoards::new();
    let cx = member(2);
    let f = folder(&svc, &cx, "A");
    let one = board(&svc, &cx, "One", false);
    let filed = file(&svc, &cx, &one.key, Some(f.id)).unwrap();
    assert!(matches!(
        run(svc.delete_folder(&cx, f.id, Some(Version::try_from(9).unwrap()))),
        Err(BoardsError::VersionConflict { .. })
    ));
    run(svc.delete_folder(&cx, f.id, Some(f.version))).unwrap();
    let now = run(svc.get(&cx, &one.key)).unwrap();
    assert_eq!(now.folder_id, None);
    assert_eq!(now.version.get(), filed.version.get() + 1);
    assert!(run(svc.folders(&cx, None)).unwrap().is_empty());
    assert_eq!(
        run(svc.delete_folder(&cx, f.id, None)),
        Err(BoardsError::NotFound)
    );
}

#[test]
fn the_folder_filter_round_trips_as_text() {
    let id = Uuid::from_u128(5);
    assert_eq!(FolderFilter::parse("none"), Some(FolderFilter::Unfiled));
    assert_eq!(
        FolderFilter::parse(&id.to_string()),
        Some(FolderFilter::In(id))
    );
    assert_eq!(FolderFilter::parse("B-1"), None);
    assert_eq!(FolderFilter::In(id).as_text(), id.to_string());
    let patch: BoardPatch = serde_json::from_str(r#"{"folder_id": null}"#).unwrap();
    assert_eq!(patch.folder_id, Some(None));
    let patch: BoardPatch = serde_json::from_str("{}").unwrap();
    assert_eq!(patch.folder_id, None);
}
