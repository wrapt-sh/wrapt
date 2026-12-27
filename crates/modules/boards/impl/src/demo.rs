//! The demo dataset (OS6f, ADR-0120 section 7): one fictional planning board in the first
//! project, with a frame, stickies, a card and a connector, tagged in `boards.demo_record`,
//! removable again.
//!
//! `apply_demo` holds a transaction-scoped advisory lock for the whole run (a second apply
//! waits, finds the tag and skips), creates the board through the service's create path with its
//! items prepared (so the items and the projection are in place before it returns) and tags it
//! straight after with the board's version and document sequence. A crash between the two leaves
//! an untagged ordinary board, which is never removed. No idempotency keys: the tag is the guard.
//!
//! `remove_demo` takes each tag in reverse creation order in one transaction that holds the
//! document's write barrier and the board row `FOR UPDATE`, checks that the board is live, its
//! version equals the tag and its document sequence has not moved past it (a collaborative edit
//! moves the sequence first; the version follows only when the projection sees an indexed change),
//! and trashes it through the service's own delete code in that transaction. Anything else is
//! kept: its tag is dropped, so it becomes an ordinary board.
use serde_json::json;
use uuid::Uuid;
use wrapt_boards_api::{BoardItem, BoardsError, CreateBoard, PREFIX};
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;

use crate::BoardsDeps;
use crate::repo::{Which, parse_key};
use crate::service::{Failure, Service, unavailable};

/// The advisory lock that serializes the module's demo applies.
const APPLY_LOCK: &str = "boards.demo.apply";
/// The tag kind of a board.
const KIND: &str = "board";
/// The slug of the board.
const SLUG: &str = "planning";
/// The board's title.
const TITLE: &str = "Spring open house planning";

/// What `remove_demo` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DemoRemoval {
    /// Boards trashed.
    pub removed: u32,
    /// Tagged boards kept (edited, trashed or gone).
    pub kept: u32,
}

fn items() -> Result<Vec<BoardItem>, BoardsError> {
    let value = json!([
        {"id": "dm0000000001", "t": "text", "x": 0, "y": -140, "w": 760, "h": 80, "z": "a01",
         "text": "Plan the spring open house", "s": {"fs": "xl"}},
        {"id": "dm0000000002", "t": "frame", "x": 0, "y": 0, "w": 660, "h": 300, "z": "a02",
         "d": {"title": "Next steps"}, "pr": "a01", "s": {"fill": "grey"}},
        {"id": "dm0000000003", "t": "sticky", "x": 30, "y": 80, "w": 160, "h": 140, "z": "a03",
         "text": "Draft the invitation", "p": "dm0000000002", "s": {"fill": "yellow"}},
        {"id": "dm0000000004", "t": "sticky", "x": 250, "y": 80, "w": 160, "h": 140, "z": "a04",
         "text": "Book the venue", "p": "dm0000000002", "s": {"fill": "green"}},
        {"id": "dm0000000005", "t": "sticky", "x": 470, "y": 80, "w": 160, "h": 140, "z": "a05",
         "text": "Send the invitations", "p": "dm0000000002", "s": {"fill": "blue"}},
        {"id": "dm0000000006", "t": "card", "x": 760, "y": 0, "w": 380, "h": 180, "z": "a06",
         "d": {"title": "Guest list", "body": "Collect names from every team and keep one shared list."}},
        {"id": "dm0000000007", "t": "connector", "x": 0, "y": 0, "w": 0, "h": 0, "z": "a07",
         "c": {"a": {"i": "dm0000000003", "s": "r", "o": 0.5, "pt": [190, 150]},
               "b": {"i": "dm0000000004", "s": "l", "o": 0.5, "pt": [250, 150]},
               "shape": "straight", "bh": "arrow"}}
    ]);
    serde_json::from_value(value).map_err(store)
}

fn failed(f: Failure) -> BoardsError {
    BoardsError::from(f)
}

fn store(e: impl std::fmt::Display) -> BoardsError {
    unavailable(e).into()
}

/// The write barrier of the board's document (the collaboration flush holds it per flush).
async fn barrier(tx: &mut Tx, board: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('boards.doc:' || $1, 0))")
        .bind(board.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Creates the demo board when it has no tag yet, in the first project, and tags it.
///
/// # Errors
/// `Unavailable` while the purge fence is set, or a service or store failure.
pub async fn apply_demo(deps: &BoardsDeps, cx: &Ctx) -> Result<u32, BoardsError> {
    let service = Service::new(deps.clone());
    let mut lock = service.begin_write(cx).await.map_err(failed)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(APPLY_LOCK)
        .execute(&mut *lock)
        .await
        .map_err(store)?;
    let result = run_apply(&service, cx).await;
    lock.rollback().await.map_err(store)?;
    result
}

async fn run_apply(service: &Service, cx: &Ctx) -> Result<u32, BoardsError> {
    service.enabled(cx)?;
    let mut tx = service.begin_write(cx).await.map_err(failed)?;
    let tagged: Option<String> =
        sqlx::query_scalar("SELECT entity_key FROM boards.demo_record WHERE slug = $1")
            .bind(SLUG)
            .fetch_optional(&mut *tx)
            .await
            .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    if tagged.is_some() {
        return Ok(0);
    }
    let prepared = Service::prepared_instance(cx, "example", TITLE, &items()?).map_err(failed)?;
    let board = service
        .board_create_from(
            cx,
            CreateBoard {
                title: Some(TITLE.to_owned()),
                description: Some(
                    "A few notes to show how a board looks. Change them or remove the board."
                        .to_owned(),
                ),
                project: Some(wrapt_projects_api::DEFAULT_PROJECT_ID.to_string()),
                ..CreateBoard::default()
            },
            Some(prepared),
            None,
        )
        .await
        .map_err(failed)?;
    tag(service, cx, &board.key, board.version.get()).await?;
    Ok(1)
}

/// Tags the board `key` with the version the seeder's own create returned and the document
/// sequence as it is now, under the document's write barrier. A person's edit that already moved
/// the stored version is not adopted: the tag stays older, so removal counts the board as edited.
async fn tag(service: &Service, cx: &Ctx, key: &str, version: i64) -> Result<(), BoardsError> {
    let number: i64 = key
        .trim_start_matches(&format!("{PREFIX}-"))
        .parse()
        .map_err(store)?;
    let mut tx = service.begin_write(cx).await.map_err(failed)?;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM boards.board WHERE number = $1")
        .bind(number)
        .fetch_one(&mut *tx)
        .await
        .map_err(store)?;
    barrier(&mut tx, id).await.map_err(store)?;
    sqlx::query(
        "INSERT INTO boards.demo_record (slug, entity_key, kind, version, doc_seq, created_at) \
         SELECT $1, $2, $3, $5::bigint, b.doc_seq, clock_timestamp() FROM boards.board b \
         WHERE b.id = $4",
    )
    .bind(SLUG)
    .bind(key)
    .bind(KIND)
    .bind(id)
    .bind(version)
    .execute(&mut *tx)
    .await
    .map_err(store)?;
    tx.commit().await.map_err(store)?;
    Ok(())
}

/// Removes the tagged boards that nobody edited, newest first; keeps and reports the rest.
///
/// # Errors
/// `Unavailable` while the purge fence is set, or a store failure.
pub async fn remove_demo(deps: &BoardsDeps, cx: &Ctx) -> Result<DemoRemoval, BoardsError> {
    let service = Service::new(deps.clone());
    service.enabled(cx)?;
    let mut tx = service.begin_write(cx).await.map_err(failed)?;
    let slugs: Vec<String> = sqlx::query_scalar(
        "SELECT slug FROM boards.demo_record ORDER BY created_at DESC, slug DESC",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    let mut out = DemoRemoval::default();
    for slug in slugs {
        match remove_one(&service, cx, &slug).await? {
            Some(true) => out.removed += 1,
            Some(false) => out.kept += 1,
            None => {}
        }
    }
    Ok(out)
}

async fn drop_tag(tx: &mut Tx, slug: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM boards.demo_record WHERE slug = $1")
        .bind(slug)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// One tag: `Some(true)` removed, `Some(false)` kept, `None` taken by another remove.
async fn remove_one(service: &Service, cx: &Ctx, slug: &str) -> Result<Option<bool>, BoardsError> {
    let mut tx = service.begin_write(cx).await.map_err(failed)?;
    let tag: Option<(String, i64, Option<i64>)> = sqlx::query_as(
        "SELECT entity_key, version, doc_seq FROM boards.demo_record WHERE slug = $1 FOR UPDATE",
    )
    .bind(slug)
    .fetch_optional(&mut *tx)
    .await
    .map_err(store)?;
    let Some((key, tagged_version, tagged_seq)) = tag else {
        return Ok(None);
    };
    let row: Option<Uuid> = match parse_key(&key) {
        Some(Which::Number(number)) => {
            sqlx::query_scalar("SELECT id FROM boards.board WHERE number = $1")
                .bind(number)
                .fetch_optional(&mut *tx)
                .await
                .map_err(store)?
        }
        _ => None,
    };
    let Some(id) = row else {
        drop_tag(&mut tx, slug).await.map_err(store)?;
        tx.commit().await.map_err(store)?;
        return Ok(Some(false));
    };
    // The document's barrier first (as the flush takes it), then the row.
    barrier(&mut tx, id).await.map_err(store)?;
    let (version, seq, trashed): (i64, i64, bool) = sqlx::query_as(
        "SELECT version, doc_seq, deleted_at IS NOT NULL FROM boards.board WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .map_err(store)?;
    let untouched = !trashed && version == tagged_version && seq <= tagged_seq.unwrap_or(0);
    let mut removed = false;
    if untouched {
        let expected = Version::try_from(tagged_version).map_err(store)?;
        match service
            .delete_in(&mut tx, cx, Which::Id(id), None, Some(expected), None)
            .await
        {
            Ok(()) => removed = true,
            Err(Failure::Stale { .. }) => {}
            Err(other) => return Err(failed(other)),
        }
    }
    drop_tag(&mut tx, slug).await.map_err(store)?;
    tx.commit().await.map_err(store)?;
    Ok(Some(removed))
}

/// How many tags the module holds (every tagged board, whether or not it was later trashed or
/// edited).
///
/// # Errors
/// `Unavailable` while the purge fence is set, or a store failure.
pub async fn demo_status(deps: &BoardsDeps) -> Result<u64, BoardsError> {
    let cx = Ctx::system("boards.demo", deps.clock.clone());
    let service = Service::new(deps.clone());
    let mut tx = service.begin_write(&cx).await.map_err(failed)?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.demo_record")
        .fetch_one(&mut *tx)
        .await
        .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    Ok(u64::try_from(n).unwrap_or(0))
}
