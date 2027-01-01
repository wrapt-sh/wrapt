//! Helpers of the contract scenarios: a runtime on the wrapt, fictional editors that hold a
//! `yrs` document (a text `t`) and talk to the registry through a session handle, and direct
//! reads of the stored rows.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    missing_docs
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::AssertSqlSafe;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{Doc, GetString, ReadTxn, StateVector, Text, Transact, Update};

use super::Wrapt;
use crate::actor::{DocHandle, JoinInfo};
use crate::authority::{ClosedReason, DocId};
use crate::config::CollabConfig;
use crate::error::NotSaved;
use crate::leader::CollabRuntime;
use crate::loader::{LoadOptions, load_document};
use crate::registry::DocRegistry;
use crate::session::{Inbound, SessionHandle, SessionId, SessionOut, SyncOut};

/// Intervals short enough for tests.
#[must_use]
pub fn fast() -> CollabConfig {
    CollabConfig {
        poll_interval: Duration::from_millis(50),
        heartbeat_interval: Duration::from_millis(100),
        heartbeat_timeout: Duration::from_secs(2),
        flush_interval: Duration::from_millis(60),
        retry_initial: Duration::from_millis(20),
        retry_max: Duration::from_millis(100),
        retry_after_secs: 1,
        ..CollabConfig::default()
    }
}

/// A fictional person's id, stable per number.
#[must_use]
pub fn person(n: u128) -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0000 + n)
}

/// A running runtime.
pub struct Collab {
    pub rt: CollabRuntime,
    token: CancellationToken,
    task: Option<JoinHandle<Result<(), NotSaved>>>,
}

impl Collab {
    /// Starts the election loop.
    pub fn start(h: &dyn Wrapt, config: CollabConfig) -> Self {
        let rt = CollabRuntime::with_config(h.deps(), config);
        let token = CancellationToken::new();
        let task = {
            let (rt, token) = (rt.clone(), token.clone());
            tokio::spawn(async move { rt.run(token).await })
        };
        Self {
            rt,
            token,
            task: Some(task),
        }
    }

    /// Starts and waits until this runtime leads.
    pub async fn leader(h: &dyn Wrapt, config: CollabConfig) -> Self {
        let collab = Self::start(h, config);
        eventually(Duration::from_secs(10), || collab.rt.is_leader()).await;
        collab
    }

    #[must_use]
    pub fn registry(&self) -> &DocRegistry {
        self.rt.registry()
    }

    /// Cancels the run loop (a graceful shutdown) and waits for it: everything is saved.
    pub async fn stop(&mut self) {
        assert_eq!(self.stopped().await, Ok(()));
    }

    /// Cancels the run loop and answers what it says.
    pub async fn stopped(&mut self) -> Result<(), NotSaved> {
        self.token.cancel();
        let Some(task) = self.task.take() else {
            return Ok(());
        };
        tokio::time::timeout(Duration::from_secs(20), task)
            .await
            .expect("the runtime stops")
            .unwrap()
    }

    /// Breaks the run loop off, as a panic does: nothing is told to end.
    pub async fn broken(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        }
    }
}

impl Drop for Collab {
    /// Cancels the runtime and waits until `run` has returned and every connection it opened is
    /// gone, so the test database can be dropped. Needs a multi-threaded test runtime; on a
    /// current-thread runtime nothing can be awaited here, so tests there call [`Collab::stop`].
    fn drop(&mut self) {
        self.token.cancel();
        let Some(task) = self.task.take() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
            tokio::task::block_in_place(|| {
                let _ = handle.block_on(tokio::time::timeout(Duration::from_secs(20), task));
            });
        }
    }
}

/// Polls `check` until it is true.
pub async fn eventually(wait: Duration, mut check: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + wait;
    while !check() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the condition did not become true"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Polls an async check until it is true.
pub async fn eventually_async<F, Fut>(wait: Duration, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + wait;
    while !check().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the condition did not become true"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A fictional editor.
pub struct Client {
    pub doc: Doc,
    pub user: Uuid,
    pub session: SessionHandle,
    pub rx: UnboundedReceiver<SessionOut>,
    pub handle: Option<DocHandle>,
    pub info: Option<JoinInfo>,
    pub target: DocId,
    /// Frames sent since the join.
    pub sent: u64,
    /// The highest `persisted.upto` seen.
    pub persisted: u64,
    /// Every `persisted.upto` seen, in order.
    pub acks: Vec<u64>,
    /// Closes seen.
    pub closed: Vec<ClosedReason>,
    pub socket_closes: Vec<u16>,
    pub read_only: bool,
    pub warnings: usize,
    local: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Client {
    #[must_use]
    pub fn new(target: DocId, user: Uuid) -> Self {
        let doc = wrapt_doc_format::yjs::new_doc(None);
        let local = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&local);
        doc.observe_update_v1("client", move |_, e| {
            sink.lock().unwrap().push(e.update.clone());
        })
        .unwrap();
        let (session, rx) = SessionHandle::channel(user);
        Self {
            doc,
            user,
            session,
            rx,
            handle: None,
            info: None,
            target,
            sent: 0,
            persisted: 0,
            acks: Vec::new(),
            closed: Vec::new(),
            socket_closes: Vec::new(),
            read_only: false,
            warnings: 0,
            local,
        }
    }

    #[must_use]
    pub fn id(&self) -> SessionId {
        self.session.id
    }

    /// Replaces the session by a new one (a reconnect).
    pub fn reconnect(&mut self) {
        let (session, rx) = SessionHandle::channel(self.user);
        self.session = session;
        self.rx = rx;
    }

    /// Joins the document and runs the sync handshake the socket would: the client sends its
    /// SyncStep1 and applies the server's SyncStep2; if `send_state`, it then sends its own
    /// missing state as the first SyncStep2.
    pub async fn join(&mut self, reg: &DocRegistry, writable: bool, send_state: bool) {
        let (handle, info) = reg
            .join(self.target, self.session.clone(), writable)
            .await
            .expect("the join succeeds");
        self.sent = 0;
        self.persisted = 0;
        self.read_only = info.read_only.is_some();
        let server_sv = StateVector::decode_v1(&info.state_vector).unwrap();
        self.handle = Some(handle.clone());
        self.info = Some(info);
        let sv = self.doc.transact().state_vector().encode_v1();
        handle.inbound(self.id(), Inbound::Step1(sv)).await.unwrap();
        if send_state {
            let diff = self.doc.transact().encode_diff_v1(&server_sv);
            self.send(Inbound::Step2(diff)).await;
        }
        self.pump_for(Duration::from_millis(50)).await;
    }

    pub async fn send(&mut self, message: Inbound) {
        if matches!(message, Inbound::Step2(_) | Inbound::Update(_)) {
            self.sent += 1;
        }
        self.handle
            .as_ref()
            .expect("joined")
            .inbound(self.id(), message)
            .await
            .unwrap();
    }

    /// Edits the local text and sends the resulting update; returns its bytes.
    pub async fn edit(
        &mut self,
        change: impl FnOnce(&mut yrs::TransactionMut, &yrs::TextRef),
    ) -> Vec<u8> {
        let text = self.doc.get_or_insert_text("t");
        {
            let mut txn = self.doc.transact_mut();
            change(&mut txn, &text);
        }
        let updates: Vec<Vec<u8>> = std::mem::take(&mut *self.local.lock().unwrap());
        assert_eq!(updates.len(), 1, "one local update per edit");
        let update = updates.into_iter().next().unwrap();
        self.send(Inbound::Update(update.clone())).await;
        update
    }

    pub async fn insert(&mut self, at: u32, text: &str) -> Vec<u8> {
        let text = text.to_owned();
        self.edit(move |txn, t| t.insert(txn, at, &text)).await
    }

    pub async fn delete(&mut self, at: u32, len: u32) -> Vec<u8> {
        self.edit(move |txn, t| t.remove_range(txn, at, len)).await
    }

    /// Edits the local text without sending anything.
    pub fn edit_offline(&mut self, change: impl FnOnce(&mut yrs::TransactionMut, &yrs::TextRef)) {
        let text = self.doc.get_or_insert_text("t");
        {
            let mut txn = self.doc.transact_mut();
            change(&mut txn, &text);
        }
        self.local.lock().unwrap().clear();
    }

    #[must_use]
    pub fn text(&self) -> String {
        let t = self.doc.get_or_insert_text("t");
        t.get_string(&self.doc.transact())
    }

    /// Drains what the server sent so far and applies it to the local document.
    pub fn pump(&mut self) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                SessionOut::Sync {
                    message: SyncOut::Step2(bytes) | SyncOut::Update(bytes),
                    ..
                } => {
                    let update = Update::decode_v1(&bytes).unwrap();
                    self.doc.transact_mut().apply_update(update).unwrap();
                    self.local.lock().unwrap().clear();
                }
                SessionOut::Persisted { upto, .. } => {
                    self.persisted = self.persisted.max(upto);
                    self.acks.push(upto);
                }
                SessionOut::Closed { reason, .. } => self.closed.push(reason),
                SessionOut::CloseSocket { code } => self.socket_closes.push(code),
                SessionOut::ReadOnly { .. } => self.read_only = true,
                SessionOut::Warning { .. } => self.warnings += 1,
                _ => {}
            }
        }
    }

    pub async fn pump_for(&mut self, wait: Duration) {
        tokio::time::sleep(wait).await;
        self.pump();
    }

    /// Waits until `persisted` reaches `upto`.
    pub async fn await_persisted(&mut self, upto: u64, wait: Duration) {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            self.pump();
            if self.persisted >= upto {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "persisted stayed at {} (wanted {upto})",
                self.persisted
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// A document built from `steps` (one text insert each, client id fixed), with the update each
/// step produced.
#[must_use]
pub fn source(client: u64, steps: &[&str]) -> (Doc, Vec<Vec<u8>>) {
    let doc = wrapt_doc_format::yjs::new_doc(Some(client));
    let updates = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&updates);
    doc.observe_update_v1("src", move |_, e| {
        sink.lock().unwrap().push(e.update.clone());
    })
    .unwrap();
    let text = doc.get_or_insert_text("t");
    for step in steps {
        let len = text.get_string(&doc.transact()).chars().count() as u32;
        text.insert(&mut doc.transact_mut(), len, step);
    }
    let all = updates.lock().unwrap().clone();
    (doc, all)
}

/// A row of `doc_update`.
#[derive(Debug, Clone)]
pub struct UpdateRow {
    pub seq: i64,
    pub len: i32,
    pub actors: Vec<Uuid>,
    pub xmin: String,
}

/// The schema of the wrapt's store.
#[must_use]
pub fn schema(h: &dyn Wrapt) -> String {
    h.store().schema().name().to_owned()
}

pub async fn update_rows(h: &dyn Wrapt, doc: DocId) -> Vec<UpdateRow> {
    let rows: Vec<(i64, i32, Vec<Uuid>, String)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT seq, octet_length(update), actor_ids, xmin::text FROM {}.doc_update
         WHERE doc_id = $1 ORDER BY seq",
        schema(h)
    )))
    .bind(doc)
    .fetch_all(h.admin())
    .await
    .unwrap();
    rows.into_iter()
        .map(|(seq, len, actors, xmin)| UpdateRow {
            seq,
            len,
            actors,
            xmin,
        })
        .collect()
}

/// Inserts a row `age_secs` old (by the wrapt clock) and returns its `seq`.
pub async fn insert_row(h: &dyn Wrapt, doc: DocId, bytes: &[u8], age_secs: u64) -> i64 {
    let now = h.clock().now().as_jiff();
    let at = Timestamp::from_jiff(
        now.checked_sub(jiff::SignedDuration::from_secs(age_secs as i64))
            .unwrap(),
    );
    sqlx::query_scalar(AssertSqlSafe(format!(
        "INSERT INTO {}.doc_update (doc_id, update, actor_ids, created_at)
         VALUES ($1, $2, ARRAY[$3]::uuid[], $4) RETURNING seq",
        schema(h)
    )))
    .bind(doc)
    .bind(bytes)
    .bind(person(2))
    .bind(at)
    .fetch_one(h.admin())
    .await
    .unwrap()
}

pub async fn snapshot_upto(h: &dyn Wrapt, doc: DocId) -> Option<i64> {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT upto_seq FROM {}.doc_snapshot WHERE doc_id = $1",
        schema(h)
    )))
    .bind(doc)
    .fetch_optional(h.admin())
    .await
    .unwrap()
}

/// The stored document as the loader reads it, as text `t`.
pub async fn stored_text(h: &dyn Wrapt, doc: DocId) -> String {
    let store = h.store();
    let loaded = load_document(h.db(), &*store, doc, &LoadOptions::default())
        .await
        .unwrap();
    let t = loaded.doc.get_or_insert_text("t");
    t.get_string(&loaded.doc.transact())
}

/// The id of the backend that holds an advisory lock in the wrapt database.
pub async fn lock_backend(h: &dyn Wrapt) -> Option<i32> {
    sqlx::query_scalar(
        "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
         LIMIT 1",
    )
    .fetch_optional(h.admin())
    .await
    .unwrap()
}

pub async fn terminate(h: &dyn Wrapt, pid: i32) {
    let done: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .fetch_one(h.admin())
        .await
        .unwrap();
    assert!(done);
}
