//! The board thumbnail (BRD-FR-05, plan BD4b): who may set it, that replacing it retires the
//! previous file, and that erasure clears it while the board stays available.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_boards::{BoardsPrivacy, FilesEraseError, FilesEraser, FilesErasure};
use wrapt_boards_api::{
    AddBoardMember, AgentPolicy, BoardItem, BoardPatch, BoardRole, BoardVisibility, BoardsError,
    BoardsService, CreateBoard,
};
use wrapt_privacy_api::{EraseMode, LegalHolds, PrivacyHandler, SubjectIdentifiers, SubjectKind};

use crate::support::{Fx, pcx, user};

const OWNER: u128 = 2;
const EDITOR: u128 = 3;
const COMMENTER: u128 = 4;
const VIEWER: u128 = 5;

/// A files service that records which files were retired. A file is a thumbnail of a board only
/// once `allow` registered it, and a retirement fails or is held on request.
#[derive(Default)]
struct Recorder {
    retired: Mutex<Vec<Uuid>>,
    thumbnails: Mutex<HashSet<(Uuid, String)>>,
    held: Mutex<HashSet<Uuid>>,
    failing: AtomicBool,
}

impl Recorder {
    fn allow(&self, file: Uuid, board_key: &str) {
        self.thumbnails
            .lock()
            .unwrap()
            .insert((file, board_key.to_owned()));
    }
}

impl FilesEraser for Recorder {
    fn erase_owners<'a>(
        &'a self,
        _: &'a [Uuid],
    ) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>> {
        Box::pin(async { Ok(FilesErasure::default()) })
    }

    fn retire<'a>(&'a self, file_id: Uuid) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>> {
        Box::pin(async move {
            if self.failing.load(Ordering::SeqCst) {
                return Err(FilesEraseError("the files service is down".to_owned()));
            }
            if self.held.lock().unwrap().contains(&file_id) {
                return Ok(FilesErasure {
                    retained_on_hold: 1,
                    ..FilesErasure::default()
                });
            }
            self.retired.lock().unwrap().push(file_id);
            Ok(FilesErasure::default())
        })
    }

    fn is_board_thumbnail<'a>(
        &'a self,
        file_id: Uuid,
        board_key: &'a str,
    ) -> BoxFuture<'a, Result<bool, FilesEraseError>> {
        Box::pin(async move {
            Ok(self
                .thumbnails
                .lock()
                .unwrap()
                .contains(&(file_id, board_key.to_owned())))
        })
    }
}

struct World {
    fx: Fx,
    recorder: Arc<Recorder>,
    service: Arc<dyn BoardsService>,
    key: String,
    id: Uuid,
}

async fn world() -> World {
    let fx = Fx::new().await;
    let recorder = Arc::new(Recorder::default());
    let mut deps = fx.deps.clone();
    deps.files_eraser = recorder.clone();
    let service = wrapt_boards::service(deps);
    let cx = fx.cx_of(OWNER).await;
    let board = service
        .create(
            &cx,
            CreateBoard {
                title: Some("Planning with Rowan Vale".to_owned()),
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    for (n, role) in [
        (EDITOR, BoardRole::Editor),
        (COMMENTER, BoardRole::Commenter),
        (VIEWER, BoardRole::Viewer),
    ] {
        service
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
    World {
        fx,
        recorder,
        service,
        key: board.key.clone(),
        id: board.id.as_uuid(),
    }
}

async fn thumbnail_of(w: &World) -> Option<Uuid> {
    sqlx::query_scalar("SELECT thumbnail_file_id FROM boards.board WHERE id = $1")
        .bind(w.id)
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn an_editor_sets_the_thumbnail_without_a_version_bump_or_an_event() {
    let w = world().await;
    let before = w
        .service
        .get(&w.fx.cx_of(OWNER).await, &w.key)
        .await
        .unwrap();
    let events_before: i64 = sqlx::query_scalar("SELECT count(*) FROM events.outbox")
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    let file = Uuid::now_v7();
    w.recorder.allow(file, &w.key);
    let editor = w.fx.cx_of(EDITOR).await;
    let saved = w
        .service
        .set_thumbnail(&editor, &w.key, file)
        .await
        .unwrap();
    assert_eq!(saved.thumbnail_file_id, Some(file));
    assert_eq!(saved.version, before.version, "no version bump");
    assert_eq!(saved.updated_at, before.updated_at, "not an edit");
    assert_eq!(thumbnail_of(&w).await, Some(file));
    let events_after: i64 = sqlx::query_scalar("SELECT count(*) FROM events.outbox")
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(events_after, events_before, "no event");
    // Every reader sees it on the board.
    let viewer = w.fx.cx_of(VIEWER).await;
    assert_eq!(
        w.service
            .get(&viewer, &w.key)
            .await
            .unwrap()
            .thumbnail_file_id,
        Some(file)
    );
    assert!(w.recorder.retired.lock().unwrap().is_empty());
}

#[tokio::test]
async fn commenters_viewers_agents_and_strangers_cannot_set_it() {
    let w = world().await;
    let file = Uuid::now_v7();
    for n in [COMMENTER, VIEWER] {
        let cx = w.fx.cx_of(n).await;
        assert_eq!(
            w.service
                .set_thumbnail(&cx, &w.key, file)
                .await
                .unwrap_err(),
            BoardsError::Forbidden,
            "user {n}"
        );
    }
    let stranger = w.fx.cx_of(9).await;
    assert_eq!(
        w.service
            .set_thumbnail(&stranger, &w.key, file)
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    // An agent never sets it, even one that writes directly on a direct board.
    let owner = w.fx.cx_of(OWNER).await;
    w.service
        .update(
            &owner,
            &w.key,
            BoardPatch {
                agent_policy: Some(AgentPolicy::Direct),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    let agent = w.fx.agent_cx(OWNER);
    assert_eq!(
        w.service
            .set_thumbnail(&agent, &w.key, file)
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );
    assert_eq!(thumbnail_of(&w).await, None);
}

#[tokio::test]
async fn replacing_the_thumbnail_retires_the_previous_file() {
    let w = world().await;
    let editor = w.fx.cx_of(EDITOR).await;
    let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
    w.recorder.allow(first, &w.key);
    w.recorder.allow(second, &w.key);
    w.service
        .set_thumbnail(&editor, &w.key, first)
        .await
        .unwrap();
    // The same file again changes nothing and retires nothing.
    w.service
        .set_thumbnail(&editor, &w.key, first)
        .await
        .unwrap();
    assert!(w.recorder.retired.lock().unwrap().is_empty());
    w.service
        .set_thumbnail(&editor, &w.key, second)
        .await
        .unwrap();
    assert_eq!(*w.recorder.retired.lock().unwrap(), vec![first]);
    assert_eq!(thumbnail_of(&w).await, Some(second));
}

#[tokio::test]
async fn a_trashed_board_has_no_thumbnail_to_set() {
    let w = world().await;
    let owner = w.fx.cx_of(OWNER).await;
    w.service.delete(&owner, &w.key, None).await.unwrap();
    assert_eq!(
        w.service
            .set_thumbnail(&owner, &w.key, Uuid::now_v7())
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
}

#[tokio::test]
async fn erasure_clears_and_retires_the_thumbnail_while_the_board_stays_available() {
    let w = world().await;
    let editor = w.fx.cx_of(EDITOR).await;
    let file = Uuid::now_v7();
    w.recorder.allow(file, &w.key);
    w.service
        .set_thumbnail(&editor, &w.key, file)
        .await
        .unwrap();
    let other = w
        .service
        .create(&editor, CreateBoard::default())
        .await
        .unwrap();
    let kept = Uuid::now_v7();
    w.recorder.allow(kept, &other.key);
    w.service
        .set_thumbnail(&editor, &other.key, kept)
        .await
        .unwrap();

    let note: BoardItem = serde_json::from_value(serde_json::json!({
        "id": "aaaaaaaaaaaa", "t": "sticky", "x": 10.0, "y": 20.0, "w": 100.0, "h": 100.0,
        "z": "a0", "s": {"c": "yellow"}, "text": "Ask Rowan Vale about the launch",
    }))
    .unwrap();
    w.fx.docs.seed(w.id, &[note]);
    w.fx.project(w.id).await;

    let mut deps = w.fx.deps.clone();
    deps.files_eraser = w.recorder.clone();
    let handler = BoardsPrivacy::new(deps);
    let p = pcx(&w.fx, LegalHolds::empty());
    let mut subject = SubjectIdentifiers::new(SubjectKind::Staff);
    subject.names = vec!["Rowan Vale".to_owned()];
    let subject = subject.normalized();
    handler
        .erase(&p, &subject, EraseMode::Pseudonymize)
        .await
        .unwrap();

    assert_eq!(thumbnail_of(&w).await, None, "cleared");
    assert_eq!(*w.recorder.retired.lock().unwrap(), vec![file]);
    // The board is still available, without the person's text.
    let owner = w.fx.cx_of(OWNER).await;
    let got = w.service.get(&owner, &w.key).await.unwrap();
    assert!(got.deleted_at.is_none() && got.thumbnail_file_id.is_none());
    assert!(!got.title.contains("Rowan"));
    // A board the erasure did not touch keeps its thumbnail.
    let other_row: Option<Uuid> =
        sqlx::query_scalar("SELECT thumbnail_file_id FROM boards.board WHERE id = $1")
            .bind(other.id.as_uuid())
            .fetch_one(w.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(other_row, Some(kept));
}

async fn pending_of(w: &World) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT file_id FROM boards.thumbnail_retirement WHERE board_id = $1 ORDER BY file_id",
    )
    .bind(w.id)
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap()
}

fn deps_of(w: &World) -> wrapt_boards::BoardsDeps {
    let mut deps = w.fx.deps.clone();
    deps.files_eraser = w.recorder.clone();
    deps
}

#[tokio::test]
async fn a_foreign_or_unknown_file_is_refused_and_a_replace_never_retires_it() {
    let w = world().await;
    let editor = w.fx.cx_of(EDITOR).await;
    let other = w
        .service
        .create(&editor, CreateBoard::default())
        .await
        .unwrap();
    // Another board's thumbnail (or a task's file): a file of its own owner, not of this board.
    let foreign = Uuid::now_v7();
    w.recorder.allow(foreign, &other.key);
    let err = w
        .service
        .set_thumbnail(&editor, &w.key, foreign)
        .await
        .unwrap_err();
    assert!(matches!(err, BoardsError::Invalid(_)), "{err:?}");
    assert_eq!(thumbnail_of(&w).await, None);

    // A legacy row that already points at a foreign file: a replace must not retire it.
    sqlx::query("UPDATE boards.board SET thumbnail_file_id = $2 WHERE id = $1")
        .bind(w.id)
        .bind(foreign)
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    let mine = Uuid::now_v7();
    w.recorder.allow(mine, &w.key);
    w.service
        .set_thumbnail(&editor, &w.key, mine)
        .await
        .unwrap();
    assert!(
        w.recorder.retired.lock().unwrap().is_empty(),
        "another board's file survives"
    );
    assert!(pending_of(&w).await.is_empty(), "nothing is left to retry");
}

#[tokio::test]
async fn a_failed_retirement_leaves_an_obligation_that_a_sweep_finishes() {
    let w = world().await;
    let editor = w.fx.cx_of(EDITOR).await;
    let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
    w.recorder.allow(first, &w.key);
    w.recorder.allow(second, &w.key);
    w.service
        .set_thumbnail(&editor, &w.key, first)
        .await
        .unwrap();
    w.recorder.failing.store(true, Ordering::SeqCst);
    w.service
        .set_thumbnail(&editor, &w.key, second)
        .await
        .unwrap();
    assert!(w.recorder.retired.lock().unwrap().is_empty());
    assert_eq!(pending_of(&w).await, vec![first], "the obligation is kept");

    // The sweep fails while the service is down, then retires once it is back.
    let deps = deps_of(&w);
    assert!(
        wrapt_boards::settle_thumbnail_retirements(&deps)
            .await
            .unwrap()
            > 0
    );
    assert_eq!(pending_of(&w).await, vec![first]);
    w.recorder.failing.store(false, Ordering::SeqCst);
    assert_eq!(
        wrapt_boards::settle_thumbnail_retirements(&deps)
            .await
            .unwrap(),
        0
    );
    assert_eq!(*w.recorder.retired.lock().unwrap(), vec![first]);
    assert!(pending_of(&w).await.is_empty());
}

#[tokio::test]
async fn a_held_file_keeps_its_obligation_until_the_hold_is_released() {
    let w = world().await;
    let editor = w.fx.cx_of(EDITOR).await;
    let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
    w.recorder.allow(first, &w.key);
    w.recorder.allow(second, &w.key);
    w.recorder.held.lock().unwrap().insert(first);
    w.service
        .set_thumbnail(&editor, &w.key, first)
        .await
        .unwrap();
    w.service
        .set_thumbnail(&editor, &w.key, second)
        .await
        .unwrap();
    assert_eq!(pending_of(&w).await, vec![first]);
    let deps = deps_of(&w);
    assert!(
        wrapt_boards::settle_thumbnail_retirements(&deps)
            .await
            .unwrap()
            > 0
    );
    assert_eq!(pending_of(&w).await, vec![first], "still held");
    w.recorder.held.lock().unwrap().clear();
    assert_eq!(
        wrapt_boards::settle_thumbnail_retirements(&deps)
            .await
            .unwrap(),
        0
    );
    assert_eq!(*w.recorder.retired.lock().unwrap(), vec![first]);
    assert!(pending_of(&w).await.is_empty());
}

#[tokio::test]
async fn erasure_with_a_held_or_failing_retirement_keeps_the_work_pending() {
    let w = world().await;
    let editor = w.fx.cx_of(EDITOR).await;
    let (old, current) = (Uuid::now_v7(), Uuid::now_v7());
    w.recorder.allow(old, &w.key);
    w.recorder.allow(current, &w.key);
    w.service.set_thumbnail(&editor, &w.key, old).await.unwrap();
    w.recorder.failing.store(true, Ordering::SeqCst);
    w.service
        .set_thumbnail(&editor, &w.key, current)
        .await
        .unwrap();
    assert_eq!(pending_of(&w).await, vec![old]);

    let note: BoardItem = serde_json::from_value(serde_json::json!({
        "id": "aaaaaaaaaaaa", "t": "sticky", "x": 10.0, "y": 20.0, "w": 100.0, "h": 100.0,
        "z": "a0", "s": {"c": "yellow"}, "text": "Ask Rowan Vale about the launch",
    }))
    .unwrap();
    w.fx.docs.seed(w.id, &[note]);
    w.fx.project(w.id).await;
    let handler = BoardsPrivacy::new(deps_of(&w));
    let p = pcx(&w.fx, LegalHolds::empty());
    let mut subject = SubjectIdentifiers::new(SubjectKind::Staff);
    subject.names = vec!["Rowan Vale".to_owned()];
    let subject = subject.normalized();
    let report = handler
        .erase(&p, &subject, EraseMode::Pseudonymize)
        .await
        .unwrap();
    // The failing service leaves both the replaced and the cleared thumbnail pending.
    let mut pending = pending_of(&w).await;
    pending.sort();
    let mut want = vec![old, current];
    want.sort();
    assert_eq!(pending, want);
    assert!(
        format!("{report:?}").contains("Retained"),
        "the pending files are reported: {report:?}"
    );
    assert!(w.recorder.retired.lock().unwrap().is_empty());
}

#[tokio::test]
async fn erasure_of_a_held_thumbnail_drops_the_reference_and_keeps_the_obligation() {
    let w = world().await;
    let editor = w.fx.cx_of(EDITOR).await;
    let (old, current) = (Uuid::now_v7(), Uuid::now_v7());
    w.recorder.allow(old, &w.key);
    w.recorder.allow(current, &w.key);
    w.service.set_thumbnail(&editor, &w.key, old).await.unwrap();
    w.service
        .set_thumbnail(&editor, &w.key, current)
        .await
        .unwrap();
    assert!(pending_of(&w).await.is_empty());
    w.recorder.held.lock().unwrap().insert(current);
    let note: BoardItem = serde_json::from_value(serde_json::json!({
        "id": "aaaaaaaaaaaa", "t": "sticky", "x": 10.0, "y": 20.0, "w": 100.0, "h": 100.0,
        "z": "a0", "s": {"c": "yellow"}, "text": "Ask Rowan Vale about the launch",
    }))
    .unwrap();
    w.fx.docs.seed(w.id, &[note]);
    w.fx.project(w.id).await;
    let handler = BoardsPrivacy::new(deps_of(&w));
    let p = pcx(&w.fx, LegalHolds::empty());
    let mut subject = SubjectIdentifiers::new(SubjectKind::Staff);
    subject.names = vec!["Rowan Vale".to_owned()];
    let subject = subject.normalized();
    let report = handler
        .erase(&p, &subject, EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(thumbnail_of(&w).await, None);
    assert_eq!(pending_of(&w).await, vec![current], "held: kept for later");
    assert!(
        format!("{report:?}").contains("Retained"),
        "the held file is reported: {report:?}"
    );
    w.recorder.held.lock().unwrap().clear();
    assert_eq!(
        wrapt_boards::settle_thumbnail_retirements(&deps_of(&w))
            .await
            .unwrap(),
        0
    );
    assert_eq!(*w.recorder.retired.lock().unwrap(), vec![old, current]);
    assert!(pending_of(&w).await.is_empty());
}
