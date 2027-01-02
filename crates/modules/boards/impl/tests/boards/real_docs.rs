//! Duplicate, versions and restore on the real document: the `yrs` runtime of Boards behind
//! `BoardDocs` (plan BD1b task 9), a leader running in the test process.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_boards::collab::{DocOps, NoProjection, YrsDocs, collab_runtime};
use wrapt_boards::{BoardDocs, DocsError, ItemOp};
use wrapt_boards_api::{BoardItem, DuplicateBoard, MAX_ITEMS, VersionKind};

use crate::support::{Fx, user};

const MAYA: u128 = 2;
const NOOR: u128 = 3;

/// A fixture over the real document store with its leader running.
pub(crate) struct Real {
    pub(crate) fx: Fx,
    pub(crate) docs: Arc<YrsDocs>,
    token: CancellationToken,
    task: Option<tokio::task::JoinHandle<Result<(), wrapt_collab::NotSaved>>>,
}

impl Real {
    pub(crate) async fn new() -> Self {
        let _ = tracing_subscriber::fmt()
            .with_env_filter("warn")
            .with_test_writer()
            .try_init();
        let fx = Fx::new().await;
        let runtime = collab_runtime(
            fx.deps.db.clone(),
            fx.deps.clock.clone(),
            fx.deps.settings.clone(),
            Arc::new(NoProjection),
            fx.deps.events.clone(),
            fx.deps.directory.clone(),
        );
        let token = CancellationToken::new();
        let task = {
            let (rt, token) = (Arc::clone(&runtime), token.clone());
            tokio::spawn(async move { rt.run(token).await })
        };
        for _ in 0..200 {
            if runtime.is_leader() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(runtime.is_leader(), "the runtime leads");
        let docs = Arc::new(YrsDocs::new(DocOps::with_runtime((*runtime).clone())));
        let fx = fx.with_docs(docs.clone()).await;
        Self {
            fx,
            docs,
            token,
            task: Some(task),
        }
    }

    /// The same fixture with the real documents behind `layer` (a wrapper under test).
    pub(crate) async fn layered(
        mut self,
        layer: impl FnOnce(Arc<YrsDocs>) -> Arc<dyn BoardDocs>,
    ) -> Self {
        self.fx = self.fx.with_docs(layer(self.docs.clone())).await;
        self
    }

    pub(crate) async fn stop(mut self) {
        self.token.cancel();
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(20), task).await;
        }
    }
}

fn item(id: &str, text: &str) -> BoardItem {
    serde_json::from_value(serde_json::json!({
        "id": id, "t": "sticky", "x": 10.0, "y": 20.0, "w": 100.0, "h": 100.0,
        "z": "a0", "s": {"c": "yellow"}, "text": text,
    }))
    .unwrap()
}

fn set(fields: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    match fields {
        serde_json::Value::Object(map) => map,
        _ => panic!("an object"),
    }
}

async fn sorted(docs: &YrsDocs, board: Uuid) -> Vec<BoardItem> {
    let mut items = docs.load_items(board).await.unwrap();
    items.sort_by(|a, b| a.id.cmp(&b.id));
    items
}

const A: &str = "aaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbb";
const C: &str = "cccccccccccc";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicating_a_board_copies_its_document() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    real.docs
        .apply_ops(
            id,
            vec![
                ItemOp::Add(Box::new(item(A, "One"))),
                ItemOp::Add(Box::new(item(B, "Two"))),
            ],
            cx.actor(),
        )
        .await
        .unwrap();
    let copy = fx
        .service
        .duplicate(&cx, &board.key, DuplicateBoard::default())
        .await
        .unwrap();
    assert_ne!(copy.id, board.id);
    assert_eq!(
        sorted(&real.docs, copy.id.as_uuid()).await,
        vec![item(A, "One"), item(B, "Two")],
        "ids and content are kept on a board copy"
    );
    // The copy is a document of its own: editing it leaves the source alone.
    real.docs
        .apply_ops(
            copy.id.as_uuid(),
            vec![ItemOp::Remove(A.to_owned())],
            cx.actor(),
        )
        .await
        .unwrap();
    assert_eq!(sorted(&real.docs, id).await.len(), 2);
    assert_eq!(sorted(&real.docs, copy.id.as_uuid()).await.len(), 1);
    real.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_version_is_saved_and_restored_as_a_forward_change() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    real.docs
        .apply_ops(
            id,
            vec![
                ItemOp::Add(Box::new(item(A, "One"))),
                ItemOp::Add(Box::new(item(B, "Two"))),
            ],
            cx.actor(),
        )
        .await
        .unwrap();
    let version = fx
        .service
        .create_version(&cx, &board.key, "Good state")
        .await
        .unwrap();
    assert_eq!((version.kind, version.item_count), (VersionKind::Manual, 2));

    real.docs
        .apply_ops(
            id,
            vec![
                ItemOp::Remove(B.to_owned()),
                ItemOp::Add(Box::new(item(C, "Three"))),
                ItemOp::Set {
                    id: A.to_owned(),
                    set: set(serde_json::json!({
                        "text": "One, edited", "s": {"c": "pink"}, "x": 99.0,
                    })),
                    unset: vec![],
                },
            ],
            cx.actor(),
        )
        .await
        .unwrap();

    // The restore must not hold the board row across its call into the leader: a lock held
    // there would wait for the leader's own lock on the same row until the request deadline.
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        fx.service.restore_version(&noor, &board.key, version.id),
    )
    .await
    .expect("the restore does not deadlock on the board row")
    .unwrap();
    assert_eq!(
        (outcome.restored, outcome.changed, outcome.removed),
        (1, 1, 1)
    );
    assert!(outcome.doc_seq.is_some());
    assert_eq!(
        sorted(&real.docs, id).await,
        vec![item(A, "One"), item(B, "Two")],
        "the version again, with the ids it had"
    );
    let after = fx.service.get(&noor, &board.key).await.unwrap();
    assert_eq!(after.updated_by, user(NOOR));
    let (doc_seq,): (i64,) = sqlx::query_as("SELECT doc_seq FROM boards.board WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        Some(doc_seq),
        outcome.doc_seq,
        "the board row follows the document"
    );
    // The rows carry the person who restored.
    let editors: Vec<(Vec<Uuid>,)> =
        sqlx::query_as("SELECT actor_ids FROM boards.doc_update WHERE doc_id = $1 ORDER BY seq")
            .bind(id)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(editors.last().unwrap().0, vec![user(NOOR).as_uuid()]);

    // Nothing differs now: nothing is applied.
    let again = fx
        .service
        .restore_version(&noor, &board.key, version.id)
        .await
        .unwrap();
    assert_eq!(again.doc_seq, None);
    real.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_keeps_what_a_concurrent_editor_changed_elsewhere() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    real.docs
        .apply_ops(
            id,
            vec![
                ItemOp::Add(Box::new(item(A, "One"))),
                ItemOp::Add(Box::new(item(B, "Two"))),
            ],
            cx.actor(),
        )
        .await
        .unwrap();
    let version = fx
        .service
        .create_version(&cx, &board.key, "v")
        .await
        .unwrap();
    // After the version `a` moves, `b` is recoloured; the restore brings `a` back to its place.
    real.docs
        .apply_ops(
            id,
            vec![
                ItemOp::Set {
                    id: A.to_owned(),
                    set: set(serde_json::json!({"x": 500.0})),
                    unset: vec![],
                },
                ItemOp::Set {
                    id: B.to_owned(),
                    set: set(serde_json::json!({"s": {"c": "pink"}})),
                    unset: vec![],
                },
            ],
            cx.actor(),
        )
        .await
        .unwrap();
    fx.service
        .restore_version(&cx, &board.key, version.id)
        .await
        .unwrap();
    let items = sorted(&real.docs, id).await;
    assert_eq!(items[0].x, 10.0);
    assert_eq!(items[1].s.get("c"), Some(&serde_json::json!("yellow")));
    real.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daily_job_takes_an_automatic_version_of_the_real_document() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Active").await;
    let id = board.id.as_uuid();
    let seq = real
        .docs
        .apply_ops(id, vec![ItemOp::Add(Box::new(item(A, "One")))], cx.actor())
        .await
        .unwrap();
    sqlx::query("UPDATE boards.board SET doc_seq = $2, updated_by = $3 WHERE id = $1")
        .bind(id)
        .bind(seq)
        .bind(user(NOOR).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let report = fx.run_job("boards.autoversion").await;
    assert_eq!(report.completed, 1, "{report:?}");
    let versions = fx.service.versions(&cx, &board.key).await.unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(
        (versions[0].kind, versions[0].item_count),
        (VersionKind::Auto, 1)
    );
    real.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_limits_are_refused_by_the_leader_and_nothing_is_written() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Big").await;
    let id = board.id.as_uuid();
    real.docs
        .apply_ops(id, vec![ItemOp::Add(Box::new(item(A, "One")))], cx.actor())
        .await
        .unwrap();
    let rows = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM boards.doc_update WHERE doc_id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap()
    };
    let before = rows().await;
    // One item over the limit.
    let too_many: Vec<ItemOp> = (0..MAX_ITEMS)
        .map(|k| ItemOp::Add(Box::new(item(&format!("{k:_>12}"), ""))))
        .collect();
    let error = real
        .docs
        .apply_ops(id, too_many, cx.actor())
        .await
        .unwrap_err();
    assert!(matches!(error, DocsError::Limit(_)), "{error:?}");
    // A text over 20,000 characters.
    let error = real
        .docs
        .apply_ops(
            id,
            vec![ItemOp::Set {
                id: A.to_owned(),
                set: set(serde_json::json!({"text": "x".repeat(20_001)})),
                unset: vec![],
            }],
            cx.actor(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, DocsError::Limit(_)), "{error:?}");
    // A duplicate id is invalid, not a limit.
    let error = real
        .docs
        .apply_ops(
            id,
            vec![ItemOp::Add(Box::new(item(A, "Again")))],
            cx.actor(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, DocsError::Invalid(_)), "{error:?}");
    assert_eq!(rows().await, before, "refused operations write nothing");
    assert_eq!(sorted(&real.docs, id).await, vec![item(A, "One")]);
    real.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoked_editor_cannot_apply_operations_that_were_authorized_before_the_revocation() {
    use wrapt_boards_api::{BoardPatch, BoardRole};
    let real = Real::new().await;
    let fx = &real.fx;
    let maya = fx.cx_of(MAYA).await;
    let noor = fx.cx_of(NOOR).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    real.docs
        .apply_ops(
            id,
            vec![ItemOp::Add(Box::new(item(A, "One")))],
            maya.actor(),
        )
        .await
        .unwrap();
    // Everyone in the organization edits the board (`org_role` editor): Noor may write.
    real.docs
        .apply_ops_as_caller(id, vec![ItemOp::Add(Box::new(item(B, "Two")))], &noor)
        .await
        .unwrap();
    // The owner lowers everyone to viewer after the service has authorized Noor's operation but
    // before the actor applies it: the actor's own check inside the fence refuses it.
    fx.service
        .update(
            &maya,
            &board.key,
            BoardPatch {
                org_role: Some(BoardRole::Viewer),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    let before = sorted(&real.docs, id).await;
    let error = real
        .docs
        .apply_ops_as_caller(
            id,
            vec![
                ItemOp::Add(Box::new(item(C, "Three"))),
                ItemOp::Remove(A.to_owned()),
            ],
            &noor,
        )
        .await
        .unwrap_err();
    assert_eq!(error, DocsError::Denied);
    assert_eq!(
        sorted(&real.docs, id).await,
        before,
        "the document is unchanged"
    );
    // Maintenance still works as the platform, and the owner is unaffected.
    real.docs
        .apply_ops_as_caller(id, vec![ItemOp::Add(Box::new(item(C, "Three")))], &maya)
        .await
        .unwrap();
    real.docs
        .apply_ops(id, vec![ItemOp::Remove(C.to_owned())], maya.actor())
        .await
        .unwrap();
    real.stop().await;
}

const CONN: &str = "dddddddddddd";
const LABEL: &str = "Handoff with Rowan Vale";

/// A browser-shaped document: a sticky and a connector whose label `c.lb` is a `Y.XmlFragment`
/// of paragraphs, as the web engine writes it.
pub(crate) fn browser_doc_with_label(label: &str) -> Vec<u8> {
    use wrapt_doc_format::model::Node;
    use yrs::{Any, Map as _, MapPrelim, Transact, XmlFragmentPrelim};
    let doc = wrapt_doc_format::yjs::new_doc(Some(77));
    let items = doc.get_or_insert_map("items");
    let meta = doc.get_or_insert_map("meta");
    {
        let mut txn = doc.transact_mut();
        meta.insert(&mut txn, "v", Any::from(1_i64));
        meta.insert(&mut txn, "bg", Any::from("dots"));
        let sticky = items.insert(
            &mut txn,
            A.to_owned(),
            MapPrelim::from([("t", Any::from("sticky"))]),
        );
        sticky.insert(
            &mut txn,
            "g",
            Any::from_json("[10.0, 20.0, 100.0, 100.0, 0.0, null]").unwrap(),
        );
        sticky.insert(&mut txn, "z", Any::from("a0"));
        sticky.insert(&mut txn, "s", MapPrelim::from([("c", Any::from("yellow"))]));
        sticky.insert(&mut txn, "d", MapPrelim::from([("k", Any::from("v"))]));
        sticky.insert(&mut txn, "tx", XmlFragmentPrelim::default());
        let conn = items.insert(
            &mut txn,
            CONN.to_owned(),
            MapPrelim::from([("t", Any::from("connector"))]),
        );
        conn.insert(
            &mut txn,
            "g",
            Any::from_json("[0.0, 0.0, 0.0, 0.0, 0.0, null]").unwrap(),
        );
        conn.insert(&mut txn, "z", Any::from("a1"));
        let c = conn.insert(
            &mut txn,
            "c",
            MapPrelim::from([
                (
                    "a",
                    Any::from_json(r#"{"i":"aaaaaaaaaaaa","s":"auto","o":0.5}"#).unwrap(),
                ),
                ("b", Any::from_json(r#"{"x":300.0,"y":40.0}"#).unwrap()),
                ("shape", Any::from("elbow")),
            ]),
        );
        let lb = c.insert(&mut txn, "lb", XmlFragmentPrelim::default());
        let paragraph = Node::with_content(
            "doc",
            vec![Node::with_content("paragraph", vec![Node::text(label)])],
        );
        wrapt_doc_format::yjs::write(&mut txn, &lb, &paragraph);
    }
    wrapt_doc_format::yjs::encode_state(&doc)
}

async fn seed_browser_doc(fx: &Fx, board: Uuid, label: &str) {
    use wrapt_core::time::Clock as _;
    use yrs::ReadTxn;
    use yrs::updates::encoder::Encode;
    let state = browser_doc_with_label(label);
    let doc = wrapt_doc_format::yjs::doc_from_update(&state).unwrap();
    let sv = yrs::Transact::transact(&doc).state_vector().encode_v1();
    sqlx::query(
        "INSERT INTO boards.doc_snapshot (doc_id, upto_seq, state, state_vector, created_at)
         VALUES ($1, 0, $2, $3, $4)
         ON CONFLICT (doc_id) DO UPDATE SET state = EXCLUDED.state,
             state_vector = EXCLUDED.state_vector",
    )
    .bind(board)
    .bind(zstd::bulk::compress(&state, 3).unwrap())
    .bind(sv)
    .bind(fx.clock.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

fn label_of(items: &[BoardItem]) -> Option<String> {
    items
        .iter()
        .find(|i| i.id == CONN)
        .and_then(|i| i.c.as_ref())
        .and_then(|c| c.lb.clone())
}

/// Whether the connector's `c.lb` in an encoded state is a fragment (not a scalar).
fn label_is_fragment(state: &[u8]) -> bool {
    use yrs::{Map as _, Out, Transact};
    let doc = wrapt_doc_format::yjs::doc_from_update(state).unwrap();
    let items = doc.get_or_insert_map("items");
    let txn = doc.transact();
    let Some(Out::YMap(conn)) = items.get(&txn, CONN) else {
        return false;
    };
    let Some(Out::YMap(c)) = conn.get(&txn, "c") else {
        return false;
    };
    matches!(c.get(&txn, "lb"), Some(Out::YXmlFragment(_)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connector_labels_cross_the_document_boundary_in_both_directions() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Handoffs").await;
    let id = board.id.as_uuid();
    seed_browser_doc(fx, id, LABEL).await;

    // Read: the browser's fragment is the portable `lb` Markdown text.
    let items = real.docs.load_items(id).await.unwrap();
    assert_eq!(label_of(&items).as_deref(), Some(LABEL), "{items:?}");

    // Projection: the index text carries the label.
    fx.project(id).await;
    let indexed: String = sqlx::query_scalar(
        "SELECT text FROM boards.item_index WHERE board_id = $1 AND item_id = $2",
    )
    .bind(id)
    .bind(CONN)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(indexed.contains("Rowan Vale"), "{indexed}");

    // Copy: the label survives and is written back as a fragment.
    let copy = fx
        .service
        .duplicate(&cx, &board.key, DuplicateBoard::default())
        .await
        .unwrap();
    let copied = real.docs.load_items(copy.id.as_uuid()).await.unwrap();
    assert_eq!(label_of(&copied).as_deref(), Some(LABEL), "{copied:?}");
    let state = real.docs.full_state(copy.id.as_uuid()).await.unwrap();
    assert!(
        label_is_fragment(&state.bytes),
        "the copy writes lb as a fragment"
    );

    // Restore: a version taken now brings a changed label back.
    let version = fx
        .service
        .create_version(&cx, &board.key, "With label")
        .await
        .unwrap();
    real.docs
        .apply_ops(
            id,
            vec![ItemOp::Set {
                id: CONN.to_owned(),
                set: set(serde_json::json!({"c": {
                    "a": {"i": A, "s": "auto", "o": 0.5},
                    "b": {"x": 300.0, "y": 40.0},
                    "shape": "elbow",
                    "lb": "Changed",
                }})),
                unset: Vec::new(),
            }],
            cx.actor(),
        )
        .await
        .unwrap();
    let state = real.docs.full_state(id).await.unwrap();
    assert!(
        label_is_fragment(&state.bytes),
        "a write keeps lb a fragment"
    );
    assert_eq!(
        label_of(&real.docs.load_items(id).await.unwrap()).as_deref(),
        Some("Changed")
    );
    fx.service
        .restore_version(&cx, &board.key, version.id)
        .await
        .unwrap();
    assert_eq!(
        label_of(&real.docs.load_items(id).await.unwrap()).as_deref(),
        Some(LABEL),
        "restore reverts a label change"
    );
    real.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_compaction_job_folds_a_boards_update_rows_into_its_snapshot() {
    let real = Real::new().await;
    let fx = &real.fx;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Retro").await;
    let id = board.id.as_uuid();
    for (n, id_) in [A, B, C].into_iter().enumerate() {
        real.docs
            .apply_ops(
                id,
                vec![ItemOp::Add(Box::new(item(id_, &format!("Note {n}"))))],
                cx.actor(),
            )
            .await
            .unwrap();
    }
    // Project first: the watermark says the rows are no longer needed for the derived state.
    fx.project(id).await;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.doc_update WHERE doc_id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(rows >= 3, "{rows}");
    let before = sorted(&real.docs, id).await;
    // Rows younger than a minute are never folded, and a document becomes a candidate when idle.
    fx.days(1);
    fx.run_job("boards.compact").await;
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.doc_update WHERE doc_id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(after, 0, "the rows were folded");
    let snapshot: i64 =
        sqlx::query_scalar("SELECT count(*) FROM boards.doc_snapshot WHERE doc_id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(snapshot, 1);
    // The document reads the same from the snapshot alone.
    assert_eq!(sorted(&real.docs, id).await, before);
    real.stop().await;
}
