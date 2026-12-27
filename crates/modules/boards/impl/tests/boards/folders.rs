//! Folders on Postgres (plan BD7b task A2): names, counts, filing, the `boards.board.moved`
//! event and the delete transaction.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_boards_api::{
    BoardFolderPatch, BoardPatch, BoardRecord, BoardRole, BoardVisibility, BoardsError,
    CreateBoard, CreateBoardFolder, FolderFilter, ListBoards, MAX_FOLDERS,
};
use wrapt_core::Version;

use crate::support::{Fx, GUEST, user};

const MAYA: u128 = 2;
const BOB: u128 = 3;

fn new_folder(name: &str) -> CreateBoardFolder {
    CreateBoardFolder {
        name: name.to_owned(),
        project: None,
    }
}

fn file(folder: Option<Uuid>) -> BoardPatch {
    BoardPatch {
        folder_id: Some(folder),
        ..BoardPatch::default()
    }
}

async fn titles(fx: &Fx, n: u128, folder: Option<FolderFilter>) -> Vec<String> {
    let cx = fx.cx_of(n).await;
    let mut found: Vec<String> = fx
        .service
        .list(
            &cx,
            ListBoards {
                folder,
                ..ListBoards::default()
            },
        )
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|b| b.title)
        .collect();
    found.sort();
    found
}

async fn folder_names(fx: &Fx, n: u128) -> Vec<String> {
    let cx = fx.cx_of(n).await;
    fx.service
        .folders(&cx, None)
        .await
        .unwrap()
        .into_iter()
        .map(|f| f.name)
        .collect()
}

async fn moved(fx: &Fx) -> Vec<serde_json::Value> {
    fx.events_of("boards.board.moved").await
}

#[tokio::test]
async fn folders_are_created_listed_renamed_and_deleted() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let roadmaps = fx
        .service
        .create_folder(&cx, new_folder("  Roadmaps "))
        .await
        .unwrap();
    assert_eq!(roadmaps.name, "Roadmaps");
    assert_eq!(
        (roadmaps.version, roadmaps.board_count),
        (Version::INITIAL, 0)
    );
    fx.service
        .create_folder(&cx, new_folder("Archive of ideas"))
        .await
        .unwrap();
    assert_eq!(
        folder_names(&fx, BOB).await,
        ["Archive of ideas", "Roadmaps"]
    );

    fx.clock.advance(jiff::SignedDuration::from_secs(60));
    let renamed = fx
        .service
        .rename_folder(
            &cx,
            roadmaps.id,
            BoardFolderPatch {
                name: "Plans".into(),
            },
            Some(roadmaps.version),
        )
        .await
        .unwrap();
    assert_eq!((renamed.name.as_str(), renamed.version.get()), ("Plans", 2));
    assert!(renamed.updated_at > roadmaps.updated_at);
    assert_eq!(renamed.created_at, roadmaps.created_at);
    // The same name again changes nothing.
    let same = fx
        .service
        .rename_folder(
            &cx,
            roadmaps.id,
            BoardFolderPatch {
                name: "Plans".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(same.version.get(), 2);
    // A stale version is refused.
    assert!(matches!(
        fx.service
            .rename_folder(
                &cx,
                roadmaps.id,
                BoardFolderPatch { name: "X".into() },
                Some(Version::INITIAL)
            )
            .await,
        Err(BoardsError::VersionConflict { .. })
    ));
    fx.service
        .delete_folder(&cx, roadmaps.id, Some(renamed.version))
        .await
        .unwrap();
    assert_eq!(folder_names(&fx, MAYA).await, ["Archive of ideas"]);
    assert_eq!(
        fx.service.delete_folder(&cx, roadmaps.id, None).await,
        Err(BoardsError::NotFound)
    );
}

#[tokio::test]
async fn names_are_checked_unique_ignoring_case_and_capped() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    fx.service
        .create_folder(&cx, new_folder("Roadmaps"))
        .await
        .unwrap();
    for bad in ["", "   ", &"x".repeat(81)] {
        assert!(matches!(
            fx.service.create_folder(&cx, new_folder(bad)).await,
            Err(BoardsError::Invalid(_))
        ));
    }
    fx.service
        .create_folder(&cx, new_folder(&"x".repeat(80)))
        .await
        .unwrap();
    assert!(matches!(
        fx.service.create_folder(&cx, new_folder("ROADMAPS")).await,
        Err(BoardsError::Invalid(_))
    ));
    let other = fx
        .service
        .create_folder(&cx, new_folder("Plans"))
        .await
        .unwrap();
    assert!(matches!(
        fx.service
            .rename_folder(
                &cx,
                other.id,
                BoardFolderPatch {
                    name: "roadmaps".into()
                },
                None
            )
            .await,
        Err(BoardsError::Invalid(_))
    ));
    assert_eq!(
        fx.service
            .rename_folder(
                &cx,
                Uuid::now_v7(),
                BoardFolderPatch { name: "Q".into() },
                None
            )
            .await,
        Err(BoardsError::NotFound)
    );
    // Fill up to the cap (two exist already besides "Plans").
    for n in 0..(MAX_FOLDERS - 3) {
        fx.service
            .create_folder(&cx, new_folder(&format!("Folder {n}")))
            .await
            .unwrap();
    }
    assert!(matches!(
        fx.service.create_folder(&cx, new_folder("One more")).await,
        Err(BoardsError::Conflict(_))
    ));
}

#[tokio::test]
async fn guests_cannot_use_folders_or_move_boards() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let guest = fx.cx_of(GUEST).await;
    let folder = fx
        .service
        .create_folder(&maya, new_folder("Roadmaps"))
        .await
        .unwrap();
    let board = fx.board(MAYA, "One").await;
    assert_eq!(
        fx.service.folders(&guest, None).await,
        Err(BoardsError::Forbidden)
    );
    assert_eq!(
        fx.service.create_folder(&guest, new_folder("G")).await,
        Err(BoardsError::Forbidden)
    );
    assert_eq!(
        fx.service
            .update(&guest, &board.key, file(Some(folder.id)), None)
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    assert_eq!(
        fx.service.delete_folder(&guest, folder.id, None).await,
        Err(BoardsError::Forbidden)
    );
    assert!(moved(&fx).await.is_empty());
}

#[tokio::test]
async fn counts_hold_only_live_boards_the_caller_can_see() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let folder = fx
        .service
        .create_folder(&maya, new_folder("Roadmaps"))
        .await
        .unwrap();
    let make = |title: &'static str, restricted: bool| {
        let (fx, maya) = (&fx, &maya);
        async move {
            fx.service
                .create(
                    maya,
                    CreateBoard {
                        title: Some(title.into()),
                        visibility: restricted.then_some(BoardVisibility::Restricted),
                        ..CreateBoard::default()
                    },
                )
                .await
                .unwrap()
        }
    };
    let open = make("Open", false).await;
    let secret = make("Secret", true).await;
    let archived = make("Archived", false).await;
    let trashed = make("Trashed", false).await;
    for b in [&open, &secret, &archived, &trashed] {
        fx.service
            .update(&maya, &b.key, file(Some(folder.id)), None)
            .await
            .unwrap();
    }
    fx.service
        .archive(&maya, &archived.key, None)
        .await
        .unwrap();
    fx.service.delete(&maya, &trashed.key, None).await.unwrap();
    let count = |n: u128| {
        let fx = &fx;
        async move {
            let cx = fx.cx_of(n).await;
            fx.service.folders(&cx, None).await.unwrap()[0].board_count
        }
    };
    assert_eq!(count(MAYA).await, 2, "open and secret");
    assert_eq!(count(BOB).await, 1, "an unreadable board is not counted");
}

#[tokio::test]
async fn a_move_bumps_version_and_time_and_emits_moved_not_renamed() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let a = fx
        .service
        .create_folder(&cx, new_folder("A"))
        .await
        .unwrap();
    let b = fx
        .service
        .create_folder(&cx, new_folder("B"))
        .await
        .unwrap();
    let board = fx.board(MAYA, "One").await;
    fx.board(MAYA, "Two").await;
    assert_eq!(board.folder_id, None);

    fx.clock.advance(jiff::SignedDuration::from_secs(60));
    let filed = fx
        .service
        .update(&cx, &board.key, file(Some(a.id)), Some(board.version))
        .await
        .unwrap();
    assert_eq!(filed.folder_id, Some(a.id));
    assert_eq!(filed.version.get(), board.version.get() + 1);
    assert!(filed.updated_at > board.updated_at);
    assert_eq!(filed.updated_by, board.updated_by);

    let events = moved(&fx).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["subject_ref"], board.key);
    assert_eq!(events[0]["payload"]["from_folder"], serde_json::Value::Null);
    assert_eq!(events[0]["payload"]["to_folder"], a.id.to_string());
    assert!(fx.events_of("boards.board.renamed").await.is_empty());

    // Filing in the folder it is in changes nothing and emits nothing.
    let again = fx
        .service
        .update(&cx, &board.key, file(Some(a.id)), None)
        .await
        .unwrap();
    assert_eq!(again.version, filed.version);
    assert_eq!(moved(&fx).await.len(), 1);

    assert_eq!(
        titles(&fx, MAYA, Some(FolderFilter::In(a.id))).await,
        ["One"]
    );
    assert!(
        titles(&fx, MAYA, Some(FolderFilter::In(b.id)))
            .await
            .is_empty()
    );
    assert_eq!(
        titles(&fx, MAYA, Some(FolderFilter::Unfiled)).await,
        ["Two"]
    );
    assert_eq!(titles(&fx, MAYA, None).await, ["One", "Two"]);

    let to_b = fx
        .service
        .update(&cx, &board.key, file(Some(b.id)), None)
        .await
        .unwrap();
    let out = fx
        .service
        .update(&cx, &board.key, file(None), None)
        .await
        .unwrap();
    assert_eq!((to_b.folder_id, out.folder_id), (Some(b.id), None));
    let events = moved(&fx).await;
    assert_eq!(events.len(), 3);
    assert_eq!(events[1]["payload"]["from_folder"], a.id.to_string());
    assert_eq!(events[1]["payload"]["to_folder"], b.id.to_string());
    assert_eq!(events[2]["payload"]["to_folder"], serde_json::Value::Null);
    // A rename together with a move emits both.
    fx.service
        .update(
            &cx,
            &board.key,
            BoardPatch {
                title: Some("One v2".into()),
                folder_id: Some(Some(a.id)),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(fx.events_of("boards.board.renamed").await.len(), 1);
    assert_eq!(moved(&fx).await.len(), 4);
}

#[tokio::test]
async fn filing_in_an_unknown_folder_is_invalid_and_needs_the_editor_role() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let bob = fx.cx_of(BOB).await;
    let folder = fx
        .service
        .create_folder(&maya, new_folder("A"))
        .await
        .unwrap();
    let board = fx.board(MAYA, "One").await;
    match fx
        .service
        .update(&maya, &board.key, file(Some(Uuid::now_v7())), None)
        .await
    {
        Err(BoardsError::Invalid(errors)) => assert_eq!(errors.len(), 1),
        other => panic!("{other:?}"),
    }
    let read_only = fx
        .service
        .create(
            &maya,
            CreateBoard {
                title: Some("Read only".into()),
                org_role: Some(BoardRole::Viewer),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .update(&bob, &read_only.key, file(Some(folder.id)), None)
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    // An editor (everyone on an org board) may file it.
    assert!(
        fx.service
            .update(&bob, &board.key, file(Some(folder.id)), None)
            .await
            .is_ok()
    );
    assert!(moved(&fx).await.len() == 1);
}

#[tokio::test]
async fn moved_events_make_activity_without_names() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let folder = fx
        .service
        .create_folder(&cx, new_folder("Secret roadmap"))
        .await
        .unwrap();
    let board = fx.board(MAYA, "Hidden title").await;
    fx.service
        .update(&cx, &board.key, file(Some(folder.id)), None)
        .await
        .unwrap();
    fx.service
        .update(&cx, &board.key, file(None), None)
        .await
        .unwrap();
    wrapt_testkit::events::drain(&fx.events, fx.test.db())
        .await
        .unwrap();
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT a.kind, a.summary FROM events.activity a JOIN events.outbox o ON o.id = a.event_id
         WHERE o.type = 'boards.board.moved' ORDER BY a.occurred_at, a.id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            (
                "moved".to_owned(),
                format!("Moved [[{}]] to a folder", board.key)
            ),
            (
                "moved".to_owned(),
                format!("Took [[{}]] out of its folder", board.key)
            ),
        ]
    );
    // The feed carries it to other clients: published, with the board's visibility.
    let (feed_seq, visibility): (Option<i64>, String) = sqlx::query_as(
        "SELECT feed_seq, acl->>'visibility' FROM events.outbox WHERE type = 'boards.board.moved'
         ORDER BY occurred_at, id LIMIT 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(feed_seq.unwrap_or(0) > 0);
    assert_eq!(visibility, "org");
}

async fn two_boards_in(fx: &Fx, cx: &wrapt_core::Ctx, folder: Uuid) -> (BoardRecord, BoardRecord) {
    let one = fx.board(MAYA, "One").await;
    let two = fx.board(MAYA, "Two").await;
    let one = fx
        .service
        .update(cx, &one.key, file(Some(folder)), None)
        .await
        .unwrap();
    let two = fx
        .service
        .update(cx, &two.key, file(Some(folder)), None)
        .await
        .unwrap();
    (one, two)
}

#[tokio::test]
async fn deleting_a_folder_updates_each_board_in_the_same_transaction() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let bob = fx.cx_of(BOB).await;
    let folder = fx
        .service
        .create_folder(&maya, new_folder("A"))
        .await
        .unwrap();
    let (one, two) = two_boards_in(&fx, &maya, folder.id).await;
    // A trashed board in the folder is updated too.
    let three = fx.board(MAYA, "Three").await;
    let three = fx
        .service
        .update(&maya, &three.key, file(Some(folder.id)), None)
        .await
        .unwrap();
    fx.service.delete(&maya, &three.key, None).await.unwrap();
    let before = moved(&fx).await.len();

    fx.clock.advance(jiff::SignedDuration::from_secs(60));
    fx.service
        .delete_folder(&bob, folder.id, Some(folder.version))
        .await
        .unwrap();

    for (board, base) in [(&one, one.version), (&two, two.version)] {
        let now = fx.service.get(&maya, &board.key).await.unwrap();
        assert_eq!(now.folder_id, None);
        assert_eq!(now.version.get(), base.get() + 1);
        assert_eq!(now.updated_by, user(BOB));
        assert!(now.updated_at > board.updated_at);
        // A pre-delete If-Match is refused.
        let stale = fx
            .service
            .update(
                &maya,
                &board.key,
                BoardPatch {
                    title: Some("Late".into()),
                    ..BoardPatch::default()
                },
                Some(base),
            )
            .await;
        assert_eq!(
            stale,
            Err(BoardsError::VersionConflict {
                current: now.version
            })
        );
    }
    let (folder_id, version, updated_by): (Option<Uuid>, i64, Uuid) =
        sqlx::query_as("SELECT folder_id, version, updated_by FROM boards.board WHERE id = $1")
            .bind(three.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        (folder_id, version, updated_by),
        (None, three.version.get() + 2, user(BOB).as_uuid())
    );
    // One moved event per board (two live, one trashed), each to no folder.
    let events = moved(&fx).await;
    assert_eq!(events.len(), before + 3);
    for e in &events[before..] {
        assert_eq!(e["payload"]["from_folder"], folder.id.to_string());
        assert_eq!(e["payload"]["to_folder"], serde_json::Value::Null);
    }
    assert_eq!(
        titles(&fx, MAYA, Some(FolderFilter::Unfiled)).await,
        ["One", "Two"]
    );
}

#[tokio::test]
async fn deleting_a_folder_rolls_back_whole_when_an_event_cannot_be_written() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let folder = fx
        .service
        .create_folder(&cx, new_folder("A"))
        .await
        .unwrap();
    let (one, _two) = two_boards_in(&fx, &cx, folder.id).await;
    sqlx::query("REVOKE INSERT ON events.outbox FROM harness_boards")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let failed = fx.service.delete_folder(&cx, folder.id, None).await;
    assert_eq!(failed, Err(BoardsError::Unavailable));
    sqlx::query("GRANT INSERT ON events.outbox TO harness_boards")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        fx.service.folders(&cx, None).await.unwrap()[0].board_count,
        2
    );
    let now = fx.service.get(&cx, &one.key).await.unwrap();
    assert_eq!((now.folder_id, now.version), (Some(folder.id), one.version));
}
