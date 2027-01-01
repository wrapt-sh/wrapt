//! Server-side operations from any process (Notes `collab_ops`, plan D10): the mailbox in the
//! leader process, the `doc_request` queue for everyone else, exactly-once fencing of abandoned
//! and repeated requests, the caller's re-authorization and the housekeeping of old requests.
//!
//! The scenarios run a small [`TestHandler`] in place of the module's own: `noop` (write) returns
//! its tag, `peek` (read) returns the live text and version, `append` (write) adds text to the
//! document through the store.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::semicolon_if_nothing_returned,
    missing_docs
)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Wake, Waker};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use tokio::sync::watch;
use uuid::Uuid;
use wrapt_db::Tx;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{GetString, ReadTxn, StateVector, Text, Transact, Update};

use super::support::{Client, Collab, fast, person, schema, stored_text};
use super::{Rights, Wrapt};
use crate::actor::DocHandle;
use crate::authority::{DocId, Need};
use crate::caller::Caller;
use crate::config::CollabConfig;
use crate::hooks::{
    CollabHooks, CommitFault, CommitSite, HandledRequest, RequestCx, RequestHandler,
};
use crate::ops::{DocOps, DocRequest, OpError, purge_requests};
use crate::session::Inbound;
use crate::store::AppendRow;

/// The request handler of the contract scenarios.
#[derive(Debug, Default)]
pub struct TestHandler;

#[async_trait]
impl RequestHandler for TestHandler {
    fn need(&self, kind: &str) -> Option<Need> {
        match kind {
            "noop" | "append" => Some(Need::Write),
            _ => Some(Need::Read),
        }
    }

    async fn handle(&self, tx: &mut Tx, cx: &RequestCx<'_>) -> Result<HandledRequest, OpError> {
        match cx.kind {
            "noop" => Ok(HandledRequest::result(json!({"noop": cx.body["tag"]}))),
            "peek" => {
                let text = cx.live.get_or_insert_text("t");
                let text = text.get_string(&cx.live.transact());
                Ok(HandledRequest::result(
                    json!({"doc_seq": cx.doc_seq, "text": text}),
                ))
            }
            "append" => {
                let added = cx.body["text"].as_str().unwrap_or_default();
                let before = cx.live.transact().state_vector();
                let copy = wrapt_doc_format::yjs::new_doc(Some(4242));
                let state = cx
                    .live
                    .transact()
                    .encode_state_as_update_v1(&StateVector::default());
                copy.transact_mut()
                    .apply_update(Update::decode_v1(&state).expect("a valid state"))
                    .expect("the state applies");
                let t = copy.get_or_insert_text("t");
                let len = t.get_string(&copy.transact()).chars().count() as u32;
                t.insert(&mut copy.transact_mut(), len, added);
                let update = copy.transact().encode_diff_v1(&before);
                let seq = cx
                    .store
                    .append_updates(
                        tx,
                        cx.doc,
                        &[AppendRow {
                            bytes: update.clone(),
                            actor_ids: vec![person(9)],
                            agent_edit_id: Some(Uuid::now_v7()),
                        }],
                        cx.now,
                    )
                    .await
                    .map_err(OpError::from)?;
                Ok(HandledRequest {
                    result: json!({"appended": added}),
                    update: Some(update),
                    doc_seq: Some(seq),
                    awareness: Vec::new(),
                })
            }
            other => Err(OpError::Refused {
                message: format!("unknown kind {other}"),
            }),
        }
    }
}

/// Counts operation commits; can hold operations at their request lock and fail their commit.
struct OpHooks {
    commits: AtomicUsize,
    /// Operations that reached their request lock.
    arrived: AtomicUsize,
    gate: watch::Sender<bool>,
    fault: Mutex<CommitFault>,
}

impl OpHooks {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            commits: AtomicUsize::new(0),
            arrived: AtomicUsize::new(0),
            gate: watch::channel(true).0,
            fault: Mutex::new(CommitFault::None),
        })
    }

    fn commits(&self) -> usize {
        self.commits.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl CollabHooks for OpHooks {
    async fn before_commit(&self, site: CommitSite, _doc: DocId) {
        if site == CommitSite::Operation {
            self.commits.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn commit_fault(&self, site: CommitSite, _doc: DocId) -> CommitFault {
        if site == CommitSite::Operation {
            *self.fault.lock().unwrap()
        } else {
            CommitFault::None
        }
    }

    async fn before_request_lock(&self, _doc: DocId) {
        self.arrived.fetch_add(1, Ordering::SeqCst);
        let mut open = self.gate.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }
}

/// [`fast`] with the [`TestHandler`] and `hooks`.
pub(super) fn config_with(hooks: Option<Arc<dyn CollabHooks>>) -> CollabConfig {
    let mut config = fast();
    config.request_poll_interval = Duration::from_millis(100);
    config.request_deadline = Duration::from_millis(1500);
    config.request_handler = Some(Arc::new(TestHandler));
    config.hooks = hooks;
    config
}

fn config(hooks: &Arc<OpHooks>) -> CollabConfig {
    let hooks: Arc<dyn CollabHooks> = hooks.clone();
    config_with(Some(hooks))
}

fn queue_only(h: &dyn Wrapt, deadline: Duration) -> DocOps {
    DocOps::queue_only(h.db().clone(), h.clock(), h.store(), deadline)
}

fn noop(tag: &str) -> DocRequest {
    DocRequest::new("noop", json!({ "tag": tag }))
}

fn peek() -> DocRequest {
    DocRequest::new("peek", json!({}))
}

async fn results(h: &dyn Wrapt, doc: DocId) -> Vec<Value> {
    let rows: Vec<Option<Value>> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT result FROM {}.doc_request WHERE doc_id = $1 ORDER BY created_at",
        schema(h)
    )))
    .bind(doc)
    .fetch_all(h.admin())
    .await
    .unwrap();
    rows.into_iter().map(|r| r.unwrap_or(json!(null))).collect()
}

pub async fn a_local_call_saves_pending_changes_first_and_sees_the_live_document(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let hooks = OpHooks::new();
    let mut cfg = config(&hooks);
    // Only the operation's own flush can save the client's change in time.
    cfg.flush_interval = Duration::from_secs(30);
    let collab = Collab::leader(h, cfg).await;

    let mut client = Client::new(note, person(1));
    client.join(collab.registry(), true, true).await;
    client.insert(0, "Fictional text").await;
    client.pump_for(Duration::from_millis(100)).await;
    assert_eq!(stored_text(h, note).await, "", "nothing is flushed yet");

    let ops = DocOps::with_runtime(collab.rt.clone());
    let writer = h.caller(Rights::Writer);
    let seen = ops.call(note, peek(), &writer).await.unwrap();
    assert_eq!(seen["text"], "Fictional text");
    assert!(
        seen["doc_seq"].as_i64().unwrap() > 0,
        "the change was saved first"
    );
    assert_eq!(stored_text(h, note).await, "Fictional text");
}

pub async fn a_handler_that_writes_moves_the_live_document_and_the_clients(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let hooks = OpHooks::new();
    let collab = Collab::leader(h, config(&hooks)).await;
    let mut client = Client::new(note, person(1));
    client.join(collab.registry(), true, true).await;
    client.insert(0, "one").await;
    client.await_persisted(1, Duration::from_secs(3)).await;

    let ops = DocOps::with_runtime(collab.rt.clone());
    let writer = h.caller(Rights::Writer);
    let appended = ops
        .call(
            note,
            DocRequest::new("append", json!({"text": " two"})),
            &writer,
        )
        .await
        .unwrap();
    assert_eq!(appended, json!({"appended": " two"}));
    assert_eq!(hooks.commits(), 1);
    // The row is in the database and the editor receives the update.
    assert_eq!(stored_text(h, note).await, "one two");
    client.pump_for(Duration::from_millis(200)).await;
    assert_eq!(client.text(), "one two");
    // The live document's version moved with the row: a peek sees the text and the new seq.
    let seen = ops.call(note, peek(), &writer).await.unwrap();
    assert_eq!(seen["text"], "one two");
    let rows = super::support::update_rows(h, note).await;
    assert_eq!(seen["doc_seq"].as_i64().unwrap(), rows.last().unwrap().seq);
}

pub async fn the_caller_is_authorized_again_inside_the_leaders_transaction(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let hooks = OpHooks::new();
    let collab = Collab::leader(h, config(&hooks)).await;
    let ops = DocOps::with_runtime(collab.rt.clone());
    let reader = h.caller(Rights::Reader);
    let stranger = h.caller(Rights::Stranger);
    // A reader may read but not write.
    ops.call(note, peek(), &reader).await.unwrap();
    assert_eq!(
        hooks.commits(),
        1,
        "a read runs in a fenced transaction too"
    );
    assert_eq!(
        ops.call(note, noop("x"), &reader).await.unwrap_err(),
        OpError::Forbidden
    );
    // A document the caller cannot see does not exist for them.
    assert_eq!(
        ops.call(note, peek(), &stranger).await.unwrap_err(),
        OpError::NotFound
    );
    // The refusals wrote nothing.
    assert_eq!(hooks.commits(), 1);
    // The same through the queue (a standby's or a worker's view).
    let queued = queue_only(h, Duration::from_secs(5));
    assert_eq!(
        queued.call(note, noop("x"), &reader).await.unwrap_err(),
        OpError::Forbidden
    );
    assert_eq!(
        queued.call(note, peek(), &stranger).await.unwrap_err(),
        OpError::NotFound
    );
    assert_eq!(hooks.commits(), 1);
    let writer = h.caller(Rights::Writer);
    assert_eq!(
        queued.call(note, noop("ok"), &writer).await.unwrap(),
        json!({"noop": "ok"})
    );
    assert_eq!(hooks.commits(), 2);
}

pub async fn a_non_leader_call_goes_through_the_queue_and_is_applied_exactly_once(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let leader_hooks = OpHooks::new();
    let mut leader = Collab::leader(h, config(&leader_hooks)).await;
    let standby_hooks = OpHooks::new();
    let mut standby = Collab::start(h, config(&standby_hooks));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(leader.rt.is_leader() && !standby.rt.is_leader());

    let ops = DocOps::with_runtime(standby.rt.clone());
    let writer = h.caller(Rights::Writer);
    let value = ops.call(note, noop("once"), &writer).await.unwrap();
    assert_eq!(value, json!({"noop": "once"}));
    assert_eq!(leader_hooks.commits(), 1, "applied once, by the leader");
    assert_eq!(standby_hooks.commits(), 0);
    assert_eq!(results(h, note).await, [json!({"ok": {"noop": "once"}})]);

    // A request that reads goes the same way.
    let seen = ops.call(note, peek(), &writer).await.unwrap();
    assert_eq!(seen["text"], "");
    assert_eq!(leader_hooks.commits(), 2);
    // Waiting longer does not apply anything again.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(leader_hooks.commits(), 2);
    standby.stop().await;
    leader.stop().await;
}

pub async fn without_a_leader_the_call_is_unavailable_after_the_deadline_and_is_never_applied_later(
    h: &dyn Wrapt,
) {
    let note = h.create_doc().await;
    let writer = h.caller(Rights::Writer);
    let queued = queue_only(h, Duration::from_millis(400));
    let started = tokio::time::Instant::now();
    assert_eq!(
        queued.call(note, noop("late"), &writer).await.unwrap_err(),
        OpError::Unavailable
    );
    // The deadline plus one second.
    assert!(started.elapsed() >= Duration::from_millis(1300));
    assert_eq!(results(h, note).await, [json!({"abandoned": true})]);

    // A leader that appears afterwards finds the request settled and applies nothing.
    let hooks = OpHooks::new();
    let _leader = Collab::leader(h, config(&hooks)).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(hooks.commits(), 0);
    assert_eq!(results(h, note).await, [json!({"abandoned": true})]);
}

pub async fn in_the_only_process_a_call_waits_for_the_start_and_queues_nothing(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let writer = h.caller(Rights::Writer);
    let mut collab = Collab::start(h, config_with(None));
    let only = DocOps::in_process(collab.rt.clone());
    let done = only.call(note, noop("first"), &writer).await.unwrap();
    assert_eq!(done, json!({"noop": "first"}));
    collab.stop().await;
    let late = only.call(note, noop("late"), &writer).await;
    assert_eq!(late.unwrap_err(), OpError::Unavailable);
    assert!(results(h, note).await.is_empty(), "no request is stored");
}

pub async fn a_request_abandoned_while_the_leader_holds_it_is_never_applied(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let hooks = OpHooks::new();
    // The leader picks the request up but is held before it locks the row.
    hooks.gate.send_replace(false);
    let leader = Collab::leader(h, config(&hooks)).await;
    let writer = h.caller(Rights::Writer);
    let queued = queue_only(h, Duration::from_millis(300));
    assert_eq!(
        queued.call(note, noop("slow"), &writer).await.unwrap_err(),
        OpError::Unavailable
    );
    assert_eq!(results(h, note).await, [json!({"abandoned": true})]);
    assert_eq!(
        hooks.arrived.load(Ordering::SeqCst),
        1,
        "the leader held the request at its lock when the caller gave up"
    );
    // Now the leader proceeds: the row is settled, so nothing is applied.
    hooks.gate.send_replace(true);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(hooks.commits(), 0);
    assert_eq!(results(h, note).await, [json!({"abandoned": true})]);
    // The document and the leader are fine afterwards.
    let ops = DocOps::with_runtime(leader.rt.clone());
    assert_eq!(
        ops.call(note, noop("fresh"), &writer).await.unwrap(),
        json!({"noop": "fresh"})
    );
    assert_eq!(hooks.commits(), 1);
}

/// Wakes `caller` and records whether `doc`'s actor was gone at that moment.
struct GoneWhenWoken {
    doc: DocHandle,
    seen: Arc<Mutex<Vec<bool>>>,
    caller: Waker,
}

impl Wake for GoneWhenWoken {
    fn wake(self: Arc<Self>) {
        self.seen.lock().unwrap().push(self.doc.is_gone());
        self.caller.wake_by_ref();
    }
}

pub async fn an_uncertain_commit_retires_the_actor_and_the_next_call_loads_the_truth(
    h: &dyn Wrapt,
) {
    let note = h.create_doc().await;
    let hooks = OpHooks::new();
    let collab = Collab::leader(h, config(&hooks)).await;
    let ops = DocOps::with_runtime(collab.rt.clone());
    let writer = h.caller(Rights::Writer);

    let before = collab.registry().open(note).await.unwrap();
    *hooks.fault.lock().unwrap() = CommitFault::FailAfterCommit;
    // The answer wakes the caller at once, maybe on another thread, and it may ask again.
    let woken = Arc::new(Mutex::new(Vec::new()));
    let request = noop("maybe");
    let mut call = std::pin::pin!(ops.call(note, request, &writer));
    let answer = std::future::poll_fn(|cx| {
        let waker = Waker::from(Arc::new(GoneWhenWoken {
            doc: before.clone(),
            seen: Arc::clone(&woken),
            caller: cx.waker().clone(),
        }));
        call.as_mut()
            .poll(&mut std::task::Context::from_waker(&waker))
    })
    .await;
    assert_eq!(answer.unwrap_err(), OpError::Unavailable);
    assert_eq!(
        woken.lock().unwrap().last(),
        Some(&true),
        "a retry would still reach the old actor"
    );

    *hooks.fault.lock().unwrap() = CommitFault::None;
    assert_eq!(
        ops.call(note, noop("again"), &writer).await.unwrap(),
        json!({"noop": "again"})
    );
    let after = collab.registry().open(note).await.unwrap();
    assert!(!after.is_gone());
    // The editor's own state is intact in the new actor.
    let mut client = Client::new(note, person(1));
    client.join(collab.registry(), true, true).await;
    let sv = client.doc.transact().state_vector().encode_v1();
    assert!(!sv.is_empty());
    client.send(Inbound::Step1(sv)).await;
}

pub async fn an_unknown_kind_is_refused_and_a_missing_document_is_not_found(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let hooks = OpHooks::new();
    let collab = Collab::leader(h, config(&hooks)).await;
    let ops = DocOps::with_runtime(collab.rt.clone());
    let writer = h.caller(Rights::Writer);
    let refused = ops
        .call(note, DocRequest::new("nothing_like_it", json!({})), &writer)
        .await
        .unwrap_err();
    assert!(matches!(refused, OpError::Refused { .. }), "{refused}");
    assert_eq!(
        ops.call(Uuid::now_v7(), peek(), &writer).await.unwrap_err(),
        OpError::NotFound
    );
    // Through the queue: the refusal is the request's recorded result.
    let queued = queue_only(h, Duration::from_secs(5));
    let refused = queued
        .call(note, DocRequest::new("nothing_like_it", json!({})), &writer)
        .await
        .unwrap_err();
    assert!(matches!(refused, OpError::Refused { .. }), "{refused}");
}

pub async fn old_request_rows_are_deleted_and_recent_ones_kept(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    for (age, tag) in [("25 hours", "old"), ("1 hour", "recent")] {
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {}.doc_request (id, doc_id, kind, body, caller, created_at, deadline)
             VALUES ($1, $2, 'peek', $3, '{{}}', now() - $4::interval, now() - $4::interval)",
            schema(h)
        )))
        .bind(Uuid::now_v7())
        .bind(note)
        .bind(json!({"tag": tag}))
        .bind(age)
        .execute(h.admin())
        .await
        .unwrap();
    }
    let store = h.store();
    let removed = purge_requests(
        h.db(),
        &*store,
        &h.clock(),
        Duration::from_secs(24 * 60 * 60),
    )
    .await
    .unwrap();
    assert_eq!(removed, 1);
    let left: Vec<Value> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT body FROM {}.doc_request WHERE doc_id = $1",
        schema(h)
    )))
    .bind(note)
    .fetch_all(h.admin())
    .await
    .unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["tag"], "recent");
}

/// For the other scenario files: a caller of the writer kind.
pub(super) fn writer(h: &dyn Wrapt) -> Caller {
    h.caller(Rights::Writer)
}
