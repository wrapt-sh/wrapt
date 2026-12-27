//! The projection (plan BD1b task 6): `boards.project` writes `item_index`, `item_count`, the
//! link graph and the compaction watermark from the live document, emits `boards.board.edited`
//! once per burst, and the search provider reads the result.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use uuid::Uuid;
use wrapt_boards::collab::{BoardMeta, JobTrigger, ProjectionTrigger};
use wrapt_boards::{BoardDocs, ItemOp};
use wrapt_boards_api::BoardItem;
use wrapt_collab::{DocMeta, Watermark};
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_search_api::{Anchor, Part, Visibility};

use crate::support::{Fx, user};

const MAYA: u128 = 2;
const NOOR: u128 = 3;

fn item(value: serde_json::Value) -> BoardItem {
    serde_json::from_value(value).unwrap()
}

fn sticky(id: &str, text: &str) -> BoardItem {
    item(
        json!({"id": id, "t": "sticky", "x": 10.0, "y": 20.0, "w": 100.0, "h": 80.0,
        "s": {"c": "yellow"}, "text": text}),
    )
}

fn set(fields: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    match fields {
        serde_json::Value::Object(map) => map,
        _ => panic!("an object"),
    }
}

struct IndexRow {
    item_id: String,
    kind: String,
    text: String,
    reference: Option<String>,
    frame: Option<String>,
    bbox: [f64; 4],
}

type Tuple = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    f64,
    f64,
    f64,
    f64,
);

async fn index(fx: &Fx, board: Uuid) -> Vec<IndexRow> {
    let rows: Vec<Tuple> = sqlx::query_as(
        "SELECT item_id, type, text, ref, frame_id, bbox_x, bbox_y, bbox_w, bbox_h
             FROM boards.item_index WHERE board_id = $1 ORDER BY item_id",
    )
    .bind(board)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    rows.into_iter()
        .map(
            |(item_id, kind, text, reference, frame, x, y, w, h)| IndexRow {
                item_id,
                kind,
                text,
                reference,
                frame,
                bbox: [x, y, w, h],
            },
        )
        .collect()
}

/// The `board_item` links out of `board`: (target key, anchor key), sorted.
async fn links(fx: &Fx, board: Uuid) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT t.prefix || '-' || t.number, l.anchor_key
         FROM graph.link l JOIN graph.entity t ON t.id = l.to_id
         WHERE l.from_id = $1 AND l.kind = 'board_item' ORDER BY 1, 2",
    )
    .bind(board)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn row_of(fx: &Fx, board: Uuid) -> (i32, i64, i64) {
    sqlx::query_as("SELECT item_count, projected_seq, version FROM boards.board WHERE id = $1")
        .bind(board)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_projection_indexes_text_references_frames_and_boxes() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Plan").await;
    let id = board.id.as_uuid();
    let items = vec![
        item(
            json!({"id": "frame0000001", "t": "frame", "x": 100.0, "y": 200.0,
            "w": 600.0, "h": 400.0, "text": "Sprint"}),
        ),
        item(
            json!({"id": "child0000001", "t": "sticky", "x": 10.0, "y": 20.0, "w": 100.0,
            "h": 80.0, "p": "frame0000001", "text": "**Ship** the *beta*"}),
        ),
        item(
            json!({"id": "card00000001", "t": "ref_card", "x": 0.0, "y": 0.0, "w": 240.0,
            "h": 120.0, "d": {"ref": "T-1"}}),
        ),
        item(json!({"id": "conn00000001", "t": "connector",
            "c": {"a": {"x": 0.0, "y": 0.0}, "b": {"x": 50.0, "y": 80.0}, "lb": "blocks"}})),
    ];
    fx.docs.seed(id, &items);
    fx.project(id).await;
    let rows = index(&fx, id).await;
    assert_eq!(rows.len(), 4);
    let child = rows.iter().find(|r| r.item_id == "child0000001").unwrap();
    assert_eq!(child.kind, "sticky");
    assert_eq!(
        child.text, "Ship the beta",
        "Markdown reduced to plain text"
    );
    assert_eq!(child.frame.as_deref(), Some("frame0000001"));
    assert_eq!(
        child.bbox,
        [110.0, 220.0, 100.0, 80.0],
        "a child's box is in world coordinates"
    );
    let card = rows.iter().find(|r| r.item_id == "card00000001").unwrap();
    assert_eq!(card.reference.as_deref(), Some("T-1"));
    let conn = rows.iter().find(|r| r.item_id == "conn00000001").unwrap();
    assert_eq!(conn.text, "blocks", "a connector label is searchable");
    assert_eq!(conn.bbox, [0.0, 0.0, 50.0, 80.0]);
    let (count, _, _) = row_of(&fx, id).await;
    assert_eq!(count, 4, "item_count follows the document");
    // Removing an item removes its row and the count follows.
    fx.docs
        .apply_ops(
            id,
            vec![ItemOp::Remove("child0000001".into())],
            fx.cx_of(MAYA).await.actor(),
        )
        .await
        .unwrap();
    fx.project(id).await;
    assert_eq!(index(&fx, id).await.len(), 3);
    assert_eq!(row_of(&fx, id).await.0, 3);
}

#[tokio::test]
async fn links_follow_ref_cards_and_chips_with_the_item_as_anchor() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Plan").await; // B-1
    let target_a = fx.board(NOOR, "Target A").await; // B-2
    let target_b = fx.board(NOOR, "Target B").await; // B-3
    let id = board.id.as_uuid();
    fx.docs.seed(
        id,
        &[
            sticky("sticky000001", "see [[B-2]] and [[B-99]]"),
            item(
                json!({"id": "card00000001", "t": "ref_card", "x": 0.0, "y": 0.0,
                "w": 240.0, "h": 120.0, "d": {"ref": "B-3"}}),
            ),
        ],
    );
    fx.project(id).await;
    assert_eq!(
        links(&fx, id).await,
        [
            ("B-2".to_owned(), "f:sticky000001".to_owned()),
            ("B-3".to_owned(), "f:card00000001".to_owned()),
        ],
        "an unknown target (B-99) gives no link"
    );
    // Add a chip in another item to B-2, then drop the card and the first chip.
    let actor = fx.cx_of(MAYA).await;
    fx.docs
        .apply_ops(
            id,
            vec![
                ItemOp::Add(Box::new(sticky("sticky000002", "also [[B-2]]"))),
                ItemOp::Remove("card00000001".into()),
                ItemOp::Set {
                    id: "sticky000001".into(),
                    set: set(json!({"text": "no chips now"})),
                    unset: vec![],
                },
            ],
            actor.actor(),
        )
        .await
        .unwrap();
    fx.project(id).await;
    assert_eq!(
        links(&fx, id).await,
        [("B-2".to_owned(), "f:sticky000002".to_owned())],
        "the diff adds the new link and removes the stale ones"
    );
    // The same set again changes nothing (no duplicate links, no extra events).
    let before = fx.events_of("graph.link.created").await.len();
    fx.project(id).await;
    assert_eq!(fx.events_of("graph.link.created").await.len(), before);
    let _ = (target_a, target_b);
}

#[tokio::test]
async fn the_edited_event_comes_once_per_burst_with_counts_and_authors() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Plan").await;
    let id = board.id.as_uuid();
    // The document's updates carry their authors; the projection names them.
    let seq: i64 = sqlx::query_scalar(
        "INSERT INTO boards.doc_update (doc_id, update, actor_ids) VALUES ($1, '\\x00', $2)
         RETURNING seq",
    )
    .bind(id)
    .bind(vec![user(MAYA).as_uuid(), user(NOOR).as_uuid()])
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE boards.board SET doc_seq = $2 WHERE id = $1")
        .bind(id)
        .bind(seq)
        .execute(fx.test.admin())
        .await
        .unwrap();
    // A burst of many changes is one projection run and so one event.
    let burst: Vec<BoardItem> = (0..5)
        .map(|n| sticky(&format!("sticky{n:06}"), "x"))
        .chain([item(
            json!({"id": "frame0000001", "t": "frame", "x": 0.0, "y": 0.0,
            "w": 300.0, "h": 300.0}),
        )])
        .collect();
    fx.docs.seed(id, &burst);
    fx.project(id).await;
    fx.project(id).await; // nothing changed: no event
    let events = fx.events_of("boards.board.edited").await;
    assert_eq!(events.len(), 1, "{events:?}");
    let payload = &events[0]["payload"];
    assert_eq!(payload["added"], json!({"sticky": 5, "frame": 1}));
    assert_eq!(payload["changed"], json!({}));
    assert_eq!(payload["deleted"], json!({}));
    assert_eq!(payload["item_count"], 6);
    let mut authors: Vec<String> = payload["authors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect();
    authors.sort();
    let mut expected = vec![
        user(MAYA).as_uuid().to_string(),
        user(NOOR).as_uuid().to_string(),
    ];
    expected.sort();
    assert_eq!(authors, expected);
    assert!(
        payload.get("text").is_none(),
        "no item content in the event"
    );
    // The next burst: one text change and one delete.
    let cx = fx.cx_of(MAYA).await;
    fx.docs
        .apply_ops(
            id,
            vec![
                ItemOp::Set {
                    id: "sticky000000".into(),
                    set: set(json!({"text": "changed"})),
                    unset: vec![],
                },
                ItemOp::Remove("sticky000001".into()),
            ],
            cx.actor(),
        )
        .await
        .unwrap();
    fx.project(id).await;
    let events = fx.events_of("boards.board.edited").await;
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["payload"]["changed"], json!({"sticky": 1}));
    assert_eq!(events[1]["payload"]["deleted"], json!({"sticky": 1}));
}

#[tokio::test]
async fn an_edit_moves_the_boards_version_and_edit_time_but_no_change_does_not() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Plan").await;
    let id = board.id.as_uuid();
    fx.docs.seed(id, &[sticky("sticky000001", "a")]);
    fx.clock.advance(jiff::SignedDuration::from_secs(30));
    fx.project(id).await;
    let (_, _, version) = row_of(&fx, id).await;
    assert_eq!(version, board.version.get() + 1);
    fx.project(id).await;
    assert_eq!(
        row_of(&fx, id).await.2,
        version,
        "unchanged index, same version"
    );
    let cx = fx.cx_of(MAYA).await;
    let after = fx.service.get(&cx, &board.key).await.unwrap();
    assert!(after.updated_at > board.updated_at);
    assert_eq!(after.item_count, 1);
}

#[tokio::test]
async fn the_compaction_watermark_is_the_projected_sequence() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Plan").await;
    let id = board.id.as_uuid();
    let cx = Ctx::system("boards.tests", fx.clock.clone());
    let mark = |fx: &Fx| {
        let db = fx.test.db().clone();
        let cx = cx.clone();
        async move {
            let mut tx = Tx::begin(&db, wrapt_boards::SCHEMA, &cx).await.unwrap();
            let mark = BoardMeta.compaction_watermark(&mut tx, id).await.unwrap();
            tx.rollback().await.unwrap();
            mark
        }
    };
    assert_eq!(
        mark(&fx).await,
        Watermark::Nothing,
        "never projected: nothing may fold"
    );
    sqlx::query("UPDATE boards.board SET doc_seq = 7 WHERE id = $1")
        .bind(id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.docs.seed(id, &[sticky("sticky000001", "a")]);
    fx.project(id).await;
    assert_eq!(mark(&fx).await, Watermark::Upto(7));
    // A later flush moves doc_seq but not the watermark until the projection runs again.
    sqlx::query("UPDATE boards.board SET doc_seq = 9 WHERE id = $1")
        .bind(id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(mark(&fx).await, Watermark::Upto(7));
    fx.project(id).await;
    assert_eq!(mark(&fx).await, Watermark::Upto(9));
}

async fn pending_projections(fx: &Fx, board: Uuid) -> Vec<(String, f64)> {
    sqlx::query_as(
        "SELECT state, EXTRACT(EPOCH FROM (run_at - created_at))::float8 FROM jobs.job
         WHERE kind = 'boards.project' AND args ->> 'board_id' = $1 ORDER BY created_at",
    )
    .bind(board.to_string())
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_flush_enqueues_one_debounced_projection_per_burst() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Plan").await;
    let id = board.id.as_uuid();
    let late = wrapt_jobs::LateJobs::new();
    late.bind(&fx.jobs);
    let trigger = JobTrigger::new(late);
    let cx = Ctx::system("boards.tests", fx.clock.clone());
    let flush = |seq: i64, human: bool| {
        let (db, cx, trigger) = (fx.test.db().clone(), cx.clone(), &trigger);
        async move {
            let mut tx = Tx::begin(&db, wrapt_boards::SCHEMA, &cx).await.unwrap();
            sqlx::query("UPDATE boards.board SET doc_seq = $2 WHERE id = $1")
                .bind(id)
                .bind(seq)
                .execute(&mut *tx)
                .await
                .unwrap();
            trigger.changed(&mut tx, id, seq, human).await.unwrap();
            tx.commit().await.unwrap();
        }
    };
    flush(1, true).await;
    flush(2, true).await;
    flush(3, true).await;
    let jobs = pending_projections(&fx, id).await;
    assert_eq!(jobs.len(), 1, "a burst is one job: {jobs:?}");
    assert_eq!(jobs[0].0, "available");
    assert!(
        (jobs[0].1 - 2.0).abs() < 0.01,
        "debounced by two seconds: {jobs:?}"
    );
    // The job runs once the delay has passed and projects; the next burst gets its own job.
    fx.docs.seed(id, &[sticky("sticky000001", "a")]);
    fx.clock.advance(jiff::SignedDuration::from_secs(3));
    fx.drain().await;
    assert_eq!(
        row_of(&fx, id).await.1,
        3,
        "projected up to the flushed sequence"
    );
    flush(4, true).await;
    assert_eq!(pending_projections(&fx, id).await.len(), 2);
    // A server operation is not debounced.
    flush(5, false).await;
}

#[tokio::test]
async fn server_operations_project_before_they_return() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Plan").await;
    let cx = fx.cx_of(MAYA).await;
    fx.docs.seed(
        board.id.as_uuid(),
        &[
            sticky("sticky000001", "alpha"),
            sticky("sticky000002", "beta [[B-1]]"),
        ],
    );
    let copy = fx
        .service
        .duplicate(&cx, &board.key, wrapt_boards_api::DuplicateBoard::default())
        .await
        .unwrap();
    let rows = index(&fx, copy.id.as_uuid()).await;
    assert_eq!(
        rows.len(),
        2,
        "the copy is indexed without waiting for a job"
    );
    assert_eq!(row_of(&fx, copy.id.as_uuid()).await.0, 2);
}

#[tokio::test]
async fn search_documents_carry_the_boards_acl_title_and_item_text() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let open = fx.board(MAYA, "Roadmap").await;
    let secret = fx
        .service
        .create(
            &cx,
            wrapt_boards_api::CreateBoard {
                title: Some("Layoffs".into()),
                visibility: Some(wrapt_boards_api::BoardVisibility::Restricted),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    fx.docs.seed(
        open.id.as_uuid(),
        &[
            sticky("sticky000001", "pricing page"),
            sticky("sticky000002", ""),
        ],
    );
    fx.docs
        .seed(secret.id.as_uuid(), &[sticky("sticky000001", "names")]);
    fx.project(open.id.as_uuid()).await;
    fx.project(secret.id.as_uuid()).await;
    let provider = wrapt_boards::search_provider(fx.test.db().clone());
    let system = Ctx::system("boards.tests.search", fx.clock.clone());

    let docs = provider
        .documents(&system, open.id.as_uuid())
        .await
        .unwrap()
        .expect("a live board");
    assert_eq!(docs.reference.to_string(), "B-1");
    assert_eq!(docs.kind, "board");
    let main = docs.docs.iter().find(|d| d.part == Part::Main).unwrap();
    assert_eq!(main.title, "Roadmap");
    assert!(
        main.body.contains("pricing page"),
        "item text is in the main body"
    );
    assert_eq!(main.acl.visibility, Visibility::Org);
    let block = docs.docs.iter().find(|d| d.part == Part::Block).unwrap();
    assert_eq!(
        block.anchor,
        Some(Anchor::Block {
            block_id: "sticky000001".into()
        }),
        "a hit opens B-n#item"
    );
    assert_eq!(
        docs.docs.iter().filter(|d| d.part == Part::Block).count(),
        1,
        "empty items have no part"
    );

    // A restricted board is restricted in every document, to its principals only.
    let docs = provider
        .documents(&system, secret.id.as_uuid())
        .await
        .unwrap()
        .unwrap();
    assert!(!docs.docs.is_empty());
    for doc in &docs.docs {
        assert_eq!(doc.acl.visibility, Visibility::Restricted);
        assert_eq!(doc.acl.principals, vec![user(MAYA).as_uuid()]);
        assert!(!doc.acl.principals.contains(&user(NOOR).as_uuid()));
    }
    // A trashed board is gone from the index.
    fx.service.delete(&cx, &open.key, None).await.unwrap();
    assert!(
        provider
            .documents(&system, open.id.as_uuid())
            .await
            .unwrap()
            .is_none()
    );
    // The backfill lists boards.
    let ids = provider.list_ids(&system, "board", None, 10).await.unwrap();
    assert_eq!(ids, vec![secret.id.as_uuid()]);
    assert_eq!(provider.module(), "boards");
    assert!(provider.triggers().contains(&"boards.board.edited"));
}

#[tokio::test]
async fn a_link_to_a_trashed_target_stays_until_the_document_drops_it() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Plan").await; // B-1
    let target = fx.board(NOOR, "Target").await; // B-2
    let id = board.id.as_uuid();
    fx.docs.seed(id, &[sticky("sticky000001", "see [[B-2]]")]);
    fx.project(id).await;
    assert_eq!(links(&fx, id).await.len(), 1);
    let noor = fx.cx_of(NOOR).await;
    fx.service.delete(&noor, &target.key, None).await.unwrap();
    fx.project(id).await;
    assert_eq!(
        links(&fx, id).await.len(),
        1,
        "the target is only in the trash: its link is kept"
    );
    // The document drops the chip: the link goes, whatever the target's state.
    let cx = fx.cx_of(MAYA).await;
    fx.docs
        .apply_ops(id, vec![ItemOp::Remove("sticky000001".into())], cx.actor())
        .await
        .unwrap();
    fx.project(id).await;
    assert!(links(&fx, id).await.is_empty());
}

/// Real documents whose next snapshot read can be replaced by an older one: an older projection
/// run that finishes after a newer one.
struct Replay {
    inner: std::sync::Arc<wrapt_boards::collab::YrsDocs>,
    next: std::sync::Mutex<Option<wrapt_boards::DocItems>>,
}

#[async_trait::async_trait]
impl BoardDocs for Replay {
    async fn load_items(&self, board: Uuid) -> Result<Vec<BoardItem>, wrapt_boards::DocsError> {
        self.inner.load_items(board).await
    }
    async fn load_snapshot(
        &self,
        board: Uuid,
    ) -> Result<wrapt_boards::DocItems, wrapt_boards::DocsError> {
        let replay = self.next.lock().unwrap().take();
        match replay {
            Some(old) => Ok(old),
            None => self.inner.load_snapshot(board).await,
        }
    }
    async fn decode_state(&self, s: &[u8]) -> Result<Vec<BoardItem>, wrapt_boards::DocsError> {
        self.inner.decode_state(s).await
    }
    async fn apply_ops(
        &self,
        board: Uuid,
        ops: Vec<ItemOp>,
        actor: &wrapt_core::actor::Actor,
    ) -> Result<i64, wrapt_boards::DocsError> {
        self.inner.apply_ops(board, ops, actor).await
    }
    async fn full_state(
        &self,
        board: Uuid,
    ) -> Result<wrapt_boards::DocState, wrapt_boards::DocsError> {
        self.inner.full_state(board).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_projection_never_overwrites_a_newer_one() {
    use std::sync::{Arc, Mutex};
    let replay: Arc<Mutex<Option<Arc<Replay>>>> = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&replay);
    let real = crate::real_docs::Real::new()
        .await
        .layered(move |docs| {
            let layer = Arc::new(Replay {
                inner: docs,
                next: Mutex::new(None),
            });
            *slot.lock().unwrap() = Some(Arc::clone(&layer));
            layer
        })
        .await;
    let layer = replay.lock().unwrap().clone().unwrap();
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    real.docs
        .apply_ops(
            id,
            vec![ItemOp::Add(Box::new(sticky("aaaaaaaaaaaa", "first")))],
            cx.actor(),
        )
        .await
        .unwrap();
    // The older run reads its snapshot now ...
    let old = real.docs.load_snapshot(id).await.unwrap();
    // ... the document moves on and a newer run finishes first ...
    real.docs
        .apply_ops(
            id,
            vec![ItemOp::Set {
                id: "aaaaaaaaaaaa".to_owned(),
                set: set(json!({"text": "second"})),
                unset: Vec::new(),
            }],
            cx.actor(),
        )
        .await
        .unwrap();
    fx.project(id).await;
    let (seq_newer,): (i64,) =
        sqlx::query_as("SELECT projected_seq FROM boards.board WHERE id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(index(fx, id).await[0].text, "second");
    // ... and then the older run, which had read its snapshot before, completes.
    *layer.next.lock().unwrap() = Some(old);
    fx.project(id).await;
    assert_eq!(
        index(fx, id).await[0].text,
        "second",
        "the older run did not overwrite the index"
    );
    let (seq_after,): (i64,) =
        sqlx::query_as("SELECT projected_seq FROM boards.board WHERE id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(seq_after, seq_newer);
    assert!(seq_newer > 0);
    real.stop().await;
}
