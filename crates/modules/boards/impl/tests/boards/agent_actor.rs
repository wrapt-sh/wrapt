//! Agent access in the document actor (BD6 task 3, ADR-0103): the request kinds `agent_apply`,
//! `agent_revert`, `handler_apply` and `handler_revert` on the real leader runtime, as
//! `real_docs.rs` runs it, with fault injection for the commit and a second `DocOps` that goes
//! through the `doc_request` queue (the non-leader path).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_boards::collab::{
    BoardsAuthority, DocOps, NoProjection, YrsDocs, board_items, collab_config, collab_store,
};
use wrapt_boards::{
    AgentCall, AgentWrite, BoardDocs, DocsError, HandlerApplyCall, HandlerRevertCall, ItemOp,
    RevertCall, ToolRequest,
};
use wrapt_boards_api::{AgentEditStatus, BoardItem, BoardsError, MAX_BATCHES_PER_MINUTE};
use wrapt_collab::{
    CollabAuthority, CollabDeps, CollabHooks, CollabRuntime, CommitFault, CommitSite,
};
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::time::Clock as _;
use yrs::updates::decoder::Decode;
use yrs::{ReadTxn, Transact};

use crate::support::{Fx, user};

const MAYA: u128 = 2;
const NOOR: u128 = 3;

/// Fails the commit of operations on demand.
pub(crate) struct Faults(pub(crate) Mutex<CommitFault>);

#[async_trait]
impl CollabHooks for Faults {
    fn commit_fault(&self, site: CommitSite, _doc: Uuid) -> CommitFault {
        if site == CommitSite::Operation {
            std::mem::take(&mut *self.0.lock().unwrap())
        } else {
            CommitFault::None
        }
    }
}

pub(crate) struct World {
    pub(crate) fx: Fx,
    pub(crate) docs: Arc<YrsDocs>,
    /// A caller outside the leader: every call goes through the `doc_request` queue.
    queued: Arc<YrsDocs>,
    pub(crate) faults: Arc<Faults>,
    token: CancellationToken,
    task: Option<tokio::task::JoinHandle<Result<(), wrapt_collab::NotSaved>>>,
}

impl World {
    pub(crate) async fn new() -> Self {
        let _ = tracing_subscriber::fmt()
            .with_env_filter("warn")
            .with_test_writer()
            .try_init();
        let fx = Fx::new().await;
        let authority: Arc<dyn CollabAuthority> = Arc::new(BoardsAuthority::new(
            fx.deps.db.clone(),
            fx.deps.clock.clone(),
            fx.deps.settings.clone(),
        ));
        let faults = Arc::new(Faults(Mutex::new(CommitFault::None)));
        let mut config = collab_config(Arc::new(NoProjection), fx.deps.events.clone());
        config.poll_interval = Duration::from_millis(50);
        config.heartbeat_interval = Duration::from_millis(100);
        config.heartbeat_timeout = Duration::from_secs(2);
        config.flush_interval = Duration::from_millis(60);
        config.request_poll_interval = Duration::from_millis(50);
        let hooks: Arc<dyn CollabHooks> = faults.clone();
        config.hooks = Some(hooks);
        let runtime = Arc::new(CollabRuntime::with_config(
            CollabDeps {
                db: fx.deps.db.clone(),
                clock: fx.deps.clock.clone(),
                store: collab_store(),
                authority,
            },
            config,
        ));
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
        let queued = Arc::new(YrsDocs::new(DocOps::queue_only(
            fx.deps.db.clone(),
            fx.deps.clock.clone(),
            collab_store(),
            Duration::from_secs(10),
        )));
        let fx = fx.with_docs(docs.clone()).await;
        Self {
            fx,
            docs,
            queued,
            faults,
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

    pub(crate) async fn board(&self, title: &str) -> Uuid {
        self.fx.board(MAYA, title).await.id.as_uuid()
    }

    pub(crate) fn agent(&self) -> Ctx {
        self.fx.agent_cx(MAYA)
    }

    pub(crate) async fn items(&self, board: Uuid) -> Vec<BoardItem> {
        let mut items = self.docs.load_items(board).await.unwrap();
        items.sort_by(|a, b| a.id.cmp(&b.id));
        items
    }

    async fn count(&self, sql: &str, board: Uuid) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(board)
            .fetch_one(self.fx.test.admin())
            .await
            .unwrap()
    }

    pub(crate) async fn edits(&self, board: Uuid) -> i64 {
        self.count(
            "SELECT count(*) FROM boards.agent_edit WHERE board_id = $1",
            board,
        )
        .await
    }

    async fn updates(&self, board: Uuid) -> i64 {
        self.count(
            "SELECT count(*) FROM boards.doc_update WHERE doc_id = $1",
            board,
        )
        .await
    }
}

fn add(v: Value) -> AgentWrite {
    AgentWrite::Add(serde_json::from_value(v).unwrap())
}

fn update(v: Value) -> AgentWrite {
    AgentWrite::Update(serde_json::from_value(v).unwrap())
}

fn call(write: AgentWrite) -> AgentCall {
    AgentCall {
        write,
        tool_request: None,
    }
}

fn two_stickies() -> AgentWrite {
    add(json!({
        "items": [
            {"id": "tmp:a", "t": "sticky", "x": 0.0, "y": 0.0, "text": "Alpha", "s": {"c": "yellow"}},
            {"id": "tmp:b", "t": "sticky", "x": 300.0, "y": 0.0, "text": "Beta"},
            {"t": "connector", "c": {"a": {"i": "tmp:a"}, "b": {"i": "tmp:b"}}},
        ],
        "reason": "kick-off",
    }))
}

fn conflicts_of(error: &DocsError) -> &[wrapt_boards_api::ExpectConflict] {
    match error {
        DocsError::Agent(BoardsError::EditConflict(c)) => c,
        other => panic!("an edit conflict, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_add_batch_is_one_transaction_with_its_record_and_flush_row() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let cx = w.agent();
    let applied = w
        .docs
        .agent_apply(board, call(two_stickies()), &cx)
        .await
        .unwrap();
    assert_eq!(applied.outcome.status, AgentEditStatus::Applied);
    assert!(!applied.replayed);
    assert_eq!(applied.outcome.added.len(), 3);
    assert_eq!(applied.outcome.added[0].tmp_id.as_deref(), Some("tmp:a"));
    let edit = applied.edit_id.expect("a record");
    assert_eq!(applied.outcome.revert_token, Some(edit.to_string()));

    let items = w.items(board).await;
    assert_eq!(items.len(), 3);
    let a = items
        .iter()
        .find(|i| i.text.as_deref() == Some("Alpha"))
        .unwrap();
    assert_eq!(a.by.as_deref(), Some("agent:TH-1"));
    let connector = items.iter().find(|i| i.t == "connector").unwrap();
    assert_eq!(
        connector.c.as_ref().unwrap().a.i.as_deref(),
        Some(a.id.as_str()),
        "the connector end names the real id"
    );
    for added in &applied.outcome.added {
        let item = items.iter().find(|i| i.id == added.id).unwrap();
        assert_eq!(
            wrapt_boards_api::item_hash(item),
            added.hash,
            "the hash is that of the document as written"
        );
    }

    // One update row for the whole batch (the document's own repair on load is another row),
    // tagged with the record.
    let tagged: Vec<Option<Uuid>> = sqlx::query_scalar(
        "SELECT agent_edit_id FROM boards.doc_update WHERE doc_id = $1 AND agent_edit_id IS NOT NULL",
    )
    .bind(board)
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(tagged, vec![Some(edit)]);

    let row: (String, Value, Value, Value, Vec<String>, i64, i64, Value) = sqlx::query_as(
        "SELECT source_ref, ops, before, after_hashes, inserted, doc_seq_before, doc_seq_after,
                summary FROM boards.agent_edit WHERE id = $1",
    )
    .bind(edit)
    .fetch_one(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.0, "TH-1");
    assert_eq!(row.1["items"].as_array().unwrap().len(), 3);
    assert_eq!(row.2.as_array().unwrap().len(), 3);
    assert_eq!(row.3.as_object().unwrap().len(), 3);
    assert_eq!(row.4.len(), 3);
    assert!(row.6 > row.5, "the sequence moved");
    assert_eq!(row.7["reason"], "kick-off");
    assert_eq!(row.7["human_approved"], false);
    let board_seq: i64 = sqlx::query_scalar("SELECT doc_seq FROM boards.board WHERE id = $1")
        .bind(board)
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(board_seq, row.6);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_or_missing_expect_applies_nothing_and_lists_every_conflict() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let cx = w.agent();
    let first = w
        .docs
        .agent_apply(board, call(two_stickies()), &cx)
        .await
        .unwrap();
    let items = w.items(board).await;
    let alpha = items
        .iter()
        .find(|i| i.text.as_deref() == Some("Alpha"))
        .unwrap();
    let beta = items
        .iter()
        .find(|i| i.text.as_deref() == Some("Beta"))
        .unwrap();
    let hash = |id: &str| {
        first
            .outcome
            .added
            .iter()
            .find(|a| a.id == id)
            .unwrap()
            .hash
            .clone()
    };
    let (rows, edits, updates) = (
        w.items(board).await,
        w.edits(board).await,
        w.updates(board).await,
    );

    // Alpha's hash is right, Beta's is stale, the third id does not exist: nothing is applied.
    let error = w
        .docs
        .agent_apply(
            board,
            call(update(json!({"patches": [
                {"id": alpha.id, "expect": hash(&alpha.id), "text": "Alpha 2"},
                {"id": beta.id, "expect": "000000000000", "text": "Beta 2"},
                {"id": "zzzzzzzzzzzz", "expect": "111111111111", "x": 1.0},
            ]}))),
            &cx,
        )
        .await
        .unwrap_err();
    let conflicts = conflicts_of(&error);
    assert_eq!(conflicts.len(), 2, "{conflicts:?}");
    let stale = conflicts.iter().find(|c| c.id == beta.id).unwrap();
    assert_eq!(stale.hash.as_deref(), Some(hash(&beta.id).as_str()));
    assert!(stale.current.is_some());
    let gone = conflicts.iter().find(|c| c.id == "zzzzzzzzzzzz").unwrap();
    assert!(gone.hash.is_none() && gone.current.is_none());
    assert_eq!(w.items(board).await, rows, "no item changed");
    assert_eq!(w.edits(board).await, edits, "no record");
    assert_eq!(w.updates(board).await, updates, "no update row");

    // Without an expect hash an update is refused outright.
    let error = w
        .docs
        .agent_apply(
            board,
            call(update(json!({"patches": [{"id": alpha.id, "text": "x"}]}))),
            &cx,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, DocsError::Agent(BoardsError::PreconditionRequired)),
        "{error:?}"
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_with_fresh_hashes_applies_and_returns_the_new_hashes() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let cx = w.agent();
    let first = w
        .docs
        .agent_apply(board, call(two_stickies()), &cx)
        .await
        .unwrap();
    let items = w.items(board).await;
    let alpha = items
        .iter()
        .find(|i| i.text.as_deref() == Some("Alpha"))
        .unwrap();
    let hash = first
        .outcome
        .added
        .iter()
        .find(|a| a.id == alpha.id)
        .unwrap()
        .hash
        .clone();
    let done = w
        .docs
        .agent_apply(
            board,
            call(update(json!({"patches": [
                {"id": alpha.id, "expect": hash, "x": 40.0, "text": "Alpha, revised",
                 "s": {"c": "green"}},
            ]}))),
            &cx,
        )
        .await
        .unwrap();
    let after = w.items(board).await;
    let now = after.iter().find(|i| i.id == alpha.id).unwrap();
    assert_eq!((now.x, now.text.as_deref()), (40.0, Some("Alpha, revised")));
    assert_eq!(now.s.get("c"), Some(&json!("green")));
    assert_eq!(
        done.outcome.changed[0].hash,
        wrapt_boards_api::item_hash(now)
    );
    // The same expect now fails: the hash moved.
    let error = w
        .docs
        .agent_apply(
            board,
            call(update(
                json!({"patches": [{"id": alpha.id, "expect": hash, "x": 1.0}]}),
            )),
            &cx,
        )
        .await
        .unwrap_err();
    assert_eq!(conflicts_of(&error).len(), 1);
    w.stop().await;
}

/// The human's Yjs update, computed on a copy of the board's state and withheld.
fn human_types_first(state: &[u8], item: &str, typed: &str) -> Vec<u8> {
    use yrs::types::xml::XmlOut;
    use yrs::{Map, Out, Text, XmlFragment};
    let doc = wrapt_doc_format::yjs::doc_from_update(state).unwrap();
    let base = doc.transact().state_vector();
    {
        let items = doc.get_or_insert_map("items");
        let mut txn = doc.transact_mut();
        let Some(Out::YMap(entry)) = items.get(&txn, item) else {
            panic!("the item")
        };
        let Some(Out::YXmlFragment(fragment)) = entry.get(&txn, "tx") else {
            panic!("the text")
        };
        let Some(XmlOut::Element(paragraph)) = fragment.get(&txn, 0) else {
            panic!("a paragraph")
        };
        let Some(XmlOut::Text(text)) = paragraph.children(&txn).next() else {
            panic!("a text run")
        };
        text.insert(&mut txn, 0, typed);
    }
    doc.transact().encode_diff_v1(&base)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_withheld_human_update_survives_an_agent_text_patch() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let cx = w.agent();
    let added = w
        .docs
        .agent_apply(
            board,
            call(add(json!({"items": [
                {"t": "sticky", "x": 0.0, "y": 0.0, "text": "Ship the draft on Friday"}
            ]}))),
            &cx,
        )
        .await
        .unwrap();
    let id = added.outcome.added[0].id.clone();
    let hash = added.outcome.added[0].hash.clone();

    // A person types at the start of the text; their update is withheld (a slow connection).
    let state = w.docs.full_state(board).await.unwrap();
    let human = human_types_first(&state.bytes, &id, "URGENT: ");

    // The agent changes the end of the same text.
    w.docs
        .agent_apply(
            board,
            call(update(json!({"patches": [
                {"id": id, "expect": hash, "text": "Ship the draft on Monday"}
            ]}))),
            &cx,
        )
        .await
        .unwrap();

    // The withheld update is delivered after the patch: both changes are in the merge.
    let after = w.docs.full_state(board).await.unwrap();
    let merged = wrapt_doc_format::yjs::doc_from_update(&after.bytes).unwrap();
    merged
        .transact_mut()
        .apply_update(yrs::Update::decode_v1(&human).unwrap())
        .unwrap();
    let item = board_items(&merged)
        .into_iter()
        .find(|i| i.id == id)
        .unwrap();
    assert_eq!(
        item.text.as_deref(),
        Some("URGENT: Ship the draft on Monday"),
        "the person's typing survives the agent's patch"
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_write_of_the_day_saves_an_automatic_version_first() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let cx = w.agent();
    w.docs
        .apply_ops(
            board,
            vec![ItemOp::Add(Box::new(
                serde_json::from_value(json!({"id": "aaaaaaaaaaaa", "t": "sticky", "text": "Old"}))
                    .unwrap(),
            ))],
            cx.actor(),
        )
        .await
        .unwrap();
    let versions = |w: &World| {
        let admin = w.fx.test.admin().clone();
        async move {
            sqlx::query_as::<_, (String, i32)>(
                "SELECT kind, item_count FROM boards.version WHERE board_id = $1
                 ORDER BY created_at, id",
            )
            .bind(board)
            .fetch_all(&admin)
            .await
            .unwrap()
        }
    };
    assert!(versions(&w).await.is_empty());
    w.docs
        .agent_apply(board, call(two_stickies()), &cx)
        .await
        .unwrap();
    assert_eq!(
        versions(&w).await,
        vec![("auto".to_owned(), 1)],
        "the board as it was before the agent's first write"
    );
    w.docs
        .agent_apply(
            board,
            call(add(json!({"items": [{"t": "sticky", "text": "More"}]}))),
            &cx,
        )
        .await
        .unwrap();
    assert_eq!(
        versions(&w).await.len(),
        1,
        "the second write of the day takes none"
    );
    w.fx.days(2);
    w.docs
        .agent_apply(
            board,
            call(add(json!({"items": [{"t": "sticky", "text": "Later"}]}))),
            &cx,
        )
        .await
        .unwrap();
    assert_eq!(
        versions(&w).await.len(),
        2,
        "the next day's first write takes one"
    );
    w.stop().await;
}

fn request(cx: &Ctx, tool: &str, args: &Value) -> ToolRequest {
    ToolRequest::new(cx.actor(), tool, args).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replayed_tool_call_returns_the_first_result_and_writes_nothing() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let cx = w.agent();
    let args = json!({"idempotency_key": "k-1", "items": [{"t": "sticky", "text": "Once"}]});
    let write = add(json!({"items": [{"t": "sticky", "text": "Once"}]}));
    let first = w
        .docs
        .agent_apply(
            board,
            AgentCall {
                write: write.clone(),
                tool_request: Some(request(&cx, "add_to_board", &args)),
            },
            &cx,
        )
        .await
        .unwrap();
    assert!(!first.replayed);
    let second = w
        .docs
        .agent_apply(
            board,
            AgentCall {
                write: write.clone(),
                tool_request: Some(request(&cx, "add_to_board", &args)),
            },
            &cx,
        )
        .await
        .unwrap();
    assert!(second.replayed);
    assert_eq!(second.outcome, first.outcome);
    assert_eq!(w.items(board).await.len(), 1);
    assert_eq!(w.edits(board).await, 1);
    let key: Option<String> =
        sqlx::query_scalar("SELECT idempotency_key FROM boards.agent_edit WHERE board_id = $1")
            .bind(board)
            .fetch_one(w.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(key.as_deref(), Some("k-1"));

    // The same key with other arguments is a different request.
    let other = json!({"idempotency_key": "k-1", "items": [{"t": "sticky", "text": "Twice"}]});
    let error = w
        .docs
        .agent_apply(
            board,
            AgentCall {
                write: add(json!({"items": [{"t": "sticky", "text": "Twice"}]})),
                tool_request: Some(request(&cx, "add_to_board", &other)),
            },
            &cx,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, DocsError::Agent(BoardsError::IdempotencyKeyReused)),
        "{error:?}"
    );
    assert_eq!(w.items(board).await.len(), 1);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_write_does_not_record_its_tool_request() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let cx = w.agent();
    let args = json!({"idempotency_key": "k-2", "patches": []});
    let bad = AgentCall {
        write: update(
            json!({"patches": [{"id": "zzzzzzzzzzzz", "expect": "111111111111", "x": 1.0}]}),
        ),
        tool_request: Some(request(&cx, "update_items", &args)),
    };
    assert!(w.docs.agent_apply(board, bad.clone(), &cx).await.is_err());
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.tool_request")
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        recorded, 0,
        "the failed attempt can be retried with the same key"
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn access_is_checked_again_inside_the_actor() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let cx = w.agent();
    // The board's agent policy changed after the service's own check.
    sqlx::query("UPDATE boards.board SET agent_policy = 'review' WHERE id = $1")
        .bind(board)
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    let error = w
        .docs
        .agent_apply(board, call(two_stickies()), &cx)
        .await
        .unwrap_err();
    assert_eq!(error, DocsError::Denied);
    assert!(w.items(board).await.is_empty());
    assert_eq!(w.edits(board).await, 0);
    sqlx::query("UPDATE boards.board SET agent_policy = 'direct' WHERE id = $1")
        .bind(board)
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    w.docs
        .agent_apply(board, call(two_stickies()), &cx)
        .await
        .unwrap();
    // A person without access to the board cannot write for it.
    sqlx::query("UPDATE boards.board SET visibility = 'restricted', acl_principals = ARRAY[$2]::uuid[] WHERE id = $1")
        .bind(board)
        .bind(user(MAYA).as_uuid())
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    let outsider = w.fx.agent_cx(NOOR);
    let error = w
        .docs
        .agent_apply(
            board,
            call(add(json!({"items": [{"t": "sticky", "text": "x"}]}))),
            &outsider,
        )
        .await
        .unwrap_err();
    assert_eq!(error, DocsError::Denied);
    w.stop().await;
}

fn proposer() -> Actor {
    let (actor, _) = crate::support::agent(MAYA);
    actor
}

fn apply_call(proposal: Uuid, attempt: i64, write: AgentWrite) -> HandlerApplyCall {
    HandlerApplyCall {
        proposal,
        attempt,
        proposer: proposer(),
        write,
        proposal_key: Some("PC-7".to_owned()),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handler_apply_runs_exactly_once_under_replay() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let approver = w.fx.cx_of(MAYA).await;
    let proposal = Uuid::now_v7();
    let first = w
        .docs
        .handler_apply(board, apply_call(proposal, 1, two_stickies()), &approver)
        .await
        .unwrap();
    assert!(first.inverse["agent_edit_id"].is_string());
    let second = w
        .docs
        .handler_apply(board, apply_call(proposal, 1, two_stickies()), &approver)
        .await
        .unwrap();
    assert_eq!(second, first, "the recorded result comes back unchanged");
    assert_eq!(w.items(board).await.len(), 3, "applied once");
    assert_eq!(w.edits(board).await, 1);
    let row: (Uuid, Option<String>, bool) = sqlx::query_as(
        "SELECT proposal_id, summary->>'proposal_key', (summary->>'human_approved')::boolean
         FROM boards.agent_edit WHERE board_id = $1",
    )
    .bind(board)
    .fetch_one(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row, (proposal, Some("PC-7".to_owned()), true));
    let ledger: (i64, bool) = sqlx::query_as(
        "SELECT fenced_through, result IS NOT NULL FROM boards.apply_ledger
         WHERE proposal_id = $1 AND operation = 'apply'",
    )
    .bind(proposal)
    .fetch_one(w.fx.test.admin())
    .await
    .unwrap();
    assert!(ledger.1);
    // A recorded result is returned even when the approver has lost access since.
    sqlx::query("UPDATE boards.board SET visibility = 'restricted', acl_principals = ARRAY[$2]::uuid[] WHERE id = $1")
        .bind(board)
        .bind(user(NOOR).as_uuid())
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    let third = w
        .docs
        .handler_apply(board, apply_call(proposal, 1, two_stickies()), &approver)
        .await
        .unwrap();
    assert_eq!(third, first);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fenced_attempt_applies_nothing_and_a_stale_proposal_conflicts() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let approver = w.fx.cx_of(MAYA).await;
    let proposal = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO boards.apply_ledger (proposal_id, operation, fenced_through)
         VALUES ($1, 'apply', 5)",
    )
    .bind(proposal)
    .execute(w.fx.test.admin())
    .await
    .unwrap();
    let error = w
        .docs
        .handler_apply(board, apply_call(proposal, 5, two_stickies()), &approver)
        .await
        .unwrap_err();
    assert_eq!(error, DocsError::Fenced);
    assert!(w.items(board).await.is_empty());
    assert_eq!(w.edits(board).await, 0);
    // A later attempt passes the fence.
    w.docs
        .handler_apply(board, apply_call(proposal, 6, two_stickies()), &approver)
        .await
        .unwrap();
    assert_eq!(w.items(board).await.len(), 3);

    // A stale proposal (the item changed since it was proposed) is a conflict, with no ledger
    // result: nothing was applied.
    let item = w.items(board).await.remove(0);
    let stale = Uuid::now_v7();
    let error = w
        .docs
        .handler_apply(
            board,
            apply_call(
                stale,
                1,
                update(json!({"patches": [{"id": item.id, "expect": "000000000000", "x": 5.0}]})),
            ),
            &approver,
        )
        .await
        .unwrap_err();
    assert_eq!(conflicts_of(&error).len(), 1);
    let result: Option<Option<Value>> =
        sqlx::query_scalar("SELECT result FROM boards.apply_ledger WHERE proposal_id = $1")
            .bind(stale)
            .fetch_optional(w.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(result, None, "the refusal rolled the ledger row back too");
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_uncertain_commit_is_settled_by_the_ledger_on_retry() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let approver = w.fx.cx_of(MAYA).await;
    let proposal = Uuid::now_v7();
    *w.faults.0.lock().unwrap() = CommitFault::FailAfterCommit;
    let error = w
        .docs
        .handler_apply(board, apply_call(proposal, 1, two_stickies()), &approver)
        .await
        .unwrap_err();
    assert_eq!(error, DocsError::Unavailable, "the caller cannot tell");
    // The change did commit; the retry (a fresh actor reloads the document) returns the
    // recorded result and changes nothing.
    let retried = w
        .docs
        .handler_apply(board, apply_call(proposal, 1, two_stickies()), &approver)
        .await
        .unwrap();
    assert!(retried.inverse["agent_edit_id"].is_string());
    assert_eq!(w.items(board).await.len(), 3);
    assert_eq!(w.edits(board).await, 1);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handler_revert_runs_exactly_once() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let approver = w.fx.cx_of(MAYA).await;
    let proposal = Uuid::now_v7();
    let applied = w
        .docs
        .handler_apply(board, apply_call(proposal, 1, two_stickies()), &approver)
        .await
        .unwrap();
    let edit: Uuid = applied.inverse["agent_edit_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let revert = HandlerRevertCall {
        proposal,
        attempt: 1,
        edit: Some(edit),
    };
    let first = w
        .docs
        .handler_revert(board, revert.clone(), &approver)
        .await
        .unwrap();
    assert!(
        w.items(board).await.is_empty(),
        "the added items are removed"
    );
    let second = w
        .docs
        .handler_revert(board, revert, &approver)
        .await
        .unwrap();
    assert_eq!(second, first);
    assert_eq!(
        w.edits(board).await,
        2,
        "the apply and the revert, once each"
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revert_restores_what_people_left_alone_and_lists_what_they_changed() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let cx = w.agent();
    let human = w.fx.cx_of(MAYA).await;
    let first = w
        .docs
        .agent_apply(board, call(two_stickies()), &cx)
        .await
        .unwrap();
    let items = w.items(board).await;
    let alpha = items
        .iter()
        .find(|i| i.text.as_deref() == Some("Alpha"))
        .unwrap()
        .clone();
    let beta = items
        .iter()
        .find(|i| i.text.as_deref() == Some("Beta"))
        .unwrap()
        .clone();
    let hash = |id: &str| {
        first
            .outcome
            .added
            .iter()
            .find(|a| a.id == id)
            .unwrap()
            .hash
            .clone()
    };
    // The agent patches Alpha's text and colour in a second batch.
    let patched = w
        .docs
        .agent_apply(
            board,
            call(update(json!({"patches": [
                {"id": alpha.id, "expect": hash(&alpha.id), "text": "Alpha v2",
                 "s": {"c": "green"}},
            ]}))),
            &cx,
        )
        .await
        .unwrap();
    // Meanwhile a person moves Alpha and edits Beta's text.
    w.docs
        .apply_ops(
            board,
            vec![
                ItemOp::Set {
                    id: alpha.id.clone(),
                    set: json!({"x": 999.0}).as_object().unwrap().clone(),
                    unset: vec![],
                },
                ItemOp::Set {
                    id: beta.id.clone(),
                    set: json!({"text": "Beta by a person"})
                        .as_object()
                        .unwrap()
                        .clone(),
                    unset: vec![],
                },
            ],
            human.actor(),
        )
        .await
        .unwrap();

    // Undo the second batch: the text and colour go back, the person's move stays.
    let undone = w
        .docs
        .agent_revert(
            board,
            RevertCall {
                edit: patched.edit_id.unwrap(),
                tool_request: None,
            },
            &cx,
        )
        .await
        .unwrap();
    assert_eq!(undone.outcome.restored, vec![alpha.id.clone()]);
    assert!(undone.outcome.conflicts.is_empty());
    let now = w.items(board).await;
    let a = now.iter().find(|i| i.id == alpha.id).unwrap();
    assert_eq!(a.text.as_deref(), Some("Alpha"));
    assert_eq!(a.s.get("c"), Some(&json!("yellow")));
    assert_eq!(a.x, 999.0, "the person's move is not undone");

    // Undo the first batch: Alpha changed since (moved), Beta changed (text), the connector is
    // untouched and goes.
    let undone = w
        .docs
        .agent_revert(
            board,
            RevertCall {
                edit: first.edit_id.unwrap(),
                tool_request: None,
            },
            &cx,
        )
        .await
        .unwrap();
    assert_eq!(undone.outcome.removed.len(), 1, "{:?}", undone.outcome);
    assert_eq!(undone.outcome.conflicts.len(), 2, "{:?}", undone.outcome);
    let now = w.items(board).await;
    assert_eq!(now.len(), 2);
    assert!(now.iter().all(|i| i.t == "sticky"));

    // A second revert of the same batch says so.
    let again = w
        .docs
        .agent_revert(
            board,
            RevertCall {
                edit: first.edit_id.unwrap(),
                tool_request: None,
            },
            &cx,
        )
        .await
        .unwrap();
    assert!(again.already_reverted);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_reverts_only_its_own_batches() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let cx = w.agent();
    let applied = w
        .docs
        .agent_apply(board, call(two_stickies()), &cx)
        .await
        .unwrap();
    // Another source (TH-2) on behalf of the same person.
    let (mut actor, mut principal) = crate::support::agent(MAYA);
    if let Actor::Agent { agent, .. } = &mut actor {
        agent.reference = "TH-2".parse().unwrap();
    }
    principal.agent = principal.agent.take().map(|mut a| {
        a.subject = "TH-2".parse().unwrap();
        a
    });
    let clock: Arc<dyn wrapt_core::time::Clock> = w.fx.clock.clone();
    let other = Ctx::builder(actor, principal, clock).build().unwrap();
    let error = w
        .docs
        .agent_revert(
            board,
            RevertCall {
                edit: applied.edit_id.unwrap(),
                tool_request: None,
            },
            &other,
        )
        .await
        .unwrap_err();
    assert_eq!(error, DocsError::Denied);
    assert_eq!(w.items(board).await.len(), 3);
    w.stop().await;
}

async fn seed_edits(w: &World, board: Uuid, count: usize) {
    let at = w.fx.clock.now();
    for _ in 0..count {
        sqlx::query(
            "INSERT INTO boards.agent_edit (id, board_id, actor, ops, before, created_at, source_ref)
             VALUES (gen_random_uuid(), $1, '{}', '{}', '[]', $2, 'TH-1')",
        )
        .bind(board)
        .bind(at)
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_one_slot_left_two_simultaneous_calls_on_two_boards_admit_exactly_one() {
    let w = World::new().await;
    let (one, two, spare) = (
        w.board("One").await,
        w.board("Two").await,
        w.board("Spare").await,
    );
    let cx = w.agent();
    for round in 0..3 {
        sqlx::query("DELETE FROM boards.agent_edit WHERE board_id = ANY($1)")
            .bind(vec![one, two, spare])
            .execute(w.fx.test.admin())
            .await
            .unwrap();
        // The agent's source has used 29 of its 30 batches this minute, on a third board.
        seed_edits(&w, spare, MAX_BATCHES_PER_MINUTE - 1).await;
        let write = |text: &str| call(add(json!({"items": [{"t": "sticky", "text": text}]})));
        let (a, b) = tokio::join!(
            w.docs.agent_apply(one, write("A"), &cx),
            w.docs.agent_apply(two, write("B"), &cx),
        );
        let results = [a, b];
        let ok = results.iter().filter(|r| r.is_ok()).count();
        let limited = results
            .iter()
            .filter(|r| {
                matches!(
                    r,
                    Err(DocsError::Agent(BoardsError::RateLimited { retry_after_secs }))
                        if (1..=60).contains(retry_after_secs)
                )
            })
            .count();
        assert_eq!((ok, limited), (1, 1), "round {round}: {results:?}");
        let total: i64 =
            sqlx::query_scalar("SELECT count(*) FROM boards.agent_edit WHERE source_ref = 'TH-1'")
                .fetch_one(w.fx.test.admin())
                .await
                .unwrap();
        assert_eq!(total, 30, "round {round}");
    }
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replay_is_not_counted_by_the_rate_limit() {
    let w = World::new().await;
    let (board, spare) = (w.board("One").await, w.board("Spare").await);
    let cx = w.agent();
    let args = json!({"idempotency_key": "k-9", "items": [{"t": "sticky", "text": "A"}]});
    let first = AgentCall {
        write: add(json!({"items": [{"t": "sticky", "text": "A"}]})),
        tool_request: Some(request(&cx, "add_to_board", &args)),
    };
    seed_edits(&w, spare, MAX_BATCHES_PER_MINUTE - 1).await;
    w.docs.agent_apply(board, first.clone(), &cx).await.unwrap();
    // The source is at its limit; the replay still answers, a new batch does not.
    let replay = w.docs.agent_apply(board, first, &cx).await.unwrap();
    assert!(replay.replayed);
    let error = w
        .docs
        .agent_apply(
            board,
            call(add(json!({"items": [{"t": "sticky", "text": "B"}]}))),
            &cx,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        DocsError::Agent(BoardsError::RateLimited { .. })
    ));
    // A minute later the window has moved on.
    w.fx.clock.advance(jiff::SignedDuration::from_secs(61));
    w.docs
        .agent_apply(
            board,
            call(add(json!({"items": [{"t": "sticky", "text": "C"}]}))),
            &cx,
        )
        .await
        .unwrap();
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gated_requests_count_against_the_limit_and_replays_do_not() {
    let w = World::new().await;
    let cx = w.agent();
    let now = w.fx.clock.now();
    let mut conn = w.fx.test.admin().acquire().await.unwrap();
    let gated = |key: &str| {
        request(
            &cx,
            "add_to_board",
            &json!({"idempotency_key": key, "items": []}),
        )
    };
    let proposed = json!({"status": "proposed", "proposal": "PC-1"});
    for n in 0..MAX_BATCHES_PER_MINUTE - 1 {
        wrapt_boards::record_gated(&mut conn, &gated(&format!("g{n}")), "TH-1", now, &proposed)
            .await
            .unwrap();
    }
    // The last slot.
    wrapt_boards::record_gated(&mut conn, &gated("last"), "TH-1", now, &proposed)
        .await
        .unwrap();
    // Its replay is not a new batch.
    let again = wrapt_boards::record_gated(&mut conn, &gated("last"), "TH-1", now, &proposed)
        .await
        .unwrap();
    assert_eq!(again, proposed);
    // A new one is over the limit.
    let error = wrapt_boards::record_gated(&mut conn, &gated("over"), "TH-1", now, &proposed)
        .await
        .unwrap_err();
    assert!(
        matches!(error, BoardsError::RateLimited { .. }),
        "{error:?}"
    );
    // Another source is not affected.
    wrapt_boards::admit(&mut conn, "TH-2", now).await.unwrap();
    // The same key with other arguments is a reuse, not a new batch.
    let reused = request(
        &cx,
        "add_to_board",
        &json!({"idempotency_key": "last", "items": [1]}),
    );
    let error = wrapt_boards::record_gated(&mut conn, &reused, "TH-1", now, &proposed)
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::IdempotencyKeyReused);
    // Applied batches the agent's key recorded (status `applied`) are counted through their
    // agent_edit rows, not twice.
    drop(conn);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caller_outside_the_leader_goes_through_the_request_queue() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let cx = w.agent();
    let applied = w
        .queued
        .agent_apply(board, call(two_stickies()), &cx)
        .await
        .unwrap();
    assert_eq!(applied.outcome.added.len(), 3);
    assert_eq!(w.items(board).await.len(), 3, "the leader applied it");
    // A conflict crosses the queue with its detail.
    let items = w.items(board).await;
    let error = w
        .queued
        .agent_apply(
            board,
            call(update(json!({"patches": [
                {"id": items[0].id, "expect": "000000000000", "x": 1.0}
            ]}))),
            &cx,
        )
        .await
        .unwrap_err();
    assert_eq!(conflicts_of(&error).len(), 1);
    // The handler path also works through the queue and is exactly-once.
    let approver = w.fx.cx_of(MAYA).await;
    let proposal = Uuid::now_v7();
    let first = w
        .queued
        .handler_apply(
            board,
            apply_call(
                proposal,
                1,
                add(json!({"items": [{"t": "sticky", "text": "Queued"}]})),
            ),
            &approver,
        )
        .await
        .unwrap();
    let second = w
        .queued
        .handler_apply(
            board,
            apply_call(
                proposal,
                1,
                add(json!({"items": [{"t": "sticky", "text": "Queued"}]})),
            ),
            &approver,
        )
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(w.items(board).await.len(), 4);
    w.stop().await;
}

#[tokio::test]
async fn the_in_memory_documents_serve_the_same_agent_calls() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Plan").await.id.as_uuid();
    let cx = fx.agent_cx(MAYA);
    let docs = fx.docs.clone();
    let applied = docs
        .agent_apply(board, call(two_stickies()), &cx)
        .await
        .unwrap();
    assert_eq!(applied.outcome.added.len(), 3);
    let items = docs.load_items(board).await.unwrap();
    assert_eq!(items.len(), 3);
    let alpha = items
        .iter()
        .find(|i| i.text.as_deref() == Some("Alpha"))
        .unwrap();
    // A stale hash refuses the whole batch.
    let error = docs
        .agent_apply(
            board,
            call(update(json!({"patches": [
                {"id": alpha.id, "expect": "000000000000", "x": 1.0}
            ]}))),
            &cx,
        )
        .await
        .unwrap_err();
    assert_eq!(conflicts_of(&error).len(), 1);
    // Replay, then revert.
    let args = json!({"idempotency_key": "m-1", "items": []});
    let write = add(json!({"items": [{"t": "sticky", "text": "Once"}]}));
    let make = || AgentCall {
        write: write.clone(),
        tool_request: Some(request(&cx, "add_to_board", &args)),
    };
    let first = docs.agent_apply(board, make(), &cx).await.unwrap();
    assert!(docs.agent_apply(board, make(), &cx).await.unwrap().replayed);
    assert_eq!(docs.load_items(board).await.unwrap().len(), 4);
    let undone = docs
        .agent_revert(
            board,
            RevertCall {
                edit: first.edit_id.unwrap(),
                tool_request: None,
            },
            &cx,
        )
        .await
        .unwrap();
    assert_eq!(undone.outcome.removed.len(), 1);
    assert_eq!(docs.load_items(board).await.unwrap().len(), 3);
    // The proposal ledger answers a second apply with the first result.
    let proposal = Uuid::now_v7();
    let approver = fx.cx_of(MAYA).await;
    let one = docs
        .handler_apply(board, apply_call(proposal, 1, two_stickies()), &approver)
        .await
        .unwrap();
    let two = docs
        .handler_apply(board, apply_call(proposal, 1, two_stickies()), &approver)
        .await
        .unwrap();
    assert_eq!(one, two);
    assert_eq!(docs.load_items(board).await.unwrap().len(), 6);
}

/// The audit event and the board stamp commit with the document write, in the
/// actor's own transaction (ADR-0006), not in a later one that a crash can lose.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_edit_event_and_stamp_commit_in_the_actors_transaction() {
    let w = World::new().await;
    let board = w.board("Plan").await;
    let cx = w.agent();
    // The actor alone: nothing of the service runs after it.
    let applied = w
        .docs
        .agent_apply(board, call(two_stickies()), &cx)
        .await
        .unwrap();
    let edit = applied.edit_id.unwrap();
    let events = w.fx.events_of("boards.board.agent_edited").await;
    assert_eq!(events.len(), 1, "the event is committed with the write");
    assert_eq!(events[0]["payload"]["edit_id"], edit.to_string());
    assert_eq!(events[0]["payload"]["kind"], "add");
    assert_eq!(events[0]["payload"]["added"], 3);
    let via: Value = sqlx::query_scalar("SELECT updated_via FROM boards.board WHERE id = $1")
        .bind(board)
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        via["type"], "agent",
        "the board is stamped in the same write"
    );

    // The undo is the same: its event comes with it.
    w.docs
        .agent_revert(
            board,
            RevertCall {
                edit,
                tool_request: None,
            },
            &cx,
        )
        .await
        .unwrap();
    let events = w.fx.events_of("boards.board.agent_edited").await;
    assert_eq!(events.len(), 2);
    assert!(events.iter().any(|e| e["payload"]["kind"] == "revert"));
    w.stop().await;
}

/// An agent may undo its own batch on a board that holds agent changes for review
/// (ADR-0103), but not on a read-only board, not another source's batch, and not without the
/// role to write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_undoes_its_own_batch_on_a_review_board_but_not_on_a_read_only_one() {
    use wrapt_boards_api::{AgentPolicy, BoardPatch};
    let w = World::new().await;
    let maya = w.fx.cx_of(MAYA).await;
    let record = w.fx.board(MAYA, "Plan").await;
    let board = record.id.as_uuid();
    let agent = w.agent();
    let first = w
        .docs
        .agent_apply(board, call(two_stickies()), &agent)
        .await
        .unwrap();
    let second = w
        .docs
        .agent_apply(
            board,
            call(add(
                json!({"items": [{"t": "sticky", "x": 9.0, "y": 9.0, "text": "More"}]}),
            )),
            &agent,
        )
        .await
        .unwrap();
    let policy = |p: AgentPolicy| {
        let (svc, key, maya) = (&w.fx.service, record.key.clone(), maya.clone());
        async move {
            svc.update(
                &maya,
                &key,
                BoardPatch {
                    agent_policy: Some(p),
                    ..BoardPatch::default()
                },
                None,
            )
            .await
            .unwrap();
        }
    };
    let undo = |edit: Uuid| RevertCall {
        edit,
        tool_request: None,
    };

    policy(AgentPolicy::ReadOnly).await;
    let denied = w
        .docs
        .agent_revert(board, undo(second.edit_id.unwrap()), &agent)
        .await
        .unwrap_err();
    assert_eq!(denied, DocsError::Denied, "read-only agents cannot undo");

    policy(AgentPolicy::Review).await;
    // Another source's batch is not the agent's to undo, even on a review board.
    let other = w.fx.agent_cx_as(
        MAYA,
        "TH-9",
        wrapt_core::principal::PolicyMode::Direct,
        None,
    );
    assert!(
        w.docs
            .agent_revert(board, undo(first.edit_id.unwrap()), &other)
            .await
            .is_err()
    );
    let undone = w
        .docs
        .agent_revert(board, undo(second.edit_id.unwrap()), &agent)
        .await
        .expect("an undo is allowed on a review board");
    assert_eq!(undone.outcome.removed.len(), 1);
    assert_eq!(w.items(board).await.len(), 3);
    // Ordinary writes stay held on a review board.
    assert!(
        w.docs
            .agent_apply(board, call(two_stickies()), &agent)
            .await
            .is_err()
    );
    w.stop().await;
}
