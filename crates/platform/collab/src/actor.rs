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
//! * **Stop.** A drain does not wait for the mailbox. It saves what the document holds at that
//!   moment, retries a failed write until its deadline and ends the actor. Frames that are still in
//!   the mailbox or arrive later are not acknowledged, so their clients send them again. The handle
//!   of an ended document knows whether everything was saved.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout_at};
use uuid::Uuid;
use wrapt_doc_format::yjs;
use yrs::updates::decoder::Decode;
use yrs::{Doc, ReadTxn, StateVector, Transact, Update};

use wrapt_core::principal::SYSTEM_USER_ID;

use crate::caller::Caller;
use crate::config::CollabConfig;
use crate::deps::CollabDeps;
use crate::error::CollabError;
use crate::hooks::{CommitFault, CommitSite, FlushEvent, SessionCounts, SyntheticAwareness};
use crate::leader::{Fence, FenceError};
use crate::loader::LoadedDocument;
use crate::ops::{self, DocRequest, ExecInput, OpError};
use crate::registry::Retire;
use crate::session::{
    AwarenessEntry, ClosedReason, Inbound, ReadOnlyReason, SessionHandle, SessionId, SessionOut,
    SyncOut,
};
use crate::store::{AppendRow, ClientHint};

/// What every actor of a registry shares.
pub(crate) struct Shared {
    pub(crate) fence: Fence,
    pub(crate) config: CollabConfig,
    pub(crate) deps: CollabDeps,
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
    /// Whether the actor ended and everything the document held is saved. Never set by one that
    /// broke.
    pub(crate) saved: AtomicBool,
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
    Flush(oneshot::Sender<bool>),
    UnloadIfIdle,
    State(oneshot::Sender<Vec<u8>>),
    Exec(Box<ExecJob>),
}

/// The order to save what the document holds and to end.
pub(crate) struct Drain {
    until: Instant,
    ended: oneshot::Sender<()>,
}

/// A server operation for the actor (plan D10): the request, who asks, and the `doc_request` row
/// that carries it when it came through the queue.
pub(crate) struct ExecJob {
    pub(crate) request: DocRequest,
    pub(crate) caller: Caller,
    pub(crate) row: Option<Uuid>,
    pub(crate) reply: oneshot::Sender<Result<serde_json::Value, OpError>>,
}

/// What a server operation gave, for its caller.
struct Answer {
    reply: oneshot::Sender<Result<serde_json::Value, OpError>>,
    result: Result<serde_json::Value, OpError>,
    /// The actor ends with it.
    ended: bool,
}

/// The mailbox of one open document.
#[derive(Clone)]
pub struct DocHandle {
    pub(crate) note: Uuid,
    pub(crate) generation: u64,
    pub(crate) tx: mpsc::Sender<ActorMsg>,
    /// Apart from the mailbox, which may be full of changes: they are not saved yet, and their
    /// clients send them again.
    drains: mpsc::Sender<Drain>,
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

    /// Changes whether the session may write (a role change).
    ///
    /// # Errors
    /// [`DocGone`] when the actor ended.
    pub async fn set_writable(&self, session: SessionId, writable: bool) -> Result<(), DocGone> {
        self.send(ActorMsg::SetWritable(session, writable)).await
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

    /// Flushes the buffer now and waits for the commit. `Ok(false)` when the flush failed.
    ///
    /// # Errors
    /// [`DocGone`] when the actor ended.
    pub async fn flush(&self) -> Result<bool, DocGone> {
        let (reply, answer) = oneshot::channel();
        self.send(ActorMsg::Flush(reply)).await?;
        answer.await.map_err(|_| DocGone)
    }

    /// Whether the actor ended and everything the document held is saved.
    pub(crate) fn is_saved(&self) -> bool {
        self.stats.saved.load(Ordering::SeqCst)
    }

    /// Saves what the document holds and ends its actor, or gives up when `until` has passed.
    /// [`is_saved`](Self::is_saved) then tells what came of it.
    pub(crate) async fn drain(&self, until: Instant) {
        let (ended, answer) = oneshot::channel();
        if let Ok(Ok(())) = timeout_at(until, self.drains.send(Drain { until, ended })).await {
            // The actor looks at the time itself; this is for one that hangs.
            let _ = timeout_at(until + Duration::from_millis(500), answer).await;
        }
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
    /// When a person's change was last applied (a client frame), for the request handlers.
    last_human: Option<Instant>,
    /// Synthetic awareness entries of server operations, with the time each one is removed.
    synthetic: Vec<(Instant, AwarenessEntry)>,
    /// When the hook last heard the session counts, for the periodic report.
    last_report: Instant,
    /// The actor ends, and something it held is not saved or nobody knows.
    unsaved: bool,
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
    let (drains, drain) = mpsc::channel(1);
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
    let mut actor = Actor {
        note,
        shared,
        doc: loaded.doc,
        emitted,
        sessions: HashMap::new(),
        last_report: Instant::now(),
        buffer: Vec::new(),
        inflight: None,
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
        unsaved: false,
    };
    // The normalizer's load-time repairs are buffered like any update and saved by the first
    // flush.
    actor.run_on_load();
    let handle = DocHandle {
        note,
        generation,
        tx,
        drains,
        stats,
    };
    tokio::spawn(actor.run(rx, drain, retire, on_exit));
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
        mut drain: mpsc::Receiver<Drain>,
        mut retire: watch::Receiver<Option<Retire>>,
        on_exit: Box<dyn FnOnce() + Send>,
    ) {
        loop {
            let wake = self.next_wakeup();
            let flush_due = self.inflight.is_none()
                && !self.buffer.is_empty()
                && self.next_flush_at <= Instant::now();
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
                Some(Drain { until, ended }) = drain.recv() => {
                    let _ = timeout_at(until, self.drain()).await;
                    self.retire(Retire::StepDown);
                    self.tell_whether_saved();
                    rx.close();
                    let _ = ended.send(());
                    true
                }
                // Before the next message: the mailbox of a busy document is never empty.
                () = std::future::ready(()), if flush_due => {
                    self.start_flush();
                    false
                }
                msg = rx.recv() => match msg {
                    Some(ActorMsg::Exec(job)) => {
                        let Answer { reply, result, ended } = self.exec(job).await;
                        if ended {
                            // First the mailbox, then the answer: who asks again right away
                            // then loads the document anew instead of queueing here.
                            self.tell_whether_saved();
                            rx.close();
                        }
                        let _ = reply.send(result);
                        ended
                    }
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
        self.tell_whether_saved();
        rx.close();
        // Otherwise the next stop has to hear of it.
        if !self.unsaved {
            on_exit();
        }
    }

    fn tell_whether_saved(&self) {
        self.stats.saved.store(!self.unsaved, Ordering::SeqCst);
    }

    fn run_on_load(&mut self) {
        let Some(hook) = self.shared.config.document_hook.clone() else {
            return;
        };
        hook.on_load(&mut self.doc);
        self.take_repairs();
        self.publish_stats();
    }

    /// Moves what the document emitted since the last drain, which is the effect of the
    /// normalizer's system-origin transactions, into the buffer and to **every** session
    /// (including the one whose update triggered the repair).
    fn take_repairs(&mut self) {
        let emitted: Vec<Vec<u8>> =
            std::mem::take(&mut *self.emitted.lock().unwrap_or_else(PoisonError::into_inner));
        for update in emitted {
            for sess in self.sessions.values() {
                sess.handle.send(SessionOut::Sync {
                    note: self.note,
                    message: SyncOut::Update(update.clone()),
                });
            }
            self.size_est += update.len();
            if self.buffer.is_empty() && self.next_flush_at <= Instant::now() {
                self.next_flush_at = Instant::now() + self.cfg().flush_interval;
            }
            self.buffer.push(Pending {
                bytes: update,
                actor: SYSTEM_USER_ID.as_uuid(),
                agent_edit: None,
                clients: Vec::new(),
            });
        }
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
        let report = self.report_due();
        [own, expiry, report].into_iter().flatten().min()
    }

    /// When the session counts are next reported, while sessions are open and a hook listens.
    fn report_due(&self) -> Option<Instant> {
        if self.sessions.is_empty() {
            return None;
        }
        let hooks = self.shared.config.hooks.as_ref()?;
        Some(self.last_report + hooks.session_report_interval())
    }

    /// Tells the module's hook how many people have the document open.
    fn report_sessions(&mut self) {
        self.last_report = Instant::now();
        let Some(hooks) = &self.shared.config.hooks else {
            return;
        };
        let mut viewers = std::collections::HashSet::new();
        let mut editors = std::collections::HashSet::new();
        for sess in self.sessions.values() {
            viewers.insert(sess.handle.user);
            if sess.writable {
                editors.insert(sess.handle.user);
            }
        }
        hooks.sessions_changed(
            self.note,
            SessionCounts {
                viewers: u32::try_from(viewers.len()).unwrap_or(u32::MAX),
                editors: u32::try_from(editors.len()).unwrap_or(u32::MAX),
            },
        );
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
        if self.report_due().is_some_and(|at| at <= Instant::now()) {
            self.report_sessions();
        }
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
            ActorMsg::Exec(job) => {
                // Handled in `run`; an `Exec` cannot reach here.
                let _ = job.reply.send(Err(OpError::Unavailable));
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
        self.report_sessions();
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
        self.report_sessions();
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
        if let Some(hook) = self.shared.config.document_hook.clone()
            && hook.validates_updates()
        {
            // The module's limits are checked on a private merged copy first: a refused frame
            // is never applied to the live document, persisted or relayed.
            let Ok(candidate) = yjs::fork(&self.doc, None) else {
                self.close_note_session(id, ClosedReason::Resync);
                return;
            };
            let Ok(copy) = Update::decode_v1(bytes) else {
                self.close_note_session(id, ClosedReason::Resync);
                return;
            };
            if candidate.transact_mut().apply_update(copy).is_err() {
                self.close_note_session(id, ClosedReason::Resync);
                return;
            }
            if let Err(reason) = hook.validate_update(&self.doc, &candidate) {
                tracing::warn!(note = %self.note, %reason, "a client update broke the document's limits and was refused");
                self.close_note_session(id, ClosedReason::Resync);
                return;
            }
        }
        let applied = self.doc.transact_mut().apply_update(update);
        if applied.is_err() {
            self.close_note_session(id, ClosedReason::Resync);
            return;
        }
        let emitted: Vec<Vec<u8>> =
            std::mem::take(&mut *self.emitted.lock().unwrap_or_else(PoisonError::into_inner));
        if !emitted.is_empty() {
            self.last_human = Some(Instant::now());
        }
        let mut origin: Option<i64> = None;
        let actor = match self.sessions.get(&id) {
            Some(sess) => sess.handle.user,
            None => return,
        };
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
            origin = origin.or_else(|| clients.first().copied());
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
        if let Some(hook) = self.shared.config.document_hook.clone() {
            hook.after_update(&mut self.doc, origin);
            self.take_repairs();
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
        self.inflight = Some(Inflight {
            fut: Box::pin(flush_batch(shared, note, batch)),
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
                self.unsaved = true;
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

    /// Writes until nothing is buffered or in flight. The caller limits the time.
    async fn drain(&mut self) {
        loop {
            if self.inflight.is_none() {
                if self.buffer.is_empty() {
                    return;
                }
                self.start_flush();
            }
            let done = poll_inflight(&mut self.inflight).await;
            let failed = matches!(done.result, Err(FlushError::Certain));
            if self.on_flush_done(done) {
                return;
            }
            if failed {
                sleep_until(self.next_flush_at).await;
            }
        }
    }

    /// Runs a server operation (plan D10) after the pending writes are saved. An uncertain
    /// commit ends the actor.
    async fn exec(&mut self, job: Box<ExecJob>) -> Answer {
        let ExecJob {
            request,
            caller,
            row,
            reply,
        } = *job;
        if let Err(ended) = self.settle().await {
            return Answer {
                reply,
                result: Err(OpError::Unavailable),
                ended,
            };
        }
        // Whether people edited in the last minute, when this actor saw them; unknown otherwise
        // (the handler then asks the database, which also covers a freshly loaded document).
        let people_active = self
            .last_human
            .map(|at| at.elapsed() < Duration::from_secs(60))
            .filter(|active| *active);
        let executed = ops::execute(
            &self.shared,
            ExecInput {
                doc_id: self.note,
                live: &self.doc,
                doc_seq: self.doc_seq,
                people_active,
                row,
                caller: &caller,
                request: &request,
            },
        )
        .await;
        if let Some(seq) = executed.doc_seq {
            self.doc_seq = self.doc_seq.max(seq);
        }
        if !executed.retire && executed.result.is_ok() {
            if let Some(bytes) = executed.update {
                self.apply_committed(&bytes);
            }
            for state in executed.awareness {
                self.show_awareness(state);
            }
        }
        if executed.retire {
            self.retire(Retire::Uncertain);
        }
        self.publish_stats();
        Answer {
            reply,
            result: executed.result,
            ended: executed.retire,
        }
    }

    /// Applies a committed operation's update to the live document and tells the sessions. The
    /// update is already saved, so it is relayed, not buffered.
    fn apply_committed(&mut self, bytes: &[u8]) {
        let Ok(update) = Update::decode_v1(bytes) else {
            tracing::error!(note = %self.note, "a committed update cannot be decoded");
            return;
        };
        if self.doc.transact_mut().apply_update(update).is_err() {
            tracing::error!(note = %self.note, "a committed update cannot be applied");
            return;
        }
        let emitted: Vec<Vec<u8>> =
            std::mem::take(&mut *self.emitted.lock().unwrap_or_else(PoisonError::into_inner));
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

    /// Shows a synthetic awareness state to every session for its lifetime.
    fn show_awareness(&mut self, state: SyntheticAwareness) {
        let entry = AwarenessEntry {
            client: state.client,
            clock: 1,
            json: state.json,
        };
        for sess in self.sessions.values() {
            sess.handle.send(SessionOut::Awareness {
                note: self.note,
                entries: vec![entry.clone()],
            });
        }
        self.synthetic
            .push((Instant::now() + state.lifetime, entry));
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
        self.unsaved |=
            reason == Retire::Uncertain || !self.buffer.is_empty() || self.inflight.is_some();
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

/// Merges consecutive updates into rows of at most `limit` bytes (a single larger update is its
/// own row); rows of different agent edits do not merge.
/// Whether any flushed row carries a person (or agent) as actor, not only the system actor of
/// normalization repairs.
fn has_human_actor(rows: &[AppendRow]) -> bool {
    rows.iter()
        .flat_map(|row| row.actor_ids.iter())
        .any(|actor| *actor != SYSTEM_USER_ID.as_uuid())
}

fn rows_of(batch: &[Pending], limit: usize) -> Result<Vec<AppendRow>, String> {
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
        rows.push(AppendRow {
            bytes,
            actor_ids: actors,
            agent_edit_id: group[0].agent_edit,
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

async fn flush_batch(shared: Arc<Shared>, note: Uuid, batch: Vec<Pending>) -> FlushDone {
    let result = fenced_flush(&shared, note, &batch).await;
    FlushDone { batch, result }
}

/// One fenced flush transaction (plan D6, D7): epoch check, the document's exclusive write
/// barrier, the rows, the client hints, the module's `after_flush` hook, then `COMMIT`.
async fn fenced_flush(shared: &Shared, note: Uuid, batch: &[Pending]) -> Result<i64, FlushError> {
    let config = &shared.config;
    let store = shared.deps.store.as_ref();
    let rows = rows_of(batch, config.flush_row_bytes).map_err(|error| {
        tracing::error!(%note, %error, "buffered updates cannot be merged");
        FlushError::Certain
    })?;
    let mut tx = match shared.fence.begin().await {
        Ok(tx) => tx,
        Err(FenceError::NotLeader | FenceError::Lost) => return Err(FlushError::Lost),
        Err(error @ (FenceError::Db(_) | FenceError::Store(_))) => {
            tracing::warn!(%note, %error, "the flush transaction cannot begin");
            return Err(FlushError::Certain);
        }
    };
    let now = shared.fence.clock().now();
    let mut hints: Vec<ClientHint> = batch
        .iter()
        .flat_map(|p| {
            p.clients.iter().map(|c| ClientHint {
                client_id: *c,
                actor_id: p.actor,
            })
        })
        .collect();
    hints.sort_unstable_by_key(|h| (h.client_id, h.actor_id));
    hints.dedup_by_key(|h| h.client_id);
    let work = async {
        store.lock_doc_write(&mut tx, note).await?;
        let max_seq = store.append_updates(&mut tx, note, &rows, now).await?;
        if !hints.is_empty() {
            store
                .upsert_client_hints(&mut tx, note, &hints, now)
                .await?;
        }
        Ok::<i64, CollabError>(max_seq)
    }
    .await;
    let max_seq = match work {
        Ok(max_seq) => max_seq,
        Err(error) => {
            let _ = tx.rollback().await;
            if matches!(error, CollabError::DocGone) {
                return Err(FlushError::NoteGone);
            }
            tracing::warn!(%note, %error, "the flush failed before commit");
            return Err(FlushError::Certain);
        }
    };
    let event = FlushEvent {
        doc: note,
        doc_seq: max_seq,
        human: has_human_actor(&rows),
    };
    if let Some(hooks) = &config.hooks
        && let Err(error) = hooks.after_flush(&mut tx, &event).await
    {
        let _ = tx.rollback().await;
        tracing::warn!(%note, %error, "the after-flush hook failed before commit");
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::atomic::AtomicUsize;

    use tokio::sync::mpsc::UnboundedReceiver;
    use yrs::updates::encoder::Encode;
    use yrs::{GetString, Map, Text};

    use super::*;
    use crate::hooks::DocumentHook;
    use crate::testing::{dead_db, null_deps};

    const WAIT: Duration = Duration::from_millis(500);

    fn fast() -> CollabConfig {
        CollabConfig {
            flush_interval: Duration::from_millis(20),
            retry_initial: Duration::from_millis(20),
            retry_max: Duration::from_millis(40),
            ..CollabConfig::default()
        }
    }

    /// An actor over a document, a leader fence and a database that is not there: flushes fail
    /// before commit, so nothing is ever persisted or acknowledged by a flush.
    fn start(
        config: CollabConfig,
        doc: Doc,
    ) -> (DocHandle, watch::Sender<Option<Retire>>, Arc<ActorStats>) {
        let deps = null_deps();
        let fence = Fence::new(dead_db(), Arc::clone(&deps.clock), Arc::clone(&deps.store));
        fence.lead(1);
        let shared = Arc::new(Shared {
            fence,
            config,
            deps,
        });
        let state_bytes = yjs::encode_state(&doc).len();
        let loaded = LoadedDocument {
            doc,
            doc_seq: 0,
            snapshot_upto: 0,
            rows: 0,
            state_bytes,
            too_large: false,
        };
        // The sender stays alive: a dropped one retires the actor like a step-down.
        let (retire_tx, retire_rx) = watch::channel(None);
        let handle = spawn(
            shared,
            Uuid::now_v7(),
            1,
            loaded,
            retire_rx,
            Box::new(|| {}),
        );
        let stats = Arc::clone(&handle.stats);
        (handle, retire_tx, stats)
    }

    fn text_doc(text: &str) -> Doc {
        let doc = yjs::new_doc(Some(7));
        if !text.is_empty() {
            let t = doc.get_or_insert_text("t");
            t.insert(&mut doc.transact_mut(), 0, text);
        }
        doc
    }

    /// An edit as a client would send it: the update that `change` produces on `doc`.
    fn edit(doc: &Doc, change: impl FnOnce(&mut yrs::TransactionMut)) -> Vec<u8> {
        let before = doc.transact().state_vector();
        change(&mut doc.transact_mut());
        doc.transact().encode_diff_v1(&before)
    }

    fn insert(doc: &Doc, at: u32, text: &str) -> Vec<u8> {
        let t = doc.get_or_insert_text("t");
        edit(doc, |txn| t.insert(txn, at, text))
    }

    fn text_of(doc: &Doc) -> String {
        doc.get_or_insert_text("t").get_string(&doc.transact())
    }

    async fn join(
        handle: &DocHandle,
        writable: bool,
    ) -> (SessionId, UnboundedReceiver<SessionOut>, JoinInfo) {
        let (session, rx) = SessionHandle::channel(Uuid::now_v7());
        let id = session.id;
        let info = handle.join(session, writable).await.unwrap();
        (id, rx, info)
    }

    async fn next(rx: &mut UnboundedReceiver<SessionOut>) -> SessionOut {
        tokio::time::timeout(WAIT, rx.recv())
            .await
            .expect("a message arrives")
            .expect("the channel is open")
    }

    async fn nothing(rx: &mut UnboundedReceiver<SessionOut>) {
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(rx.try_recv().is_err(), "no message expected");
    }

    fn sync_update(message: &SessionOut) -> Vec<u8> {
        match message {
            SessionOut::Sync {
                message: SyncOut::Update(bytes),
                ..
            } => bytes.clone(),
            other => panic!("expected a sync update, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn step1_is_answered_with_what_the_client_misses() {
        let (handle, _retire, _) = start(fast(), text_doc("hello"));
        let (id, mut rx, info) = join(&handle, true).await;
        assert_eq!(info.doc_seq, 0);
        assert_eq!(info.read_only, None);
        let empty = StateVector::default().encode_v1();
        handle.inbound(id, Inbound::Step1(empty)).await.unwrap();
        let SessionOut::Sync {
            message: SyncOut::Step2(diff),
            ..
        } = next(&mut rx).await
        else {
            panic!("expected SyncStep2");
        };
        let client = yjs::new_doc(Some(9));
        crate::loader::apply_update(&client, &diff).unwrap();
        assert_eq!(text_of(&client), "hello");
    }

    #[tokio::test]
    async fn a_malformed_step1_ends_only_that_session_with_resync() {
        let (handle, _retire, _) = start(fast(), text_doc(""));
        let (id, mut rx, _) = join(&handle, true).await;
        handle
            .inbound(id, Inbound::Step1(vec![0xff, 0xff, 0xff]))
            .await
            .unwrap();
        assert!(matches!(
            next(&mut rx).await,
            SessionOut::Closed {
                reason: ClosedReason::Resync,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn an_update_reaches_the_other_sessions_but_not_its_sender_and_is_not_acknowledged_before_a_commit()
     {
        let (handle, _retire, stats) = start(fast(), text_doc(""));
        let (a, mut rx_a, _) = join(&handle, true).await;
        let (_b, mut rx_b, _) = join(&handle, true).await;
        let client = yjs::new_doc(Some(11));
        let update = insert(&client, 0, "hi");
        handle.inbound(a, Inbound::Update(update)).await.unwrap();
        let relayed = sync_update(&next(&mut rx_b).await);
        let copy = yjs::new_doc(Some(12));
        crate::loader::apply_update(&copy, &relayed).unwrap();
        assert_eq!(text_of(&copy), "hi");
        nothing(&mut rx_a).await;
        // The flush cannot commit (no database), so the frame stays unacknowledged and buffered.
        assert!(stats.busy.load(Ordering::Relaxed));
        assert_eq!(
            text_of(&crate::loader::build_document_from_state(
                &handle.state().await.unwrap()
            )),
            "hi"
        );
    }

    #[tokio::test]
    async fn a_viewer_receives_updates_but_its_frames_are_dropped_and_acknowledged_at_once() {
        let (handle, _retire, stats) = start(fast(), text_doc(""));
        let (editor, _rx_e, _) = join(&handle, true).await;
        let (viewer, mut rx_v, info) = join(&handle, false).await;
        assert_eq!(info.read_only, Some(ReadOnlyReason::Role));
        let client = yjs::new_doc(Some(21));
        handle
            .inbound(viewer, Inbound::Update(insert(&client, 0, "x")))
            .await
            .unwrap();
        assert_eq!(
            next(&mut rx_v).await,
            SessionOut::Persisted {
                note: handle.note_id(),
                upto: 1
            }
        );
        assert!(!stats.busy.load(Ordering::Relaxed));
        let other = yjs::new_doc(Some(22));
        handle
            .inbound(editor, Inbound::Update(insert(&other, 0, "ok")))
            .await
            .unwrap();
        let relayed = sync_update(&next(&mut rx_v).await);
        let copy = yjs::new_doc(Some(23));
        crate::loader::apply_update(&copy, &relayed).unwrap();
        assert_eq!(text_of(&copy), "ok", "the viewer's own frame was dropped");
    }

    #[tokio::test]
    async fn an_update_over_the_limit_ends_the_session_with_resync() {
        let config = CollabConfig {
            max_update_bytes: 16,
            ..fast()
        };
        let (handle, _retire, _) = start(config, text_doc(""));
        let (id, mut rx, _) = join(&handle, true).await;
        let client = yjs::new_doc(Some(31));
        handle
            .inbound(id, Inbound::Update(insert(&client, 0, &"x".repeat(64))))
            .await
            .unwrap();
        assert!(matches!(
            next(&mut rx).await,
            SessionOut::Closed {
                reason: ClosedReason::Resync,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn awareness_is_relayed_to_others_remembered_for_joiners_and_cleared_on_leave() {
        let (handle, _retire, _) = start(fast(), text_doc(""));
        let (a, mut rx_a, _) = join(&handle, true).await;
        let (_b, mut rx_b, _) = join(&handle, true).await;
        let entry = AwarenessEntry {
            client: 5,
            clock: 1,
            json: "{\"name\":\"Ada Example\"}".to_owned(),
        };
        handle
            .inbound(a, Inbound::Awareness(vec![entry.clone()]))
            .await
            .unwrap();
        assert_eq!(
            next(&mut rx_b).await,
            SessionOut::Awareness {
                note: handle.note_id(),
                entries: vec![entry.clone()]
            }
        );
        nothing(&mut rx_a).await;
        let (_c, _rx_c, info) = join(&handle, true).await;
        assert_eq!(info.awareness, vec![entry]);
        handle.leave(a).await.unwrap();
        let SessionOut::Awareness { entries, .. } = next(&mut rx_b).await else {
            panic!("expected awareness");
        };
        assert_eq!(entries[0].client, 5);
        assert_eq!(entries[0].json, "null");
        assert_eq!(entries[0].clock, 2);
    }

    #[tokio::test]
    async fn an_idle_document_unloads() {
        let config = CollabConfig {
            idle_unload: Duration::from_millis(60),
            ..fast()
        };
        let (handle, _retire, _) = start(config, text_doc("x"));
        tokio::time::timeout(WAIT, async {
            while !handle.is_gone() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the idle actor ends");
    }

    #[tokio::test]
    async fn an_unflushed_actor_does_not_unload() {
        let config = CollabConfig {
            idle_unload: Duration::from_millis(60),
            ..fast()
        };
        let (handle, _retire, _) = start(config, text_doc(""));
        let (id, _rx, _) = join(&handle, true).await;
        let client = yjs::new_doc(Some(41));
        handle
            .inbound(id, Inbound::Update(insert(&client, 0, "pending")))
            .await
            .unwrap();
        handle.leave(id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!handle.is_gone(), "its buffer is not saved yet");
    }

    #[tokio::test]
    async fn a_retire_closes_every_socket_with_1012() {
        let (handle, retire, _) = start(fast(), text_doc(""));
        let (_a, mut rx, _) = join(&handle, true).await;
        retire.send_replace(Some(Retire::StepDown));
        assert_eq!(next(&mut rx).await, SessionOut::CloseSocket { code: 1012 });
    }

    #[test]
    fn retire_codes() {
        assert_eq!(Retire::StepDown.close_code(), 1012);
        assert_eq!(Retire::Crash.close_code(), 1012);
        assert_eq!(Retire::Uncertain.close_code(), 1013);
    }

    fn pending(bytes: &[u8], actor: u128, agent_edit: Option<u128>) -> Pending {
        Pending {
            bytes: bytes.to_vec(),
            actor: Uuid::from_u128(actor),
            agent_edit: agent_edit.map(Uuid::from_u128),
            clients: Vec::new(),
        }
    }

    #[test]
    fn rows_merge_up_to_the_limit_dedupe_actors_and_keep_agent_edits_apart() {
        let doc = yjs::new_doc(Some(51));
        let batch: Vec<Pending> = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(i, text)| pending(&insert(&doc, u32::try_from(i).unwrap(), text), 1, None))
            .collect();
        let merged = rows_of(&batch, usize::MAX).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].actor_ids, vec![Uuid::from_u128(1)]);
        let copy = yjs::new_doc(Some(52));
        crate::loader::apply_update(&copy, &merged[0].bytes).unwrap();
        assert_eq!(text_of(&copy), "abc");
        // A single update larger than the limit is its own row; every update then is one row.
        assert_eq!(rows_of(&batch, 1).unwrap().len(), 3);
        // Different agent edits never merge; actors are listed once each.
        let mixed = vec![
            pending(&batch[0].bytes, 1, Some(9)),
            pending(&batch[1].bytes, 2, Some(9)),
            pending(&batch[2].bytes, 1, None),
        ];
        let rows = rows_of(&mixed, usize::MAX).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].agent_edit_id, Some(Uuid::from_u128(9)));
        assert_eq!(
            rows[0].actor_ids,
            vec![Uuid::from_u128(1), Uuid::from_u128(2)]
        );
        assert_eq!(rows[1].agent_edit_id, None);
    }

    #[test]
    fn system_only_rows_are_not_human_edits() {
        let row = |actors: Vec<Uuid>| AppendRow {
            bytes: vec![],
            actor_ids: actors,
            agent_edit_id: None,
        };
        let system = SYSTEM_USER_ID.as_uuid();
        assert!(!has_human_actor(&[row(vec![system])]));
        assert!(has_human_actor(&[row(vec![system, Uuid::from_u128(1)])]));
        assert!(!has_human_actor(&[]));
    }

    /// A fake normalizer: it keeps a `flags.bang` marker in step with a "!" in the text, and
    /// stamps `meta.loaded` at load. Both repairs are idempotent.
    #[derive(Default)]
    struct Normalizer {
        loads: AtomicUsize,
        origins: Mutex<Vec<Option<i64>>>,
    }

    impl DocumentHook for Normalizer {
        fn on_load(&self, doc: &mut Doc) {
            self.loads.fetch_add(1, Ordering::SeqCst);
            let meta = doc.get_or_insert_map("meta");
            if meta.get(&doc.transact(), "loaded").is_none() {
                meta.insert(&mut doc.transact_mut(), "loaded", true);
            }
        }

        fn after_update(&self, doc: &mut Doc, origin: Option<i64>) {
            self.origins.lock().unwrap().push(origin);
            let bang = doc
                .get_or_insert_text("t")
                .get_string(&doc.transact())
                .contains('!');
            let flags = doc.get_or_insert_map("flags");
            if bang && flags.get(&doc.transact(), "bang").is_none() {
                flags.insert(&mut doc.transact_mut(), "bang", true);
            }
        }
    }

    fn with_normalizer(normalizer: &Arc<Normalizer>) -> CollabConfig {
        let hook: Arc<dyn DocumentHook> = Arc::clone(normalizer) as Arc<dyn DocumentHook>;
        CollabConfig {
            document_hook: Some(hook),
            ..fast()
        }
    }

    #[tokio::test]
    async fn the_normalizer_runs_at_load_and_its_repair_is_buffered_for_the_next_flush() {
        let normalizer = Arc::new(Normalizer::default());
        let (handle, _retire, stats) = start(with_normalizer(&normalizer), text_doc(""));
        assert_eq!(normalizer.loads.load(Ordering::SeqCst), 1);
        assert!(
            stats.busy.load(Ordering::Relaxed),
            "the load-time repair waits for a flush"
        );
        let state = crate::loader::build_document_from_state(&handle.state().await.unwrap());
        assert!(
            state
                .get_or_insert_map("meta")
                .get(&state.transact(), "loaded")
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_repair_after_a_client_update_goes_to_every_session_including_the_sender() {
        let normalizer = Arc::new(Normalizer::default());
        let (handle, _retire, _) = start(with_normalizer(&normalizer), text_doc(""));
        let (a, mut rx_a, _) = join(&handle, true).await;
        let (_b, mut rx_b, _) = join(&handle, true).await;
        let client = yjs::new_doc(Some(61));
        handle
            .inbound(a, Inbound::Update(insert(&client, 0, "hi!")))
            .await
            .unwrap();
        // The other session gets the client's update first, then the repair.
        let user_update = sync_update(&next(&mut rx_b).await);
        let repair_b = sync_update(&next(&mut rx_b).await);
        // The sender gets only the repair: its own update is not echoed.
        let repair_a = sync_update(&next(&mut rx_a).await);
        nothing(&mut rx_a).await;
        assert_eq!(repair_a, repair_b);
        let mirror = yjs::new_doc(Some(62));
        crate::loader::apply_update(&mirror, &user_update).unwrap();
        crate::loader::apply_update(&mirror, &repair_b).unwrap();
        assert!(
            mirror
                .get_or_insert_map("flags")
                .get(&mirror.transact(), "bang")
                .is_some()
        );
        assert_eq!(text_of(&mirror), "hi!");
        // The hook saw the client's id as the origin, once per update.
        let origins = normalizer.origins.lock().unwrap().clone();
        assert_eq!(origins, vec![Some(61)]);
        // The repair is idempotent: a second update with the marker present adds none.
        handle
            .inbound(a, Inbound::Update(insert(&client, 3, "!")))
            .await
            .unwrap();
        let _ = sync_update(&next(&mut rx_b).await);
        nothing(&mut rx_b).await;
    }

    /// A validating hook: the candidate's text may not grow past three characters.
    struct Short;

    impl DocumentHook for Short {
        fn on_load(&self, _: &mut Doc) {}
        fn after_update(&self, _: &mut Doc, _: Option<i64>) {}
        fn validates_updates(&self) -> bool {
            true
        }
        fn validate_update(&self, live: &Doc, candidate: &Doc) -> Result<(), String> {
            let (before, after) = (text_of(live).len(), text_of(candidate).len());
            if after > 3 && after > before {
                Err("too long".to_owned())
            } else {
                Ok(())
            }
        }
    }

    #[tokio::test]
    async fn a_refused_update_is_not_applied_persisted_or_relayed_and_ends_the_session() {
        let hook: Arc<dyn DocumentHook> = Arc::new(Short);
        let config = CollabConfig {
            document_hook: Some(hook),
            ..fast()
        };
        let (handle, _retire, _) = start(config, text_doc(""));
        let (a, mut rx_a, _) = join(&handle, true).await;
        let (_b, mut rx_b, _) = join(&handle, true).await;
        let client = yjs::new_doc(Some(71));
        handle
            .inbound(a, Inbound::Update(insert(&client, 0, "hi")))
            .await
            .unwrap();
        let _ = sync_update(&next(&mut rx_b).await);
        handle
            .inbound(a, Inbound::Update(insert(&client, 2, "ghost!")))
            .await
            .unwrap();
        // The sender's session ends with `resync`; the other session hears nothing.
        loop {
            match next(&mut rx_a).await {
                SessionOut::Closed { reason, .. } => {
                    assert_eq!(reason, ClosedReason::Resync);
                    break;
                }
                SessionOut::Persisted { .. } => {}
                other => panic!("unexpected {other:?}"),
            }
        }
        nothing(&mut rx_b).await;
        let state = crate::loader::build_document_from_state(&handle.state().await.unwrap());
        assert_eq!(text_of(&state), "hi");
    }

    #[tokio::test]
    async fn a_hook_that_does_not_opt_in_is_never_asked_to_validate() {
        // `Normalizer` keeps the default `validates_updates() == false`: its updates are applied
        // as before, with no candidate built.
        let normalizer = Arc::new(Normalizer::default());
        let (handle, _retire, _) = start(with_normalizer(&normalizer), text_doc(""));
        let (a, _rx_a, _) = join(&handle, true).await;
        let client = yjs::new_doc(Some(72));
        handle
            .inbound(a, Inbound::Update(insert(&client, 0, "plenty of text")))
            .await
            .unwrap();
        let state = crate::loader::build_document_from_state(&handle.state().await.unwrap());
        assert_eq!(text_of(&state), "plenty of text");
    }
}
