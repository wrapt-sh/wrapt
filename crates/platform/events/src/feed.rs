//! The published feed (plan D8): reading it in `feed_seq` order and waking up when it grows.
//!
//! The feed is the outbox rows that carry a `feed_seq`. `events_feed` notifications carry the
//! highest `feed_seq` of a batch; a notification is only a wake-up (it can be lost), so readers
//! also poll, and [`FeedListener`] re-reads the head after every reconnection.

use std::future::Future;
use std::time::Duration;

use serde_json::{Map, Value};
use sqlx::postgres::PgListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::id::CorrelationId;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_db::Db;
use wrapt_db::Tx;

use crate::SCHEMA;
use crate::envelope::{AclSnapshot, Event, EventId, Subject};
use crate::error::EventsError;
use wrapt_jobs::WAKE_CHANNEL as JOBS_WAKE_CHANNEL;

use crate::wake::{self, ConsumerWakes, WAKE_CHANNEL, Wake};

/// The notification channel the publisher notifies after a batch.
pub const CHANNEL: &str = "events_feed";

/// The `application_name` of the listener's connection.
pub const LISTENER_APPLICATION_NAME: &str = "wrapt-events-feed-listener";

/// Whether [`read_after`] loads the payload column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Payloads {
    /// No payload: the column is not selected and every payload is `Value::Null`.
    Without,
    /// The stored payload.
    With,
}

/// The highest published `feed_seq`, or `None` when nothing has been published.
///
/// # Errors
/// A database error.
pub async fn head(db: &Db, cx: &Ctx) -> Result<Option<i64>, EventsError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let head = sqlx::query_scalar!("SELECT max(feed_seq) FROM events.outbox")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(head)
}

/// Up to `limit` events with `feed_seq > after`, in `feed_seq` order, as stored: the stored
/// `schema_version` and no upcasting (`known` is `true`). With [`Payloads::Without`] the payload
/// column is not read and the payload is `Value::Null`.
///
/// # Errors
/// A database error, or [`EventsError::Decode`] for a row that cannot be read as an envelope.
pub async fn read_after(
    db: &Db,
    cx: &Ctx,
    after: i64,
    limit: u32,
    payloads: Payloads,
) -> Result<Vec<Event>, EventsError> {
    let limit = i64::from(limit);
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let raws: Vec<RawEvent> = match payloads {
        Payloads::With => sqlx::query!(
            r#"SELECT id, occurred_at, type AS event_type, schema_version, actor, subject_ref,
                      subject_id, subject_version, payload, acl, causation_id, facets, client_key,
                      traceparent, correlation_id, feed_seq AS "feed_seq!"
               FROM events.outbox WHERE feed_seq > $1 ORDER BY feed_seq LIMIT $2"#,
            after,
            limit
        )
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|r| RawEvent {
            id: r.id,
            occurred_at: r.occurred_at,
            event_type: r.event_type,
            schema_version: r.schema_version,
            actor: r.actor,
            subject_ref: r.subject_ref,
            subject_id: r.subject_id,
            subject_version: r.subject_version,
            payload: r.payload,
            acl: r.acl,
            causation_id: r.causation_id,
            facets: r.facets,
            client_key: r.client_key,
            traceparent: r.traceparent,
            correlation_id: r.correlation_id,
            feed_seq: r.feed_seq,
        })
        .collect(),
        Payloads::Without => sqlx::query!(
            r#"SELECT id, occurred_at, type AS event_type, schema_version, actor, subject_ref,
                      subject_id, subject_version, acl, causation_id, facets, client_key,
                      traceparent, correlation_id, feed_seq AS "feed_seq!"
               FROM events.outbox WHERE feed_seq > $1 ORDER BY feed_seq LIMIT $2"#,
            after,
            limit
        )
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|r| RawEvent {
            id: r.id,
            occurred_at: r.occurred_at,
            event_type: r.event_type,
            schema_version: r.schema_version,
            actor: r.actor,
            subject_ref: r.subject_ref,
            subject_id: r.subject_id,
            subject_version: r.subject_version,
            payload: Value::Null,
            acl: r.acl,
            causation_id: r.causation_id,
            facets: r.facets,
            client_key: r.client_key,
            traceparent: r.traceparent,
            correlation_id: r.correlation_id,
            feed_seq: r.feed_seq,
        })
        .collect(),
    };
    tx.commit().await?;
    raws.into_iter().map(RawEvent::into_event).collect()
}

/// One `events.outbox` row as the database returns it. The feed reader and the consumer runtime
/// both build it and convert it with [`RawEvent::into_event`].
#[derive(sqlx::FromRow)]
pub(crate) struct RawEvent {
    pub(crate) id: Uuid,
    pub(crate) occurred_at: Timestamp,
    pub(crate) event_type: String,
    pub(crate) schema_version: i16,
    pub(crate) actor: Value,
    pub(crate) subject_ref: String,
    pub(crate) subject_id: Uuid,
    pub(crate) subject_version: Option<i64>,
    pub(crate) payload: Value,
    pub(crate) acl: Value,
    pub(crate) causation_id: Option<Uuid>,
    pub(crate) facets: Option<Value>,
    pub(crate) client_key: Option<String>,
    pub(crate) traceparent: Option<String>,
    pub(crate) correlation_id: Uuid,
    pub(crate) feed_seq: i64,
}

impl RawEvent {
    /// The envelope, at the stored version (`known = true`). Errors name the column and the
    /// `feed_seq`, never a value (ADR-0019).
    pub(crate) fn into_event(self) -> Result<Event, EventsError> {
        let feed_seq = self.feed_seq;
        let bad = |what: &'static str| EventsError::Decode { feed_seq, what };
        let actor: Actor = serde_json::from_value(self.actor).map_err(|_| bad("actor"))?;
        let acl: AclSnapshot = serde_json::from_value(self.acl).map_err(|_| bad("acl"))?;
        let reference: Ref = self.subject_ref.parse().map_err(|_| bad("subject_ref"))?;
        let version = self
            .subject_version
            .map(|v| Version::try_from(v).map_err(|_| bad("subject_version")))
            .transpose()?;
        let schema_version =
            u16::try_from(self.schema_version).map_err(|_| bad("schema_version"))?;
        let facets = match self.facets {
            None | Some(Value::Null) => None,
            Some(Value::Object(m)) => Some(m),
            Some(_) => return Err(bad("facets")),
        };
        Ok(Event {
            id: EventId::from_uuid(self.id),
            event_type: self.event_type,
            schema_version,
            occurred_at: self.occurred_at,
            actor,
            subject: Subject {
                reference,
                id: self.subject_id,
                version,
            },
            payload: self.payload,
            facets: facets.map(|m: Map<String, Value>| m),
            causation_id: self.causation_id,
            correlation_id: CorrelationId::from_uuid(self.correlation_id),
            client_key: self.client_key,
            traceparent: self.traceparent,
            acl,
            feed_seq,
            known: true,
        })
    }
}

/// Wake-ups for readers of the feed: one `LISTEN` connection that publishes the highest
/// `feed_seq` it knows of and, with [`spawn_with_wakes`](Self::spawn_with_wakes), wakes consumers
/// by type.
#[derive(Debug, Clone, Copy)]
pub struct FeedListener;

const RECONNECT_BACKOFF: Duration = Duration::from_millis(200);

impl FeedListener {
    /// Starts the listener task. The receiver holds the highest `feed_seq` heard so far (0 before
    /// the first answer); it never goes down. After every (re)connection the task reads
    /// [`head`] and publishes it, so a notification lost while the connection was down is
    /// covered. Errors are logged and retried after a short backoff; the task ends when
    /// `shutdown` resolves.
    ///
    /// `cx` is the system context the head reads use. It listens to `events_feed` only; the
    /// consumers' typed wake is [`spawn_with_wakes`](Self::spawn_with_wakes).
    pub fn spawn(
        db: &Db,
        cx: Ctx,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> (watch::Receiver<i64>, JoinHandle<()>) {
        let wakes = ConsumerWakes::new();
        let rx = wakes.head();
        (
            rx,
            Self::run_listener(db.clone(), cx, wakes, false, shutdown),
        )
    }

    /// [`spawn`](Self::spawn) plus the typed wake of consumers, on the same connection: it listens
    /// to `events_feed` and `events_wake` and wakes the consumers registered in `wakes` (see
    /// [`ConsumerRunner::with_wakes`](crate::ConsumerRunner::with_wakes)).
    ///
    /// - After every (re)connection it raises the head and wakes every consumer, because
    ///   notifications sent while it was disconnected are lost.
    /// - `events_wake` with `seq` and `types`: the head rises, the batch is remembered and the
    ///   consumers that match a type are woken. Without `types` (an oversized batch) everyone is.
    /// - `events_wake` with `consumers` (an admin change): those consumers are woken.
    /// - `events_feed` with a `seq` that a typed batch announced: only the head rises. Any other
    ///   `seq` comes from a publisher that sends no typed wake (an older binary): everyone is
    ///   woken.
    ///
    /// - With job wakes ([`ConsumerWakes::with_jobs`]) it also listens to `jobs_wake` on the same
    ///   connection, feeds each payload to them and wakes every queue after a (re)connection.
    ///
    /// The receiver is `wakes.head()`.
    pub fn spawn_with_wakes(
        db: &Db,
        cx: Ctx,
        wakes: ConsumerWakes,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> (watch::Receiver<i64>, JoinHandle<()>) {
        let rx = wakes.head();
        (
            rx,
            Self::run_listener(db.clone(), cx, wakes, true, shutdown),
        )
    }

    fn run_listener(
        db: Db,
        cx: Ctx,
        wakes: ConsumerWakes,
        typed: bool,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            tokio::pin!(shutdown);
            loop {
                tokio::select! {
                    () = &mut shutdown => return,
                    result = listen_once(&db, &cx, &wakes, typed) => {
                        match result {
                            Ok(()) => tracing::warn!("the events listener lost its connection"),
                            Err(error) => tracing::warn!(%error, "the events listener failed"),
                        }
                    }
                }
                tokio::select! {
                    () = &mut shutdown => return,
                    () = tokio::time::sleep(RECONNECT_BACKOFF) => {}
                }
            }
        })
    }
}

/// One connection's life: listen, publish the head, forward notifications until the connection
/// drops (`Ok`) or fails (`Err`). With `typed` it also listens to `events_wake` and wakes
/// consumers.
async fn listen_once(
    db: &Db,
    cx: &Ctx,
    wakes: &ConsumerWakes,
    typed: bool,
) -> Result<(), EventsError> {
    let mut listener = PgListener::connect_with(db.listener_pool()).await?;
    sqlx::query("SELECT set_config('application_name', $1, false)")
        .bind(LISTENER_APPLICATION_NAME)
        .execute(&mut listener)
        .await?;
    if typed {
        listener.listen_all([CHANNEL, WAKE_CHANNEL]).await?;
        if wakes.jobs().is_some() {
            listener.listen(JOBS_WAKE_CHANNEL).await?;
        }
    } else {
        listener.listen(CHANNEL).await?;
    }
    // After LISTEN: anything published from here on notifies us; anything before is in the head.
    // A plugin may not read the feed: its consumers learn the head from their own first step.
    if !db.has_one_role()
        && let Some(head) = head(db, cx).await?
    {
        wakes.raise_head(head);
    }
    if typed {
        // Notifications sent while we were disconnected are lost: look at everything once.
        wakes.wake_all();
        if let Some(jobs) = wakes.jobs() {
            jobs.notify_all();
        }
    }
    loop {
        let Some(notification) = listener.try_recv().await? else {
            return Ok(());
        };
        let payload = notification.payload();
        if notification.channel() == JOBS_WAKE_CHANNEL {
            if let Some(jobs) = wakes.jobs() {
                jobs.handle_notification(payload);
            }
        } else if notification.channel() == WAKE_CHANNEL {
            match wake::parse(payload) {
                Some(Wake::Batch { seq, types }) => {
                    wakes.raise_head(seq);
                    wakes.remember_typed(seq);
                    match types {
                        Some(types) => wakes.wake_types(&types),
                        None => wakes.wake_all(),
                    }
                }
                Some(Wake::Consumers(names)) => wakes.wake_consumers(&names),
                None => {
                    tracing::warn!("events_wake notification with a payload that cannot be read");
                    wakes.wake_all();
                }
            }
        } else {
            match payload.parse::<i64>() {
                Ok(seq) => {
                    wakes.raise_head(seq);
                    // Its typed batch already woke the consumers; any other bare notification
                    // comes from a publisher without a typed wake.
                    if typed && !wakes.take_typed(seq) {
                        wakes.wake_all();
                    }
                }
                Err(_) => {
                    tracing::warn!("events_feed notification with a payload that is not a number");
                    if typed {
                        wakes.wake_all();
                    }
                }
            }
        }
    }
}
