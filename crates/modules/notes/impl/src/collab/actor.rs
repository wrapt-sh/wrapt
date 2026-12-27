//! The document actor (plan D7): one tokio task per open document owning the `yrs::Doc`, its
//! sessions, the write buffer and each session's acknowledgement counters. Every mutation goes
//! through its mailbox.
//!
//! * **Client updates.** A frame (Update or SyncStep2) advances the session's frame counter, is
//!   decoded and applied, its effect (the update the document emitted) is relayed to the other
//!   sessions and appended to the buffer with the session's user as actor.
//! * **Flush.** Every `flush_interval` while the buffer is not empty, the buffered updates are
//!   merged into rows of at most `flush_row_bytes` and written in one fenced transaction
//!   (`fenced_flush`). At most one flush is in flight; commits are in buffer order.
//! * **Acknowledgements.** A flush taken at some moment covers every frame applied before it.
//!   After its commit each session gets `Persisted { upto }` with the highest covered frame
//!   number; when the buffer is empty and nothing is in flight a frame is acknowledged at once.
//! * **Failures.** An error before `COMMIT` returns the updates to the buffer and retries with
//!   backoff (after 30 s of failures the sockets close with 1013). A failure *of* `COMMIT` leaves
//!   the outcome unknown, so the actor retires (sessions close with 1013) and the next join loads
//!   the truth from Postgres.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;
use wrapt_doc_format::yjs;
use yrs::updates::decoder::Decode;
use yrs::{Doc, ReadTxn, StateVector, Transact, Update};

use super::config::{CollabConfig, CommitFault, CommitSite, FlushEvent};
use super::leader::{Fence, FenceError};
use super::loader::LoadedDocument;
use super::ops::{self, Caller, DocRequest, LiveEffect, OpCx, OpError};
use super::registry::Retire;
use super::session::{
    AwarenessEntry, ClosedReason, Inbound, ReadOnlyReason, SessionHandle, SessionId, SessionOut,
    SyncOut,
};

/// What every actor of a registry shares.
pub(crate) struct Shared {
    pub(crate) fence: Fence,
    pub(crate) config: CollabConfig,
    pub(crate) deps: crate::NotesDeps,
}

/// Counters the registry reads without asking the actor.
#[derive(Debug, Default)]
pub(crate) struct ActorStats {
    /// The encoded document size.
    pub(crate) bytes: AtomicUsize,
    /// Joined sessions.
    pub(crate) sessions: AtomicUsize,
    /// Whether anything is buffered or in flight.
    pub(crate) busy: AtomicBool,
    /// The highest `doc_update.seq` the document includes.
    pub(crate) doc_seq: std::sync::atomic::AtomicI64,
}

/// The actor is gone (unloaded, retired or stepped down); open the document again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the document actor is gone")]
pub struct DocGone;

/// What a join tells the socket (its `joined` control message and first sync step).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinInfo {
    /// The highest `doc_update.seq` the document includes (`doc_version`).
    pub doc_seq: i64,
    /// The server's encoded state vector, for the socket's SyncStep1.
    pub state_vector: Vec<u8>,
    /// Why the session is read-only, if it is.
    pub read_only: Option<ReadOnlyReason>,
    /// The awareness states of the note's other sessions, for the socket to send after its
    /// first sync message.
    pub awareness: Vec<AwarenessEntry>,
}

pub(crate) enum ActorMsg {
    Join {
        session: SessionHandle,
        writable: bool,
        reply: oneshot::Sender<JoinInfo>,
    },
    Leave(SessionId),
    Inbound(SessionId, Inbound),
    SetWritable(SessionId, bool),
    SetReadOnly(SessionId, ReadOnlyReason),
    Exec(Box<ExecJob>),
    Flush(oneshot::Sender<bool>),
    UnloadIfIdle,
    State(oneshot::Sender<Vec<u8>>),
}

/// A server operation for the actor (plan D10): the request, who asks, and the `doc_request` row
/// that carries it when it came through the queue.
pub(crate) struct ExecJob {
    pub(crate) request: DocRequest,
    pub(crate) caller: Caller,
    pub(crate) row: Option<Uuid>,
    pub(crate) reply: oneshot::Sender<Result<serde_json::Value, OpError>>,
}

/// The mailbox of one open document.
#[derive(Clone)]
pub struct DocHandle {
    pub(crate) note: Uuid,
    pub(crate) generation: u64,
    pub(crate) tx: mpsc::Sender<ActorMsg>,
    pub(crate) stats: Arc<ActorStats>,
}

impl std::fmt::Debug for DocHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocHandle")
            .field("note", &self.note)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl DocHandle {
    /// The highest `doc_update.seq` the document includes now.
    #[must_use]
    pub fn doc_seq(&self) -> i64 {
        self.stats.doc_seq.load(Ordering::Relaxed)
    }

    /// The note.
    #[must_use]
    pub fn note_id(&self) -> Uuid {
        self.note
    }

    /// Whether the actor ended; a new [`DocRegistry::open`](super::DocRegistry::open) loads the
    /// document again.
    #[must_use]
    pub fn is_gone(&self) -> bool {
        self.tx.is_closed()
    }

    async fn send(&self, msg: ActorMsg) -> Result<(), DocGone> {
        self.tx.send(msg).await.map_err(|_| DocGone)
    }

    /// Joins `session`; its frame counter for this note starts at zero.
    ///
    /// # Errors
    /// [`DocGone`] when the actor ended.
    pub async fn join(&self, session: SessionHandle, writable: bool) -> Result<JoinInfo, DocGone> {
        let (reply, answer) = oneshot::channel();
        self.send(ActorMsg::Join {
            session,
            writable,
            reply,
        })
        .await?;
        answer.await.map_err(|_| DocGone)
    }

    /// The session leaves the note.
    ///
    /// # Errors
    /// [`DocGone`] when the actor ended.
    pub async fn leave(&self, session: SessionId) -> Result<(), DocGone> {
        self.send(ActorMsg::Leave(session)).await
    }

    /// A decoded sync message from the session.
    ///
    /// # Errors
    /// [`DocGone`] when the actor ended.
    pub async fn inbound(&self, session: SessionId, message: Inbound) -> Result<(), DocGone> {
        self.send(ActorMsg::Inbound(session, message)).await
    }

    /// Makes the session read-only for `reason` (a role, scope or switch change); it receives
    /// `read_only` and its Update/SyncStep2 frames are dropped from now on.
    ///
    /// # Errors
    /// [`DocGone`] when the actor ended.
    pub async fn set_read_only(
        &self,
        session: SessionId,
        reason: ReadOnlyReason,
    ) -> Result<(), DocGone> {
        self.send(ActorMsg::SetReadOnly(session, reason)).await
    }

    /// Runs a server operation in the actor (plan D10) and waits for its outcome.
    pub(crate) async fn exec(
        &self,
        request: DocRequest,
        caller: Caller,
        row: Option<Uuid>,
    ) -> Result<serde_json::Value, OpError> {
        let (reply, answer) = oneshot::channel();
        self.send(ActorMsg::Exec(Box::new(ExecJob {
            request,
            caller,
            row,
            reply,
        })))
        .await
        .map_err(|_| OpError::Unavailable)?;
        answer.await.map_err(|_| OpError::Unavailable)?
    }

    /// Changes whether the session may write (a role change).
    ///
    /// # Errors
    /// [`DocGone`] when the actor ended.
    pub async fn set_writable(&self, session: SessionId, writable: bool) -> Result<(), DocGone> {
        self.send(ActorMsg::SetWritable(session, writable)).await
    }

    /// Flushes the buffer now and waits for the commit. `Ok(false)` when the flush failed.
    ///
    /// # Errors
    /// [`DocGone`] when the actor ended.
    pub async fn flush(&self) -> Result<bool, DocGone> {
        let (reply, answer) = oneshot::channel();
        self.send(ActorMsg::Flush(reply)).await?;
        answer.await.map_err(|_| DocGone)
    }

    /// The document's full state as one Yjs v1 update.
    ///
    /// # Errors
    /// [`DocGone`] when the actor ended.
    pub async fn state(&self) -> Result<Vec<u8>, DocGone> {
        let (reply, answer) = oneshot::channel();
        self.send(ActorMsg::State(reply)).await?;
        answer.await.map_err(|_| DocGone)
    }
}

struct Pending {
    bytes: Vec<u8>,
    actor: Uuid,
    agent_edit: Option<Uuid>,
    clients: Vec<i64>,
}

struct Sess {
    handle: SessionHandle,
    writable: bool,
    frames: u64,
    acked: u64,
    first_step2_pending: bool,
    /// The session's awareness states by Yjs client id: clock and JSON. Never persisted.
    awareness: HashMap<u64, (u32, String)>,
}

/// The most distinct awareness clients one session may hold.
const MAX_AWARENESS_CLIENTS: usize = 16;

enum FlushError {
    /// An error before `COMMIT`: the transaction certainly did not commit.
    Certain,
    /// `COMMIT` failed or its outcome is unknown.
    Uncertain,
    /// The fence refused: this process no longer leads.
    Lost,
    /// The note no longer exists.
    NoteGone,
}

struct FlushDone {
    batch: Vec<Pending>,
    result: Result<i64, FlushError>,
}

type FlushFuture = Pin<Box<dyn Future<Output = FlushDone> + Send>>;

struct Inflight {
    fut: FlushFuture,
    covered: HashMap<SessionId, u64>,
}

struct Actor {
    note: Uuid,
    shared: Arc<Shared>,
    doc: Doc,
    emitted: Arc<Mutex<Vec<Vec<u8>>>>,
    sessions: HashMap<SessionId, Sess>,
    buffer: Vec<Pending>,
    inflight: Option<Inflight>,
    /// Set while the actor serves a system caller's operation: the flush it waits for is exempt
    /// from the purge fence (ADR-0115), so retained data stays erasable.
    flush_exempt: bool,
    doc_seq: i64,
    size_est: usize,
    measure_at: usize,
    warned: bool,
    read_only: bool,
    next_flush_at: Instant,
    flush_now: bool,
    waiters: Vec<oneshot::Sender<bool>>,
    failing_since: Option<Instant>,
    failures: u32,
    idle_since: Option<Instant>,
    stats: Arc<ActorStats>,
    /// When a person's change was last applied (a client frame), for `replace_all`'s refusal.
    last_human: Option<Instant>,
    /// Synthetic awareness entries of agent edits, with the time each one is removed.
    synthetic: Vec<(Instant, AwarenessEntry)>,
}

/// Starts the actor of a loaded document.
pub(crate) fn spawn(
    shared: Arc<Shared>,
    note: Uuid,
    generation: u64,
    loaded: LoadedDocument,
    retire: watch::Receiver<Option<Retire>>,
    on_exit: Box<dyn FnOnce() + Send>,
) -> DocHandle {
    let (tx, rx) = mpsc::channel(shared.config.mailbox.max(1));
    let stats = Arc::new(ActorStats::default());
    stats.bytes.store(loaded.state_bytes, Ordering::Relaxed);
    stats.doc_seq.store(loaded.doc_seq, Ordering::Relaxed);
    let emitted = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&emitted);
    // The observer is installed after the load, so the loaded state is not "emitted".
    let observing = loaded
        .doc
        .observe_update_v1("collab", move |_txn, event| {
            sink.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(event.update.clone());
        })
        .is_ok();
    if !observing {
        tracing::error!(%note, "the document cannot be observed");
    }
    let measure_at = shared.config.soft_doc_bytes;
    let actor = Actor {
        note,
        shared,
        doc: loaded.doc,
        emitted,
        sessions: HashMap::new(),
        buffer: Vec::new(),
        inflight: None,
        flush_exempt: false,
        doc_seq: loaded.doc_seq,
        size_est: loaded.state_bytes,
        measure_at,
        warned: false,
        read_only: loaded.too_large,
        next_flush_at: Instant::now(),
        flush_now: false,
        waiters: Vec::new(),
        failing_since: None,
        failures: 0,
        idle_since: Some(Instant::now()),
        stats: Arc::clone(&stats),
        last_human: None,
        synthetic: Vec::new(),
    };
    let handle = DocHandle {
        note,
        generation,
        tx,
        stats,
    };
    tokio::spawn(actor.run(rx, retire, on_exit));
    handle
}

async fn poll_inflight(inflight: &mut Option<Inflight>) -> FlushDone {
    match inflight {
        Some(inflight) => inflight.fut.as_mut().await,
        None => std::future::pending().await,
    }
}

impl Actor {
    async fn run(
        mut self,
        mut rx: mpsc::Receiver<ActorMsg>,
        mut retire: watch::Receiver<Option<Retire>>,
        on_exit: Box<dyn FnOnce() + Send>,
    ) {
        loop {
            let wake = self.next_wakeup();
            let ended = tokio::select! {
                biased;
                changed = retire.changed() => {
                    let reason = if changed.is_ok() {
                        retire.borrow().unwrap_or(Retire::StepDown)
                    } else {
                        Retire::StepDown
                    };
                    self.retire(reason);
                    true
                }
                done = poll_inflight(&mut self.inflight), if self.inflight.is_some() => {
                    self.on_flush_done(done)
                }
                msg = rx.recv() => match msg {
                    Some(ActorMsg::Exec(job)) => self.exec(job).await,
                    Some(msg) => self.on_msg(msg),
                    None => true,
                },
                () = async {
                    match wake {
                        Some(at) => sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => self.on_timer(),
            };
            if ended {
                break;
            }
        }
        // Waiters learn the outcome: the actor is gone.
        for waiter in self.waiters.drain(..) {
            let _ = waiter.send(false);
        }
        self.stats.bytes.store(0, Ordering::Relaxed);
        self.stats.sessions.store(0, Ordering::Relaxed);
        self.stats.busy.store(false, Ordering::Relaxed);
        rx.close();
        on_exit();
    }

    fn cfg(&self) -> &CollabConfig {
        &self.shared.config
    }

    fn next_wakeup(&self) -> Option<Instant> {
        let expiry = self.synthetic.iter().map(|(at, _)| *at).min();
        let own = if self.inflight.is_none() && !self.buffer.is_empty() {
            Some(if self.flush_now {
                Instant::now()
            } else {
                self.next_flush_at
            })
        } else if self.is_idle() {
            self.idle_since.map(|since| since + self.cfg().idle_unload)
        } else {
            None
        };
        match (own, expiry) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn is_idle(&self) -> bool {
        self.sessions.is_empty()
            && self.buffer.is_empty()
            && self.inflight.is_none()
            && self.waiters.is_empty()
    }

    /// Returns whether the actor ends.
    fn on_timer(&mut self) -> bool {
        self.expire_synthetic();
        if self.inflight.is_none() && !self.buffer.is_empty() {
            self.start_flush();
            return false;
        }
        if self.is_idle()
            && self
                .idle_since
                .is_some_and(|since| since.elapsed() >= self.cfg().idle_unload)
        {
            tracing::debug!(note = %self.note, "the idle document unloads");
            return true;
        }
        false
    }

    fn publish_stats(&self) {
        self.stats
            .sessions
            .store(self.sessions.len(), Ordering::Relaxed);
        self.stats.bytes.store(self.size_est, Ordering::Relaxed);
        self.stats.doc_seq.store(self.doc_seq, Ordering::Relaxed);
        self.stats.busy.store(
            !self.buffer.is_empty() || self.inflight.is_some(),
            Ordering::Relaxed,
        );
    }

    /// Returns whether the actor ends.
    fn on_msg(&mut self, msg: ActorMsg) -> bool {
        let ended = match msg {
            ActorMsg::Join {
                session,
                writable,
                reply,
            } => {
                self.join(session, writable, reply);
                false
            }
            ActorMsg::Leave(id) => {
                self.drop_session(id);
                if self.sessions.is_empty() {
                    self.idle_since = Some(Instant::now());
                }
                false
            }
            ActorMsg::Inbound(id, message) => {
                self.inbound(id, message);
                false
            }
            ActorMsg::SetWritable(id, writable) => {
                if let Some(sess) = self.sessions.get_mut(&id) {
                    sess.writable = writable;
                    if !writable {
                        sess.handle.send(SessionOut::ReadOnly {
                            note: self.note,
                            reason: ReadOnlyReason::Role,
                        });
                    }
                }
                false
            }
            ActorMsg::SetReadOnly(id, reason) => {
                if let Some(sess) = self.sessions.get_mut(&id) {
                    sess.writable = false;
                    sess.handle.send(SessionOut::ReadOnly {
                        note: self.note,
                        reason,
                    });
                }
                false
            }
            ActorMsg::Exec(job) => {
                // Handled in `run`; an `Exec` cannot reach here.
                let _ = job.reply.send(Err(OpError::Unavailable));
                false
            }
            ActorMsg::Flush(reply) => {
                if self.buffer.is_empty() && self.inflight.is_none() {
                    let _ = reply.send(true);
                } else {
                    self.flush_now = true;
                    self.waiters.push(reply);
                }
                false
            }
            ActorMsg::UnloadIfIdle => self.is_idle(),
            ActorMsg::State(reply) => {
                let _ = reply.send(yjs::encode_state(&self.doc));
                false
            }
        };
        self.publish_stats();
        ended
    }

    fn join(&mut self, session: SessionHandle, writable: bool, reply: oneshot::Sender<JoinInfo>) {
        let session_id = session.id;
        let read_only = if self.read_only {
            Some(ReadOnlyReason::TooLarge)
        } else if writable {
            None
        } else {
            Some(ReadOnlyReason::Role)
        };
        self.sessions.insert(
            session.id,
            Sess {
                handle: session,
                writable,
                frames: 0,
                acked: 0,
                first_step2_pending: true,
                awareness: HashMap::new(),
            },
        );
        self.idle_since = None;
        // The joiner gets the other sessions' awareness states with the join reply.
        let awareness: Vec<AwarenessEntry> = self
            .sessions
            .iter()
            .filter(|(other, _)| **other != session_id)
            .flat_map(|(_, sess)| {
                sess.awareness
                    .iter()
                    .map(|(client, (clock, json))| AwarenessEntry {
                        client: *client,
                        clock: *clock,
                        json: json.clone(),
                    })
            })
            .collect();
        let state_vector =
            yrs::updates::encoder::Encode::encode_v1(&self.doc.transact().state_vector());
        let _ = reply.send(JoinInfo {
            doc_seq: self.doc_seq,
            state_vector,
            read_only,
            awareness,
        });
    }

    fn inbound(&mut self, id: SessionId, message: Inbound) {
        match message {
            Inbound::Step1(bytes) => {
                let Some(sess) = self.sessions.get(&id) else {
                    return;
                };
                let diff = StateVector::decode_v1(&bytes)
                    .map(|sv| self.doc.transact().encode_diff_v1(&sv));
                match diff {
                    Ok(diff) => sess.handle.send(SessionOut::Sync {
                        note: self.note,
                        message: SyncOut::Step2(diff),
                    }),
                    Err(_) => self.close_note_session(id, ClosedReason::Resync),
                }
            }
            Inbound::Step2(bytes) => self.frame(id, &bytes, true),
            Inbound::Update(bytes) => self.frame(id, &bytes, false),
            Inbound::Awareness(entries) => self.awareness(id, entries),
        }
    }

    /// Awareness entries the socket has checked: remember them per session, relay them to the
    /// other sessions. Nothing is persisted.
    fn awareness(&mut self, id: SessionId, entries: Vec<AwarenessEntry>) {
        let note = self.note;
        let Some(sess) = self.sessions.get_mut(&id) else {
            return;
        };
        let mut accepted = Vec::with_capacity(entries.len());
        for entry in entries {
            if entry.json == "null" {
                sess.awareness.remove(&entry.client);
            } else if sess.awareness.contains_key(&entry.client)
                || sess.awareness.len() < MAX_AWARENESS_CLIENTS
            {
                sess.awareness
                    .insert(entry.client, (entry.clock, entry.json.clone()));
            } else {
                continue;
            }
            accepted.push(entry);
        }
        if accepted.is_empty() {
            return;
        }
        for (other, sess) in &self.sessions {
            if *other != id {
                sess.handle.send(SessionOut::Awareness {
                    note,
                    entries: accepted.clone(),
                });
            }
        }
    }

    /// Removes a session and tells the others its awareness states are gone.
    fn drop_session(&mut self, id: SessionId) -> Option<Sess> {
        let sess = self.sessions.remove(&id)?;
        if !sess.awareness.is_empty() {
            let gone: Vec<AwarenessEntry> = sess
                .awareness
                .iter()
                .map(|(client, (clock, _))| AwarenessEntry {
                    client: *client,
                    clock: clock.saturating_add(1),
                    json: "null".to_owned(),
                })
                .collect();
            for other in self.sessions.values() {
                other.handle.send(SessionOut::Awareness {
                    note: self.note,
                    entries: gone.clone(),
                });
            }
        }
        Some(sess)
    }

    fn close_note_session(&mut self, id: SessionId, reason: ClosedReason) {
        if let Some(sess) = self.drop_session(id) {
            sess.handle.send(SessionOut::Closed {
                note: self.note,
                reason,
            });
        }
        if self.sessions.is_empty() {
            self.idle_since = Some(Instant::now());
        }
    }

    fn ack(&mut self, id: SessionId) {
        let note = self.note;
        if let Some(sess) = self.sessions.get_mut(&id)
            && sess.frames > sess.acked
        {
            sess.acked = sess.frames;
            sess.handle.send(SessionOut::Persisted {
                note,
                upto: sess.frames,
            });
        }
    }

    /// An Update or SyncStep2 frame.
    fn frame(&mut self, id: SessionId, bytes: &[u8], is_step2: bool) {
        let (max_first, max_update) =
            (self.cfg().max_first_sync_bytes, self.cfg().max_update_bytes);
        let limit = {
            let Some(sess) = self.sessions.get_mut(&id) else {
                return;
            };
            sess.frames += 1;
            let first = is_step2 && std::mem::take(&mut sess.first_step2_pending);
            if !sess.writable || self.read_only {
                // Dropped (never log contents); there is nothing to save, so the frame is
                // covered at once.
                tracing::debug!(note = %self.note, "a read-only session's frame was dropped");
                self.ack_when_clean(id);
                return;
            }
            if first { max_first } else { max_update }
        };
        if bytes.len() > limit {
            self.close_note_session(id, ClosedReason::Resync);
            return;
        }
        let Ok(update) = Update::decode_v1(bytes) else {
            self.close_note_session(id, ClosedReason::Resync);
            return;
        };
        let applied = self.doc.transact_mut().apply_update(update);
        if applied.is_err() {
            self.close_note_session(id, ClosedReason::Resync);
            return;
        }
        let emitted: Vec<Vec<u8>> =
            std::mem::take(&mut *self.emitted.lock().unwrap_or_else(PoisonError::into_inner));
        let actor = match self.sessions.get(&id) {
            Some(sess) => sess.handle.user,
            None => return,
        };
        if !emitted.is_empty() {
            self.last_human = Some(Instant::now());
        }
        for update in emitted {
            for (other, sess) in &self.sessions {
                if *other != id {
                    sess.handle.send(SessionOut::Sync {
                        note: self.note,
                        message: SyncOut::Update(update.clone()),
                    });
                }
            }
            let clients = client_ids(&update);
            self.size_est += update.len();
            if self.buffer.is_empty() && self.next_flush_at <= Instant::now() {
                self.next_flush_at = Instant::now() + self.cfg().flush_interval;
            }
            self.buffer.push(Pending {
                bytes: update,
                actor,
                agent_edit: None,
                clients,
            });
        }
        self.check_size();
        self.ack_when_clean(id);
    }

    /// Acknowledges a frame at once when nothing is buffered and nothing is in flight: then
    /// everything applied is already persisted.
    fn ack_when_clean(&mut self, id: SessionId) {
        if self.buffer.is_empty() && self.inflight.is_none() {
            self.ack(id);
        }
    }

    fn check_size(&mut self) {
        if self.size_est < self.measure_at {
            return;
        }
        let exact = yjs::encode_state(&self.doc).len();
        self.size_est = exact;
        let (soft, hard) = (self.cfg().soft_doc_bytes, self.cfg().hard_doc_bytes);
        self.measure_at = soft.max(exact + soft / 20 + 1);
        if exact >= soft && !self.warned {
            self.warned = true;
            for sess in self.sessions.values() {
                sess.handle.send(SessionOut::Warning { note: self.note });
            }
        }
        if exact >= hard && !self.read_only {
            self.read_only = true;
            for sess in self.sessions.values() {
                sess.handle.send(SessionOut::ReadOnly {
                    note: self.note,
                    reason: ReadOnlyReason::TooLarge,
                });
            }
        }
    }

    fn start_flush(&mut self) {
        let batch = std::mem::take(&mut self.buffer);
        let covered = self
            .sessions
            .iter()
            .map(|(id, sess)| (*id, sess.frames))
            .collect();
        self.next_flush_at = Instant::now() + self.cfg().flush_interval;
        let shared = Arc::clone(&self.shared);
        let note = self.note;
        let exempt = self.flush_exempt;
        self.inflight = Some(Inflight {
            fut: Box::pin(flush_batch(shared, note, batch, exempt)),
            covered,
        });
        self.publish_stats();
    }

    fn backoff(&self) -> Duration {
        let cfg = self.cfg();
        let shift = self.failures.saturating_sub(1).min(16);
        cfg.retry_initial
            .saturating_mul(1_u32 << shift)
            .min(cfg.retry_max)
    }

    /// Returns whether the actor ends.
    fn on_flush_done(&mut self, done: FlushDone) -> bool {
        let Some(inflight) = self.inflight.take() else {
            return false;
        };
        let ended = match done.result {
            Ok(max_seq) => {
                self.doc_seq = self.doc_seq.max(max_seq);
                self.failures = 0;
                self.failing_since = None;
                for (id, upto) in inflight.covered {
                    let note = self.note;
                    if let Some(sess) = self.sessions.get_mut(&id)
                        && upto > sess.acked
                    {
                        sess.acked = upto;
                        sess.handle.send(SessionOut::Persisted { note, upto });
                    }
                }
                if self.buffer.is_empty() {
                    // Clean again: frames that arrived during the flush and changed nothing
                    // (duplicates, empty SyncStep2) are persisted too.
                    let ids: Vec<SessionId> = self.sessions.keys().copied().collect();
                    for id in ids {
                        self.ack(id);
                    }
                }
                false
            }
            Err(FlushError::Certain) => {
                let mut restored = done.batch;
                restored.append(&mut self.buffer);
                self.buffer = restored;
                self.failures += 1;
                let since = *self.failing_since.get_or_insert_with(Instant::now);
                self.next_flush_at = Instant::now() + self.backoff();
                self.flush_now = false;
                for waiter in self.waiters.drain(..) {
                    let _ = waiter.send(false);
                }
                if since.elapsed() >= self.cfg().fail_close_after {
                    self.close_all_sockets(1013);
                }
                false
            }
            Err(FlushError::Uncertain) => {
                self.retire(Retire::Uncertain);
                true
            }
            Err(FlushError::Lost) => {
                self.retire(Retire::StepDown);
                true
            }
            Err(FlushError::NoteGone) => {
                let ids: Vec<SessionId> = self.sessions.keys().copied().collect();
                for id in ids {
                    self.close_note_session(id, ClosedReason::NotFound);
                }
                self.buffer.clear();
                true
            }
        };
        if !ended && self.buffer.is_empty() && self.inflight.is_none() {
            self.flush_now = false;
            for waiter in self.waiters.drain(..) {
                let _ = waiter.send(true);
            }
        }
        if self.sessions.is_empty() {
            self.idle_since.get_or_insert_with(Instant::now);
        }
        self.publish_stats();
        ended
    }

    /// Waits until nothing is buffered or in flight, so a server operation sees what clients
    /// wrote. `Err(true)` when the actor ended meanwhile, `Err(false)` when a flush failed
    /// before `COMMIT` (the updates stay buffered).
    async fn settle(&mut self) -> Result<(), bool> {
        loop {
            if self.inflight.is_none() && self.buffer.is_empty() {
                return Ok(());
            }
            if self.inflight.is_none() {
                self.start_flush();
            }
            let done = poll_inflight(&mut self.inflight).await;
            let failed = matches!(done.result, Err(FlushError::Certain));
            if self.on_flush_done(done) {
                return Err(true);
            }
            if failed {
                return Err(false);
            }
        }
    }

    /// Runs a server operation (plan D10) after the pending writes are saved. Returns whether
    /// the actor ends (an uncertain commit retires it).
    async fn exec(&mut self, job: Box<ExecJob>) -> bool {
        let ExecJob {
            request,
            caller,
            row,
            reply,
        } = *job;
        // A system caller (privacy maintenance) settles under a purge fence too: its flush is
        // exempt, and one that failed before the mark is tried again (ADR-0115).
        self.flush_exempt = caller.principal().is_system();
        let mut settled = self.settle().await;
        if self.flush_exempt && settled == Err(false) {
            settled = self.settle().await;
        }
        if let Err(ended) = settled {
            self.flush_exempt = false;
            let _ = reply.send(Err(OpError::Unavailable));
            return ended;
        }
        // Whether people edited in the last minute, when this actor saw them; unknown otherwise
        // (the operation then asks the database, which also covers a freshly loaded document).
        let people_active = self
            .last_human
            .map(|at| at.elapsed() < Duration::from_secs(60));
        let mut cx = OpCx::new(
            self.note,
            self.doc.clone(),
            self.doc_seq,
            Arc::clone(&self.shared),
            row,
            caller,
        )
        .with_people_active(people_active.filter(|active| *active));
        let result = ops::execute(&mut cx, request).await;
        self.flush_exempt = false;
        self.doc_seq = self.doc_seq.max(cx.doc_seq());
        let retire = cx.retire_requested();
        let effects = cx.take_effects();
        drop(cx);
        if !retire {
            for effect in effects {
                self.live_effect(effect);
            }
        }
        let _ = reply.send(result);
        if retire {
            self.retire(Retire::Uncertain);
        }
        self.publish_stats();
        retire
    }

    /// Applies a committed operation's change to the live document and tells the sessions. The
    /// update is already saved, so it is relayed, not buffered.
    fn live_effect(&mut self, effect: LiveEffect) {
        match effect {
            LiveEffect::Update(bytes) => {
                let Ok(update) = Update::decode_v1(&bytes) else {
                    tracing::error!(note = %self.note, "a committed update cannot be decoded");
                    return;
                };
                if self.doc.transact_mut().apply_update(update).is_err() {
                    tracing::error!(note = %self.note, "a committed update cannot be applied");
                    return;
                }
                let emitted: Vec<Vec<u8>> = std::mem::take(
                    &mut *self.emitted.lock().unwrap_or_else(PoisonError::into_inner),
                );
                for update in emitted {
                    self.size_est += update.len();
                    for sess in self.sessions.values() {
                        sess.handle.send(SessionOut::Sync {
                            note: self.note,
                            message: SyncOut::Update(update.clone()),
                        });
                    }
                }
                self.check_size();
            }
            LiveEffect::Awareness {
                client,
                json,
                lifetime,
            } => {
                let entry = AwarenessEntry {
                    client,
                    clock: 1,
                    json,
                };
                for sess in self.sessions.values() {
                    sess.handle.send(SessionOut::Awareness {
                        note: self.note,
                        entries: vec![entry.clone()],
                    });
                }
                self.synthetic.push((Instant::now() + lifetime, entry));
            }
        }
    }

    /// Removes the synthetic awareness entries whose time is up.
    fn expire_synthetic(&mut self) {
        let now = Instant::now();
        let (expired, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.synthetic)
            .into_iter()
            .partition(|(at, _)| *at <= now);
        self.synthetic = kept;
        for (_, entry) in expired {
            let gone = AwarenessEntry {
                client: entry.client,
                clock: entry.clock.saturating_add(1),
                json: "null".to_owned(),
            };
            for sess in self.sessions.values() {
                sess.handle.send(SessionOut::Awareness {
                    note: self.note,
                    entries: vec![gone.clone()],
                });
            }
        }
    }

    fn close_all_sockets(&mut self, code: u16) {
        for (_, sess) in self.sessions.drain() {
            sess.handle.send(SessionOut::CloseSocket { code });
        }
    }

    fn retire(&mut self, reason: Retire) {
        tracing::debug!(note = %self.note, ?reason, "the document actor retires");
        self.close_all_sockets(reason.close_code());
        self.buffer.clear();
        self.inflight = None;
        self.publish_stats();
    }
}

fn client_ids(update: &[u8]) -> Vec<i64> {
    Update::decode_v1(update)
        .map(|u| {
            let mut ids: Vec<i64> = u
                .state_vector()
                .iter()
                .map(|(client, _)| i64::try_from(client.get()).unwrap_or(i64::MAX))
                .collect();
            ids.sort_unstable();
            ids
        })
        .unwrap_or_default()
}

struct Row {
    bytes: Vec<u8>,
    actors: Vec<Uuid>,
    agent_edit: Option<Uuid>,
}

/// Merges consecutive updates into rows of at most `limit` bytes (a single larger update is its
/// own row); rows of different agent edits do not merge.
fn rows_of(batch: &[Pending], limit: usize) -> Result<Vec<Row>, String> {
    let mut rows = Vec::new();
    let mut group: Vec<&Pending> = Vec::new();
    let mut size = 0_usize;
    let mut finish = |group: &mut Vec<&Pending>| -> Result<(), String> {
        if group.is_empty() {
            return Ok(());
        }
        let bytes = if let [only] = group.as_slice() {
            only.bytes.clone()
        } else {
            yrs::merge_updates_v1(group.iter().map(|p| p.bytes.as_slice()))
                .map_err(|e| e.to_string())?
        };
        let mut seen = HashSet::new();
        let actors = group
            .iter()
            .map(|p| p.actor)
            .filter(|a| seen.insert(*a))
            .collect();
        rows.push(Row {
            bytes,
            actors,
            agent_edit: group[0].agent_edit,
        });
        group.clear();
        Ok(())
    };
    for pending in batch {
        let same = group
            .first()
            .is_none_or(|first| first.agent_edit == pending.agent_edit);
        if !group.is_empty() && (!same || size + pending.bytes.len() > limit) {
            finish(&mut group)?;
            size = 0;
        }
        size += pending.bytes.len();
        group.push(pending);
    }
    finish(&mut group)?;
    Ok(rows)
}

async fn flush_batch(
    shared: Arc<Shared>,
    note: Uuid,
    batch: Vec<Pending>,
    exempt: bool,
) -> FlushDone {
    let result = fenced_flush(&shared, note, &batch, exempt).await;
    FlushDone { batch, result }
}

fn is_fk_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(e) if e.code().as_deref() == Some("23503"))
}

/// One fenced flush transaction (plan D6, D7): epoch check, the document's exclusive write
/// barrier, the rows, the client hints, the projection trigger, then `COMMIT`.
async fn fenced_flush(
    shared: &Shared,
    note: Uuid,
    batch: &[Pending],
    exempt: bool,
) -> Result<i64, FlushError> {
    let config = &shared.config;
    let rows = rows_of(batch, config.flush_row_bytes).map_err(|error| {
        tracing::error!(%note, %error, "buffered updates cannot be merged");
        FlushError::Certain
    })?;
    let mut tx = match shared.fence.begin().await {
        Ok(tx) => tx,
        Err(FenceError::NotLeader | FenceError::Lost) => return Err(FlushError::Lost),
        Err(FenceError::Db(error)) => {
            tracing::warn!(%note, %error, "the flush transaction cannot begin");
            return Err(FlushError::Certain);
        }
    };
    if exempt && let Err(error) = crate::fence::exempt(&mut tx).await {
        let _ = tx.rollback().await;
        tracing::warn!(%note, %error, "the flush transaction cannot begin");
        return Err(FlushError::Certain);
    }
    let now = shared.fence.clock().now();
    let key = note.to_string();
    let mut max_seq = 0_i64;
    let work = async {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('notes.doc:' || $1, 0))")
            .bind(&key)
            .execute(&mut **tx)
            .await?;
        for row in &rows {
            let seq: i64 = sqlx::query_scalar(
                "INSERT INTO notes.doc_update (note_id, update, actor_ids, agent_edit_id, created_at)
                 VALUES ($1, $2, $3, $4, $5) RETURNING seq",
            )
            .bind(note)
            .bind(&row.bytes)
            .bind(&row.actors)
            .bind(row.agent_edit)
            .bind(now)
            .fetch_one(&mut **tx)
            .await?;
            max_seq = max_seq.max(seq);
        }
        let mut hints: Vec<(i64, Uuid)> = batch
            .iter()
            .flat_map(|p| p.clients.iter().map(|c| (*c, p.actor)))
            .collect();
        hints.sort_unstable();
        hints.dedup_by_key(|(client, _)| *client);
        if !hints.is_empty() {
            let clients: Vec<i64> = hints.iter().map(|(c, _)| *c).collect();
            let actors: Vec<Uuid> = hints.iter().map(|(_, a)| *a).collect();
            sqlx::query(
                "INSERT INTO notes.doc_client (note_id, client_id, actor_id, seen_at)
                 SELECT $1, c, a, $4 FROM unnest($2::bigint[], $3::uuid[]) AS t(c, a)
                 ON CONFLICT (note_id, client_id)
                 DO UPDATE SET actor_id = EXCLUDED.actor_id, seen_at = EXCLUDED.seen_at",
            )
            .bind(note)
            .bind(&clients)
            .bind(&actors)
            .bind(now)
            .execute(&mut **tx)
            .await?;
        }
        Ok::<(), sqlx::Error>(())
    }
    .await;
    if let Err(error) = work {
        let gone = is_fk_violation(&error);
        let _ = tx.rollback().await;
        if gone {
            return Err(FlushError::NoteGone);
        }
        tracing::warn!(%note, %error, "the flush failed before commit");
        return Err(FlushError::Certain);
    }
    let event = FlushEvent {
        note_id: note,
        doc_seq: max_seq,
        human: true,
    };
    if let Err(error) = config.projection.after_flush(&mut tx, &event).await {
        let _ = tx.rollback().await;
        tracing::warn!(%note, %error, "the projection trigger failed before commit");
        return Err(FlushError::Certain);
    }
    let mut fault = CommitFault::None;
    if let Some(hooks) = &config.hooks {
        hooks.before_commit(CommitSite::Flush, note).await;
        fault = hooks.commit_fault(CommitSite::Flush, note);
    }
    if fault == CommitFault::FailBeforeCommit {
        let _ = tx.rollback().await;
        return Err(FlushError::Certain);
    }
    match tx.commit().await {
        Ok(()) if fault == CommitFault::FailAfterCommit => Err(FlushError::Uncertain),
        Ok(()) => Ok(max_seq),
        Err(error) => {
            tracing::warn!(%note, %error, "the flush commit failed; the outcome is unknown");
            Err(FlushError::Uncertain)
        }
    }
}
