//! The audit trail (ADR-0006, plan D11): [`record`] in the caller's transaction, the
//! [`AuditWriter`] for high-volume records that must not slow a request, the content gate both
//! apply, and the `audit.domain_writes` consumer.
//!
//! The trail holds ids, refs, field names and outcomes, never content: every `details` value
//! goes through the content gate (see [`check_details`]) before it is written.

use std::net::IpAddr;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures_core::future::BoxFuture;
use regex::Regex;
use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::id::RequestId;
use wrapt_core::refs::Ref;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, Tx};

use crate::AUDIT_SCHEMA;
use crate::consumer::{EventHandler, HandlerCtx, HandlerError};
use crate::dedupe::dedupe;
use crate::envelope::{AuditId, Event, EventId};
use crate::error::EventsError;
use crate::metrics::Metrics;

/// The consumer that records every event as a `domain_write` audit entry.
pub(crate) const DOMAIN_WRITES: &str = "audit.domain_writes";

/// The longest string (or key) `details` may hold, in characters.
pub const MAX_DETAIL_CHARS: usize = 200;

/// What kind of record it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuditCategory {
    /// Sign-ins, token and permission changes.
    Security,
    /// A change to company data (written by the `audit.domain_writes` consumer).
    DomainWrite,
    /// A read of sensitive data.
    SensitiveRead,
    /// An agent's call through the MCP gateway or the CLI (high volume, written asynchronously).
    AgentCall,
}

impl AuditCategory {
    /// The value of the `category` column.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Security => "security",
            Self::DomainWrite => "domain_write",
            Self::SensitiveRead => "sensitive_read",
            Self::AgentCall => "agent_call",
        }
    }
}

/// How the audited action ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuditOutcome {
    /// It happened.
    Success,
    /// It was refused.
    Denied,
    /// It was attempted and failed.
    Failed,
}

impl AuditOutcome {
    /// The value of the `outcome` column.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Denied => "denied",
            Self::Failed => "failed",
        }
    }
}

/// One audit record to write. The actor and correlation id come from the transaction or request
/// context, not from the draft.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditDraft {
    /// The kind of record.
    pub category: AuditCategory,
    /// What happened, such as `token.created`.
    pub action: String,
    /// The entity concerned, with its id.
    pub subject: Option<(Ref, Uuid)>,
    /// How it ended.
    pub outcome: AuditOutcome,
    /// The client address.
    pub ip: Option<IpAddr>,
    /// The client's user agent.
    pub user_agent: Option<String>,
    /// The request.
    pub request_id: Option<RequestId>,
    /// The domain event behind the record.
    pub event_id: Option<EventId>,
    /// Ids, refs, field names and outcomes; never content (the content gate checks it).
    pub details: Value,
}

impl AuditDraft {
    /// A draft with no subject, address, request or event and empty details.
    #[must_use]
    pub fn new(category: AuditCategory, action: impl Into<String>, outcome: AuditOutcome) -> Self {
        Self {
            category,
            action: action.into(),
            subject: None,
            outcome,
            ip: None,
            user_agent: None,
            request_id: None,
            event_id: None,
            details: json!({}),
        }
    }

    /// Sets the entity concerned.
    #[must_use]
    pub fn subject(mut self, reference: Ref, id: Uuid) -> Self {
        self.subject = Some((reference, id));
        self
    }

    /// Sets the details.
    #[must_use]
    pub fn details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }
}

// ---------------------------------------------------------------- the content gate

static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[a-z0-9._%+\-]+@[a-z0-9\-]+(?:\.[a-z0-9\-]+)*\.[a-z]{2,}")
        .unwrap_or_else(|_| unreachable!("a valid pattern"))
});
static URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[a-z][a-z0-9+.\-]*://|\bwww\.")
        .unwrap_or_else(|_| unreachable!("a valid pattern"))
});
/// Spellings that are mostly digits but are not phone numbers: UUIDs, ISO dates/timestamps and
/// IPv4 addresses.
static BENIGN_NUMBERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b",
        r"|\b[0-9a-f]{32}\b",
        // A dotted-quad IPv4 address (valid octets only): the egress record of a connection to an
        // IP literal names it, and an address is not a phone number.
        r"|\b(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\b",
        r"|\b\d{4}-\d{2}-\d{2}(?:[t ]\d{2}:\d{2}(?::\d{2}(?:[.,]\d+)?)?(?:z|[+\-]\d{2}(?::?\d{2})?)?)?"
    ))
    .unwrap_or_else(|_| unreachable!("a valid pattern"))
});
static PHONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\+?[\d(][\d\s().\-]*").unwrap_or_else(|_| unreachable!("a valid pattern"))
});

/// Whether `text` looks like content: an email address, a URL or a phone number (seven or more
/// digits, optionally with spaces, dashes, dots and parentheses and a leading `+`). UUIDs, ISO
/// timestamps and refs such as `T-205` or `L-3/run-42` are not content.
fn looks_like_content(text: &str) -> bool {
    if EMAIL.is_match(text) || URL.is_match(text) {
        return true;
    }
    let cleaned = BENIGN_NUMBERS.replace_all(text, " ");
    PHONE
        .find_iter(&cleaned)
        .any(|m| m.as_str().chars().filter(char::is_ascii_digit).count() >= 7)
}

fn text_ok(text: &str) -> bool {
    text.chars().count() <= MAX_DETAIL_CHARS && !looks_like_content(text)
}

/// The content gate of plan D11. `details` must be a JSON object; every string value and every
/// key, at any depth, is at most 200 characters and is neither an email address, a phone number
/// nor a URL.
///
/// # Errors
/// [`EventsError::AuditContent`] with the JSON path of the first violation (`$` for details that
/// are not an object, `$.a.b[2]` for a value). A violating *key* is shown as `<key>` after its
/// parent's path, so the path never contains the offending text.
pub fn check_details(details: &Value) -> Result<(), EventsError> {
    if !details.is_object() {
        return Err(EventsError::AuditContent { path: "$".into() });
    }
    walk(details, "$")
}

fn walk(value: &Value, path: &str) -> Result<(), EventsError> {
    let fail = |path: String| Err(EventsError::AuditContent { path });
    match value {
        Value::String(s) if !text_ok(s) => fail(path.to_owned()),
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                walk(item, &format!("{path}[{i}]"))?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (key, item) in map {
                if !text_ok(key) {
                    return fail(format!("{path}.<key>"));
                }
                walk(item, &format!("{path}.{key}"))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------- rows

/// One audit row, ready to insert.
#[derive(Debug, Clone)]
struct Row {
    id: Uuid,
    occurred_at: Option<Timestamp>,
    category: AuditCategory,
    action: String,
    actor: Value,
    actor_user_id: Uuid,
    agent_ref: Option<String>,
    subject_ref: Option<String>,
    subject_id: Option<Uuid>,
    outcome: AuditOutcome,
    ip: Option<String>,
    user_agent: Option<String>,
    request_id: Option<String>,
    correlation_id: Option<Uuid>,
    event_id: Option<Uuid>,
    details: Value,
}

fn agent_ref(actor: &Actor) -> Option<String> {
    match actor {
        Actor::Agent { agent, .. } => Some(agent.reference.to_string()),
        _ => None,
    }
}

fn actor_json(actor: &Actor) -> Result<Value, EventsError> {
    serde_json::to_value(actor).map_err(|e| EventsError::Serialize {
        event_type: "audit".into(),
        message: e.to_string(),
    })
}

impl Row {
    fn new(
        draft: AuditDraft,
        actor: &Actor,
        correlation_id: Option<Uuid>,
        occurred_at: Option<Timestamp>,
    ) -> Result<Self, EventsError> {
        check_details(&draft.details)?;
        Ok(Self {
            id: AuditId::new().as_uuid(),
            occurred_at,
            category: draft.category,
            action: draft.action,
            actor: actor_json(actor)?,
            actor_user_id: actor.user_id().as_uuid(),
            agent_ref: agent_ref(actor),
            subject_ref: draft.subject.as_ref().map(|(r, _)| r.to_string()),
            subject_id: draft.subject.as_ref().map(|(_, id)| *id),
            outcome: draft.outcome,
            ip: draft.ip.map(|ip| ip.to_string()),
            user_agent: draft.user_agent,
            request_id: draft.request_id.map(|r| r.to_string()),
            correlation_id,
            event_id: draft.event_id.map(|e| e.as_uuid()),
            details: draft.details,
        })
    }
}

/// Writes one audit record into `audit.entry` in the caller's transaction, so it commits or
/// rolls back with the change it describes. The actor, its accountable user, the agent
/// reference (for an agent actor) and the correlation id come from the transaction.
///
/// Module roles may only `INSERT` into `audit.entry`; nothing is read back.
///
/// # Errors
/// [`EventsError::AuditAgentCall`] for an `agent_call` draft; [`EventsError::AuditContent`] when
/// the details fail the content gate; [`EventsError::NoActor`] for a transaction without an
/// actor; a database error.
pub async fn record(tx: &mut Tx, draft: AuditDraft) -> Result<AuditId, EventsError> {
    let actor = tx.actor().cloned().ok_or(EventsError::NoActor)?;
    record_as(tx, &actor, draft).await
}

/// Like [`record`], but with the actor given instead of taken from the transaction. The
/// transaction's correlation id is kept.
///
/// For a write whose transaction was opened before the actor was known: identity opens the
/// sign-in and sign-out transactions with its system context, and the row must name the user.
/// The caller is responsible for the attribution being true.
///
/// # Errors
/// As [`record`], except that [`EventsError::NoActor`] cannot happen.
pub async fn record_as(
    tx: &mut Tx,
    actor: &Actor,
    draft: AuditDraft,
) -> Result<AuditId, EventsError> {
    if draft.category == AuditCategory::AgentCall {
        return Err(EventsError::AuditAgentCall);
    }
    let entry = document(tx, actor, draft)?;
    let id = sqlx::query_scalar("SELECT wrapt_api_v1.audit_append($1)")
        .bind(entry)
        .fetch_one(&mut **tx)
        .await?;
    Ok(AuditId::from_uuid(id))
}

/// `draft` by the transaction's actor, as the database functions take it.
pub(crate) fn entry(tx: &Tx, draft: AuditDraft) -> Result<Value, EventsError> {
    let actor = tx.actor().ok_or(EventsError::NoActor)?;
    document(tx, actor, draft)
}

fn document(tx: &Tx, actor: &Actor, draft: AuditDraft) -> Result<Value, EventsError> {
    let correlation = tx.correlation_id().map(|c| c.as_uuid());
    let row = Row::new(draft, actor, correlation, None)?;
    Ok(serde_json::json!({
        "category": row.category.as_str(),
        "action": row.action,
        "actor": row.actor,
        "actor_user_id": row.actor_user_id,
        "agent_ref": row.agent_ref,
        "subject_ref": row.subject_ref,
        "subject_id": row.subject_id,
        "outcome": row.outcome.as_str(),
        "ip": row.ip,
        "user_agent": row.user_agent,
        "request_id": row.request_id,
        "correlation_id": row.correlation_id,
        "event_id": row.event_id,
        "details": row.details,
    }))
}

// ---------------------------------------------------------------- the asynchronous writer

/// Settings of the [`AuditWriter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditWriterConfig {
    /// Records the channel (and so the memory) holds; a full channel drops new records.
    pub capacity: usize,
    /// The longest a record waits before it is flushed.
    pub flush_every: Duration,
    /// A flush starts once this many records are buffered, and never writes more at once.
    pub max_batch: usize,
}

impl Default for AuditWriterConfig {
    fn default() -> Self {
        Self {
            capacity: 10_000,
            flush_every: Duration::from_secs(1),
            max_batch: 500,
        }
    }
}

/// What travels on the ordered records channel: a flush request is a barrier behind every
/// record `record_async` queued before it.
enum Item {
    Record(Box<Row>),
    Flush(oneshot::Sender<()>),
}

enum Control {
    Shutdown(oneshot::Sender<()>),
}

/// Writes audit records off the request path: [`record_async`](Self::record_async) never blocks
/// and never fails the request. A crash may lose up to one flush interval of records (ADR-0006).
///
/// The task receives records only while it holds fewer than `capacity` of them, so memory stays
/// bounded even while the database is down.
#[derive(Debug)]
pub struct AuditWriter {
    records: mpsc::Sender<Item>,
    control: mpsc::UnboundedSender<Control>,
    metrics: Arc<Metrics>,
}

impl AuditWriter {
    /// Starts the writer task with metrics of its own (read them with [`metrics`](Self::metrics)).
    /// Use [`Events::audit_writer`](crate::Events::audit_writer) to share the `Events` metrics.
    #[must_use]
    pub fn spawn(db: Db, config: AuditWriterConfig) -> (Self, JoinHandle<()>) {
        Self::spawn_with(db, config, Arc::new(Metrics::default()))
    }

    pub(crate) fn spawn_with(
        db: Db,
        config: AuditWriterConfig,
        metrics: Arc<Metrics>,
    ) -> (Self, JoinHandle<()>) {
        let capacity = config.capacity.max(1);
        let (records, rx) = mpsc::channel(capacity);
        let (control, control_rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run_writer(
            db,
            AuditWriterConfig {
                capacity,
                max_batch: config.max_batch.max(1),
                ..config
            },
            rx,
            control_rx,
        ));
        (
            Self {
                records,
                control,
                metrics,
            },
            task,
        )
    }

    /// The metrics this writer counts drops in.
    #[must_use]
    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// Queues `draft` for the writer. Never blocks. A draft that fails the content gate is
    /// dropped with an `error` log naming the path; so is one that finds the channel full (it
    /// also counts in `audit_async_dropped_total`).
    pub fn record_async(&self, cx: &Ctx, draft: AuditDraft) {
        let action = draft.action.clone();
        let mut draft = draft;
        if draft.request_id.is_none() {
            draft.request_id = Some(cx.request_id());
        }
        let row = match Row::new(
            draft,
            cx.actor(),
            Some(cx.correlation_id().as_uuid()),
            Some(cx.now()),
        ) {
            Ok(row) => row,
            Err(EventsError::AuditContent { path }) => {
                tracing::error!(%action, %path, "audit record dropped: its details fail the content gate");
                return;
            }
            Err(error) => {
                tracing::error!(%action, %error, "audit record dropped");
                return;
            }
        };
        if self.records.try_send(Item::Record(Box::new(row))).is_err() {
            self.metrics.inc_audit_async_dropped();
            tracing::error!(%action, "audit record dropped: the writer's channel is full or closed");
        }
    }

    /// Writes everything queued so far and waits for it.
    pub async fn flush(&self) {
        let (ack, done) = oneshot::channel();
        // `send().await`, so the barrier is never dropped when the channel is full.
        if self.records.send(Item::Flush(ack)).await.is_ok() {
            let _ = done.await;
        }
    }

    /// Writes what is buffered and stops the task.
    pub async fn shutdown(self) {
        let (ack, done) = oneshot::channel();
        if self.control.send(Control::Shutdown(ack)).is_ok() {
            let _ = done.await;
        }
    }
}

const RETRY_INITIAL: Duration = Duration::from_millis(100);
const RETRY_MAX: Duration = Duration::from_secs(5);
/// Attempts a final flush (shutdown, closed channel) makes before it gives up.
const FINAL_ATTEMPTS: u32 = 3;

async fn run_writer(
    db: Db,
    config: AuditWriterConfig,
    mut rx: mpsc::Receiver<Item>,
    mut control: mpsc::UnboundedReceiver<Control>,
) {
    let mut buffer: Vec<Row> = Vec::new();
    // Flush requests met by `drain` that wait for the final flush.
    let mut barriers: Vec<oneshot::Sender<()>> = Vec::new();
    let mut ticker = tokio::time::interval(config.flush_every.max(Duration::from_millis(1)));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // A flush starts at `max_batch` records, and before the buffer (so the channel) is full.
    let threshold = config.max_batch.min(config.capacity);
    loop {
        let can_receive = buffer.len() < config.capacity;
        let mut flushed = Interrupts::default();
        tokio::select! {
            biased;
            command = control.recv() => match command {
                Some(Control::Shutdown(ack)) => {
                    flushed.shutdown = Some(ack);
                    flushed.is_final = true;
                }
                None => flushed.is_final = true,
            },
            item = rx.recv(), if can_receive => match item {
                Some(Item::Record(row)) => {
                    buffer.push(*row);
                    if buffer.len() >= threshold {
                        flushed = flush_all(&db, &config, &mut buffer, None, Some(&mut control)).await;
                    }
                }
                Some(Item::Flush(ack)) => {
                    // Every record queued before the request is already in the buffer.
                    flushed = flush_all(&db, &config, &mut buffer, None, Some(&mut control)).await;
                    flushed.flushes.push(ack);
                }
                None => flushed.is_final = true,
            },
            _ = ticker.tick() => {
                flushed = flush_all(&db, &config, &mut buffer, None, Some(&mut control)).await;
            }
        }
        if flushed.is_final {
            // A shutdown (or a closed channel) writes what is left with the bounded policy.
            drain(&mut rx, &mut buffer, &mut barriers);
            flush_all(&db, &config, &mut buffer, Some(FINAL_ATTEMPTS), None).await;
            for ack in flushed.flushes.drain(..).chain(barriers.drain(..)) {
                let _ = ack.send(());
            }
            if let Some(ack) = flushed.shutdown.take() {
                let _ = ack.send(());
            }
            return;
        }
        for ack in flushed.flushes {
            let _ = ack.send(());
        }
    }
}

fn drain(
    rx: &mut mpsc::Receiver<Item>,
    buffer: &mut Vec<Row>,
    barriers: &mut Vec<oneshot::Sender<()>>,
) {
    while let Ok(item) = rx.try_recv() {
        match item {
            Item::Record(row) => buffer.push(*row),
            Item::Flush(ack) => barriers.push(ack),
        }
    }
}

/// What arrived on the control channel while a flush was retrying.
#[derive(Default)]
struct Interrupts {
    /// Flush requests to acknowledge once the flush is over.
    flushes: Vec<oneshot::Sender<()>>,
    /// A shutdown request.
    shutdown: Option<oneshot::Sender<()>>,
    /// The writer must stop after this flush (a shutdown, or every handle is gone).
    is_final: bool,
}

/// Waits for the next control command; never completes when there is no channel to watch.
async fn next_control(
    control: &mut Option<&mut mpsc::UnboundedReceiver<Control>>,
) -> Option<Control> {
    match control {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// Writes the buffer in batches of at most `max_batch`. A failed batch is retried with backoff
/// and kept: `attempts` is `None` for unlimited retries (the buffer is bounded by the channel's
/// capacity), or the number of tries before the batch is given up with an `error` log.
///
/// With a `control` channel the backoff sleeps listen to it: a shutdown ends the unlimited
/// retries at once and the flush goes on with the bounded policy of [`FINAL_ATTEMPTS`] tries.
async fn flush_all(
    db: &Db,
    config: &AuditWriterConfig,
    buffer: &mut Vec<Row>,
    mut attempts: Option<u32>,
    mut control: Option<&mut mpsc::UnboundedReceiver<Control>>,
) -> Interrupts {
    let mut interrupts = Interrupts::default();
    while !buffer.is_empty() {
        let n = buffer.len().min(config.max_batch);
        let mut delay = RETRY_INITIAL;
        let mut tried = 0;
        loop {
            tried += 1;
            match write_batch(db, &buffer[..n]).await {
                Ok(()) => break,
                Err(error) => {
                    tracing::error!(%error, records = n, attempt = tried, "audit flush failed");
                    if attempts.is_some_and(|max| tried >= max) {
                        tracing::error!(records = n, "audit records lost: the flush kept failing");
                        break;
                    }
                    let sleep = tokio::time::sleep(delay);
                    tokio::pin!(sleep);
                    tokio::select! {
                        () = &mut sleep => {}
                        command = next_control(&mut control) => {
                            if let Some(Control::Shutdown(ack)) = command {
                                interrupts.shutdown = Some(ack);
                            }
                            // Shutting down: stop listening, try at most FINAL_ATTEMPTS more.
                            control = None;
                            interrupts.is_final = true;
                            attempts = Some(FINAL_ATTEMPTS);
                            tried = 0;
                        }
                    }
                    delay = (delay * 2).min(RETRY_MAX);
                }
            }
        }
        buffer.drain(..n);
    }
    interrupts
}

const COLUMNS: &str = "(id, occurred_at, category, action, actor, actor_user_id, agent_ref, \
     subject_ref, subject_id, outcome, ip, user_agent, request_id, correlation_id, event_id, \
     details)";

async fn write_batch(db: &Db, rows: &[Row]) -> Result<(), EventsError> {
    let cx = Ctx::system("audit_writer", Arc::new(SystemClock));
    let mut tx = Tx::begin(db, AUDIT_SCHEMA, &cx).await?;
    for (table, agent_calls) in [("audit.entry", false), ("audit.agent_call", true)] {
        let chosen: Vec<&Row> = rows
            .iter()
            .filter(|r| (r.category == AuditCategory::AgentCall) == agent_calls)
            .collect();
        if chosen.is_empty() {
            continue;
        }
        let mut qb: QueryBuilder<Postgres> =
            QueryBuilder::new(format!("INSERT INTO {table} {COLUMNS} "));
        qb.push_values(chosen, |mut b, r| {
            b.push_bind(r.id)
                .push_bind(r.occurred_at.unwrap_or_else(|| SystemClock.now()))
                .push_bind(r.category.as_str())
                .push_bind(&r.action)
                .push_bind(&r.actor)
                .push_bind(r.actor_user_id)
                .push_bind(&r.agent_ref)
                .push_bind(&r.subject_ref)
                .push_bind(r.subject_id)
                .push_bind(r.outcome.as_str());
            b.push_bind(&r.ip).push_unseparated("::text::inet");
            b.push_bind(&r.user_agent)
                .push_bind(&r.request_id)
                .push_bind(r.correlation_id)
                .push_bind(r.event_id)
                .push_bind(&r.details);
        });
        // A retried batch may have committed before its acknowledgment was lost.
        qb.push(" ON CONFLICT (id, occurred_at) DO NOTHING");
        qb.build().execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------- the domain-writes consumer

/// `audit.domain_writes`: one `domain_write` entry per event, also for types this binary does
/// not know (it needs only the envelope).
pub(crate) struct DomainWrites;

impl EventHandler for DomainWrites {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            write_domain_entry(cx, event)
                .await
                .map_err(|e| HandlerError::from_events_error(&e))
        })
    }
}

async fn write_domain_entry(cx: &HandlerCtx, event: &Event) -> Result<(), EventsError> {
    let actor = actor_json(&event.actor)?;
    let mut tx = Tx::begin(cx.db(), AUDIT_SCHEMA, cx.ctx()).await?;
    if !dedupe(&mut tx, DOMAIN_WRITES, event.id).await? {
        tx.commit().await?;
        return Ok(());
    }
    sqlx::query!(
        "INSERT INTO audit.entry (id, occurred_at, category, action, actor, actor_user_id, \
         agent_ref, subject_ref, subject_id, outcome, event_id, correlation_id, details) \
         VALUES ($1, $2, 'domain_write', $3, $4, $5, $6, $7, $8, 'success', $9, $10, $11)",
        AuditId::new().as_uuid(),
        event.occurred_at,
        event.event_type,
        actor,
        event.actor.user_id().as_uuid(),
        agent_ref(&event.actor),
        event.subject.reference.to_string(),
        event.subject.id,
        event.id.as_uuid(),
        event.correlation_id.as_uuid(),
        json!({"schema_version": event.schema_version}),
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(details: &Value) -> Option<String> {
        match check_details(details) {
            Err(EventsError::AuditContent { path }) => Some(path),
            Ok(()) => None,
            Err(other) => panic!("unexpected error {other}"),
        }
    }

    #[test]
    fn details_must_be_an_object() {
        assert_eq!(path(&json!("x")).as_deref(), Some("$"));
        assert_eq!(path(&json!([1])).as_deref(), Some("$"));
        assert_eq!(path(&json!(null)).as_deref(), Some("$"));
        assert_eq!(path(&json!({})), None);
    }

    #[test]
    fn a_long_string_is_refused() {
        let long = "a".repeat(201);
        assert_eq!(path(&json!({"k": long})).as_deref(), Some("$.k"));
        assert_eq!(path(&json!({"k": "a".repeat(200)})), None);
    }

    #[test]
    fn emails_phones_and_urls_are_refused_at_any_depth() {
        let cases = [
            "ada@example.test",
            "write to ada.l+x@mail.example.test now",
            "+1 (415) 555-0100",
            "415-555-0100",
            "415.555.0100",
            "+14155550100",
            "(415)5550100",
            "https://example.test/a",
            "ftp://x",
            "see www.example.test",
        ];
        for bad in cases {
            assert_eq!(
                path(&json!({"a": {"b": ["ok", "ok", bad]}})).as_deref(),
                Some("$.a.b[2]"),
                "{bad}"
            );
        }
    }

    #[test]
    fn keys_are_checked_and_the_path_hides_them() {
        let p = path(&json!({"a": {"ada@example.test": 1}}));
        assert_eq!(p.as_deref(), Some("$.a.<key>"));
        let p = path(&json!({"a".repeat(201): 1}));
        assert_eq!(p.as_deref(), Some("$.<key>"));
    }

    #[test]
    fn ids_refs_timestamps_and_plain_words_are_accepted() {
        let ok = json!({
            "uuid": "0192f3a4-7b1c-7d2e-8f3a-4b5c6d7e8f90",
            "digits_uuid": "00000000-0000-7000-8000-000000000001",
            "bare_uuid": "0192f3a47b1c7d2e8f3a4b5c6d7e8f90",
            "at": "2026-10-22T13:06:11Z",
            "at_fraction": "2026-10-22T13:06:11.123456+02:00",
            "date": "2026-10-22",
            "ref": "T-205",
            "run": "L-3/run-42",
            "refs": ["T-205", "TH-1", "WG-1"],
            "field": "assignee_id",
            "outcome": "denied",
            "n": 12345678901_u64,
            "nested": {"version": 3, "steps": "1, 2, 3"},
        });
        assert_eq!(path(&ok), None);
    }

    #[test]
    fn ipv4_addresses_are_accepted_and_phone_lookalikes_are_not() {
        let ok = json!({
            "a": "203.0.113.5",
            "b": "10.20.0.5",
            "c": "255.255.255.255",
            "d": "192.0.2.1:8443",
            "e": "2001:db8::1",
        });
        assert_eq!(path(&ok), None);
        // Not an address (an octet over 255) or a phone number written with dots: still refused.
        assert_eq!(
            path(&json!({"a": "999.999.999.999"})).as_deref(),
            Some("$.a")
        );
        assert_eq!(path(&json!({"a": "415.555.0100"})).as_deref(), Some("$.a"));
        // An address does not hide a phone number beside it.
        assert_eq!(
            path(&json!({"a": "10.0.0.1 or 415-555-0100"})).as_deref(),
            Some("$.a")
        );
    }

    #[test]
    fn short_digit_runs_are_accepted() {
        assert_eq!(path(&json!({"a": "123456", "b": "12 34 56"})), None);
        assert_eq!(path(&json!({"a": "1234567"})).as_deref(), Some("$.a"));
    }

    #[test]
    fn the_category_and_outcome_strings_match_the_schema() {
        let cats = [
            (AuditCategory::Security, "security"),
            (AuditCategory::DomainWrite, "domain_write"),
            (AuditCategory::SensitiveRead, "sensitive_read"),
            (AuditCategory::AgentCall, "agent_call"),
        ];
        for (c, s) in cats {
            assert_eq!(c.as_str(), s);
        }
        assert_eq!(AuditOutcome::Denied.as_str(), "denied");
    }

    #[tokio::test]
    async fn a_batch_delivered_twice_lands_once() {
        use wrapt_core::id::UserId;
        use wrapt_core::principal::{Principal, PrincipalKind, Role};
        use wrapt_testkit::{TestDb, manual_clock};
        let test = TestDb::new().await.unwrap();
        let actor = Actor::System {
            user_id: UserId::from_uuid(Uuid::from_u128(0xA1)),
            component: "test".into(),
        };
        let principal = Principal::new(actor.user_id(), Role::Member, PrincipalKind::Session);
        let cx = Ctx::builder(actor, principal, manual_clock())
            .build()
            .unwrap();
        let make = |action: &str, category: AuditCategory| {
            Row::new(
                AuditDraft::new(category, action, AuditOutcome::Success),
                cx.actor(),
                None,
                Some(cx.now()),
            )
            .unwrap()
        };
        let first = vec![
            make("one", AuditCategory::Security),
            make("two", AuditCategory::AgentCall),
        ];
        write_batch(test.db(), &first).await.unwrap();
        // The acknowledgment was lost: the same ids and timestamps arrive again, with fresh rows.
        let mut again = first.clone();
        again.push(make("three", AuditCategory::Security));
        write_batch(test.db(), &again).await.unwrap();
        let entries: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.entry")
            .fetch_one(test.admin())
            .await
            .unwrap();
        let calls: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.agent_call")
            .fetch_one(test.admin())
            .await
            .unwrap();
        assert_eq!((entries, calls), (2, 1));
        test.close().await.unwrap();
    }
}
