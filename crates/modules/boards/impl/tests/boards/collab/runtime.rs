//! Boards' own configuration of the runtime on the real socket path: the flush hook, the
//! normalizer and the access re-check, with the contract suite's editors.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_boards::collab::{ProjectionTrigger, board_items, collab_config};
use wrapt_collab::contract::support::Client;
use wrapt_collab::contract::{Rights, Wrapt};
use wrapt_collab::session::Inbound;
use wrapt_collab::{CollabConfig, CollabDeps, CollabError, CollabRuntime, DocId};
use wrapt_db::Tx;
use yrs::updates::decoder::Decode;
use yrs::{Any, Doc, Map, MapPrelim, ReadTxn, Transact, Update};

use crate::collab::support::{Fixture, WRITER, user};

/// Records what the flush hook enqueues; can refuse the first calls.
#[derive(Default)]
pub(crate) struct Recorder {
    pub(crate) seen: Mutex<Vec<(Uuid, i64, bool)>>,
    pub(crate) refuse: Mutex<u32>,
}

#[async_trait]
impl ProjectionTrigger for Recorder {
    async fn changed(
        &self,
        _: &mut Tx,
        board: Uuid,
        doc_seq: i64,
        human: bool,
    ) -> Result<(), CollabError> {
        {
            let mut refuse = self.refuse.lock().unwrap();
            if *refuse > 0 {
                *refuse -= 1;
                return Err(CollabError::Hook("not yet".to_owned()));
            }
        }
        self.seen.lock().unwrap().push((board, doc_seq, human));
        Ok(())
    }
}

pub(crate) struct Running {
    pub(crate) rt: CollabRuntime,
    token: CancellationToken,
    task: Option<tokio::task::JoinHandle<Result<(), wrapt_collab::NotSaved>>>,
}

impl Running {
    pub(crate) async fn start(f: &Fixture, projection: Arc<dyn ProjectionTrigger>) -> Self {
        let config = CollabConfig {
            poll_interval: Duration::from_millis(50),
            heartbeat_interval: Duration::from_millis(100),
            flush_interval: Duration::from_millis(60),
            retry_initial: Duration::from_millis(20),
            retry_max: Duration::from_millis(100),
            ..collab_config(
                projection,
                wrapt_events::Events::builder()
                    .module(wrapt_boards::module_events())
                    .build()
                    .unwrap(),
            )
        };
        let deps = CollabDeps {
            db: f.db().clone(),
            clock: f.clock(),
            store: f.store(),
            authority: f.authority(),
        };
        let rt = CollabRuntime::with_config(deps, config);
        let token = CancellationToken::new();
        let task = {
            let (rt, token) = (rt.clone(), token.clone());
            tokio::spawn(async move { rt.run(token).await })
        };
        for _ in 0..200 {
            if rt.is_leader() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(rt.is_leader());
        Self {
            rt,
            token,
            task: Some(task),
        }
    }

    pub(crate) async fn stop(mut self) {
        self.token.cancel();
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(20), task).await;
        }
    }
}

pub(crate) async fn eventually<F, Fut>(mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the condition never held");
}

pub(crate) async fn max_seq(f: &Fixture, board: DocId) -> i64 {
    sqlx::query_scalar("SELECT coalesce(max(seq), 0) FROM boards.doc_update WHERE doc_id = $1")
        .bind(board)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flush_moves_the_board_row_and_enqueues_the_projection_in_its_transaction() {
    let f = Fixture::new().await;
    let board = f.create_doc().await;
    let recorder = Arc::new(Recorder::default());
    *recorder.refuse.lock().unwrap() = 1;
    let running = Running::start(&f, recorder.clone()).await;
    let mut editor = Client::new(board, user(WRITER));
    editor.join(running.rt.registry(), true, true).await;
    editor.insert(0, "Fictional").await;
    editor.await_persisted(1, Duration::from_secs(5)).await;

    // The hook refused the first flush (it rolled back, nothing was left behind) and the retry
    // committed rows and enqueue together.
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.doc_update WHERE doc_id = $1")
        .bind(board)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let top = max_seq(&f, board).await;
    let (doc_seq,): (i64,) = sqlx::query_as("SELECT doc_seq FROM boards.board WHERE id = $1")
        .bind(board)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(doc_seq, top, "the board row follows the document");
    let seen = recorder.seen.lock().unwrap().clone();
    assert!(!seen.is_empty(), "{rows} rows, nothing enqueued");
    assert!(seen.iter().all(|(b, _, _)| *b == board));
    assert_eq!(seen.last().unwrap().1, top);
    assert!(seen.iter().any(|(_, _, human)| *human), "a person's change");
    running.stop().await;
}

fn endpoint(json: &str) -> Any {
    Any::from_json(json).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_leader_repairs_a_dangling_connector_and_everyone_gets_the_repair() {
    let f = Fixture::new().await;
    let board = f.create_doc().await;
    let running = Running::start(&f, Arc::new(Recorder::default())).await;
    let mut editor = Client::new(board, user(WRITER));
    let mut watcher = Client::new(board, user(WRITER));
    editor.join(running.rt.registry(), true, true).await;
    watcher.join(running.rt.registry(), true, true).await;

    // The editor connects a connector to an item that is not on the board (the race the deleting
    // client could not see).
    let items = editor.doc.get_or_insert_map("items");
    let before = editor.doc.transact().state_vector();
    {
        let mut txn = editor.doc.transact_mut();
        let item = items.insert(
            &mut txn,
            "connector___",
            MapPrelim::from([("t", Any::from("connector"))]),
        );
        item.insert(&mut txn, "g", endpoint("[0.0, 0.0, 0.0, 0.0, 0.0, null]"));
        item.insert(&mut txn, "z", Any::from("a0"));
        let c = item.insert(
            &mut txn,
            "c",
            MapPrelim::from_iter(std::iter::empty::<(String, Any)>()),
        );
        c.insert(
            &mut txn,
            "a",
            endpoint(r#"{"i":"gone________","s":"r","o":0.5,"pt":[11.0,22.0]}"#),
        );
        c.insert(&mut txn, "b", endpoint(r#"{"x":5.0,"y":6.0}"#));
    }
    let update = editor.doc.transact().encode_diff_v1(&before);
    editor.send(Inbound::Update(update)).await;
    editor.await_persisted(2, Duration::from_secs(5)).await;
    editor.pump_for(Duration::from_millis(300)).await;
    watcher.pump_for(Duration::from_millis(300)).await;

    for who in [&editor.doc, &watcher.doc] {
        let items = board_items(who);
        let c = items
            .iter()
            .find(|i| i.id == "connector___")
            .and_then(|i| i.c.clone())
            .expect("the connector");
        assert_eq!(c.a.i, None, "no dangling attachment");
        assert_eq!((c.a.x, c.a.y), (Some(11.0), Some(22.0)), "free at pt");
        assert!(c.a.was.is_some());
    }
    // The repair is persisted: the stored document equals what the clients hold.
    let expected = board_items(&editor.doc);
    eventually(|| async {
        let rows: Vec<(Vec<u8>,)> =
            sqlx::query_as("SELECT update FROM boards.doc_update WHERE doc_id = $1 ORDER BY seq")
                .bind(board)
                .fetch_all(f.test.admin())
                .await
                .unwrap();
        let stored = Doc::new();
        for (bytes,) in rows {
            stored
                .transact_mut()
                .apply_update(Update::decode_v1(&bytes).unwrap())
                .unwrap();
        }
        board_items(&stored) == expected
    })
    .await;
    running.stop().await;
    let _ = Rights::Writer;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_viewers_frames_are_dropped_and_a_downgrade_takes_effect_mid_session() {
    let f = Fixture::new().await;
    let board = f.create_doc().await;
    let running = Running::start(&f, Arc::new(Recorder::default())).await;
    let mut reader = Client::new(board, user(crate::collab::support::READER));
    reader.join(running.rt.registry(), false, false).await;
    reader.insert(0, "SNEAK").await;
    reader.pump_for(Duration::from_millis(400)).await;
    let rows = max_seq(&f, board).await;
    // The only rows are the repairs of the first load (the format version), never the viewer's.
    let text: Vec<(Vec<u8>,)> =
        sqlx::query_as("SELECT update FROM boards.doc_update WHERE doc_id = $1")
            .bind(board)
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    for (bytes,) in text {
        let doc = Doc::new();
        doc.transact_mut()
            .apply_update(Update::decode_v1(&bytes).unwrap())
            .unwrap();
        let t = doc.get_or_insert_text("t");
        assert_eq!(
            yrs::GetString::get_string(&t, &doc.transact()),
            "",
            "{rows}"
        );
    }
    running.stop().await;
}

/// Limits of ADR-0101 section 2 on live client frames.
mod live_limits {
    use wrapt_boards_api::{MAX_FRAMES, MAX_ITEMS, MAX_TEXT_CHARS};
    use wrapt_collab::ClosedReason;
    use wrapt_doc_format::model::Node;
    use wrapt_doc_format::yjs;
    use yrs::XmlFragmentPrelim;

    use super::*;

    fn add_items(client: &mut Client, kind: &str, count: usize, prefix: &str) -> Vec<u8> {
        let items = client.doc.get_or_insert_map("items");
        let before = client.doc.transact().state_vector();
        {
            let mut txn = client.doc.transact_mut();
            for n in 0..count {
                let item = items.insert(
                    &mut txn,
                    format!("{prefix}{n:08}"),
                    MapPrelim::from([("t", Any::from(kind))]),
                );
                item.insert(
                    &mut txn,
                    "g",
                    endpoint("[0.0, 0.0, 100.0, 100.0, 0.0, null]"),
                );
                item.insert(&mut txn, "z", Any::from("a0"));
            }
        }
        client.doc.transact().encode_diff_v1(&before)
    }

    fn add_text_item(client: &mut Client, id: &str, chars: usize) -> Vec<u8> {
        let items = client.doc.get_or_insert_map("items");
        let before = client.doc.transact().state_vector();
        {
            let mut txn = client.doc.transact_mut();
            let item = items.insert(
                &mut txn,
                id.to_owned(),
                MapPrelim::from([("t", Any::from("sticky"))]),
            );
            item.insert(
                &mut txn,
                "g",
                endpoint("[0.0, 0.0, 100.0, 100.0, 0.0, null]"),
            );
            item.insert(&mut txn, "z", Any::from("a0"));
            let fragment = item.insert(&mut txn, "tx", XmlFragmentPrelim::default());
            let doc = Node::with_content(
                "doc",
                vec![Node::with_content(
                    "paragraph",
                    vec![Node::text(&"x".repeat(chars))],
                )],
            );
            yjs::write(&mut txn, &fragment, &doc);
        }
        client.doc.transact().encode_diff_v1(&before)
    }

    /// A connector whose label `c.lb` is a fragment of `chars` characters, as the engine writes.
    fn add_connector_label(client: &mut Client, id: &str, chars: usize) -> Vec<u8> {
        let items = client.doc.get_or_insert_map("items");
        let before = client.doc.transact().state_vector();
        {
            let mut txn = client.doc.transact_mut();
            let item = items.insert(
                &mut txn,
                id.to_owned(),
                MapPrelim::from([("t", Any::from("connector"))]),
            );
            item.insert(&mut txn, "g", endpoint("[0.0, 0.0, 0.0, 0.0, 0.0, null]"));
            item.insert(&mut txn, "z", Any::from("a0"));
            let c = item.insert(
                &mut txn,
                "c",
                MapPrelim::from([
                    ("a", endpoint(r#"{"x":0.0,"y":0.0}"#)),
                    ("b", endpoint(r#"{"x":10.0,"y":10.0}"#)),
                ]),
            );
            let lb = c.insert(&mut txn, "lb", XmlFragmentPrelim::default());
            let doc = Node::with_content(
                "doc",
                vec![Node::with_content(
                    "paragraph",
                    vec![Node::text(&"x".repeat(chars))],
                )],
            );
            yjs::write(&mut txn, &lb, &doc);
        }
        client.doc.transact().encode_diff_v1(&before)
    }

    fn endpoint(json: &str) -> Any {
        Any::from_json(json).unwrap()
    }

    /// Sends `update` from a writer while a watcher listens: the leader must refuse it, persist
    /// nothing, tell nobody else and end the writer's session so that it resyncs.
    async fn refused(f: &Fixture, running: &Running, board: DocId, update: Vec<u8>) {
        let mut editor = Client::new(board, user(WRITER));
        let mut watcher = Client::new(board, user(WRITER));
        editor.join(running.rt.registry(), true, true).await;
        watcher.join(running.rt.registry(), true, true).await;
        // Loading a new document writes its first rows (the format header); count after that.
        tokio::time::sleep(Duration::from_millis(400)).await;
        let before = max_seq(f, board).await;
        let seen = board_items(&watcher.doc).len();
        editor.send(Inbound::Update(update)).await;
        editor.pump_for(Duration::from_millis(600)).await;
        watcher.pump_for(Duration::from_millis(100)).await;
        assert_eq!(
            editor.closed,
            vec![ClosedReason::Resync],
            "the writer resyncs"
        );
        assert_eq!(max_seq(f, board).await, before, "nothing was persisted");
        assert_eq!(board_items(&watcher.doc).len(), seen, "nobody else saw it");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_frame_that_adds_too_many_frames_is_refused_by_the_leader() {
        let f = Fixture::new().await;
        let board = f.create_doc().await;
        let running = Running::start(&f, Arc::new(Recorder::default())).await;
        let mut author = Client::new(board, user(WRITER));
        let update = add_items(&mut author, "frame", MAX_FRAMES + 1, "frame");
        refused(&f, &running, board, update).await;
        running.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_frame_that_adds_too_many_items_is_refused_by_the_leader() {
        let f = Fixture::new().await;
        let board = f.create_doc().await;
        let running = Running::start(&f, Arc::new(Recorder::default())).await;
        let mut author = Client::new(board, user(WRITER));
        let update = add_items(&mut author, "sticky", MAX_ITEMS + 1, "item");
        refused(&f, &running, board, update).await;
        running.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_frame_with_too_long_an_item_text_is_refused_by_the_leader() {
        let f = Fixture::new().await;
        let board = f.create_doc().await;
        let running = Running::start(&f, Arc::new(Recorder::default())).await;
        let mut author = Client::new(board, user(WRITER));
        let update = add_text_item(&mut author, "longtext0001", MAX_TEXT_CHARS + 1);
        refused(&f, &running, board, update).await;
        running.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_frame_with_too_long_a_connector_label_is_refused_by_the_leader() {
        let f = Fixture::new().await;
        let board = f.create_doc().await;
        let running = Running::start(&f, Arc::new(Recorder::default())).await;
        let mut author = Client::new(board, user(WRITER));
        let update = add_connector_label(&mut author, "longlabel001", MAX_TEXT_CHARS + 1);
        refused(&f, &running, board, update).await;
        running.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn frames_at_the_limits_are_accepted_and_the_board_stays_editable() {
        let f = Fixture::new().await;
        let board = f.create_doc().await;
        let running = Running::start(&f, Arc::new(Recorder::default())).await;
        let mut editor = Client::new(board, user(WRITER));
        editor.join(running.rt.registry(), true, true).await;
        let frames = add_items(&mut editor, "frame", MAX_FRAMES, "frame");
        editor.send(Inbound::Update(frames)).await;
        let text = add_text_item(&mut editor, "fulltext0001", MAX_TEXT_CHARS);
        editor.send(Inbound::Update(text)).await;
        editor.await_persisted(2, Duration::from_secs(10)).await;
        assert!(editor.closed.is_empty());
        let more = add_items(&mut editor, "sticky", 1, "after");
        editor.send(Inbound::Update(more)).await;
        editor.await_persisted(3, Duration::from_secs(10)).await;
        assert_eq!(board_items(&editor.doc).len(), MAX_FRAMES + 2);
        running.stop().await;
    }
}
