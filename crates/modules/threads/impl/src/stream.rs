//! The live side of the chat stream (plan D5, ADR-0005): what the server's realtime streams
//! `thread/output` (persisted) and `thread/delta` (ephemeral) are made of.
//!
//! * [`StreamSink`] is how ingest and the shared append path hand a committed event, or a delta,
//!   to the realtime layer after the commit. The server implements it over
//!   `wrapt_realtime::Streams`; elsewhere [`NoSink`] does nothing.
//! * [`replay`] and [`head`] are the persisted stream's source over `threads.event`;
//!   [`authorize`] is the one authorizer of both streams: Read on the thread under its full ACL
//!   (plan D9), no administrator bypass.
//!
//! Publication is recoverable: the hub compares [`head`] (= `thread.last_seq`) with what it
//! delivered, so an event that was committed but never published is delayed, never lost.

use futures_core::future::BoxFuture;
use serde_json::Value;
use sqlx::Row;
use wrapt_core::principal::Principal;
use wrapt_core::{Actor, Ctx};
use wrapt_db::{Db, RetryPolicy, retry_tx};
use wrapt_threads_api::events::v1::{Event, EventKind, VERSION};
use wrapt_threads_api::{EventOrigin, ThreadsError};

use crate::repo::{self, Which};
use crate::service::{Failure, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// Receives committed events and deltas for live fan-out.
pub trait StreamSink: Send + Sync {
    /// A persisted event at `seq` of thread `key`, committed. Called after the commit, never
    /// inside a transaction. Failures are the sink's to swallow: the head reconciliation covers
    /// them.
    fn output<'a>(
        &'a self,
        db: &'a Db,
        key: &'a str,
        seq: u64,
        event: &'a Value,
    ) -> BoxFuture<'a, ()>;

    /// A delta (`message.agent.delta`, `tool.output.delta`) of thread `key`: not stored, shown
    /// while watched.
    fn delta(&self, key: &str, data: Value);
}

/// A sink that publishes nothing (workers, tools, tests that do not watch).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSink;

impl StreamSink for NoSink {
    fn output<'a>(&'a self, _: &'a Db, _: &'a str, _: u64, _: &'a Value) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn delta(&self, _: &str, _: Value) {}
}

/// The merge hook of `thread/delta` (`StreamMode::Ephemeral::merge`): consecutive
/// `message.agent.delta` values with the same `data.msg_id` concatenate `data.text`, consecutive
/// `tool.output.delta` values with the same `data.call_id` concatenate `data.chunk`. Anything
/// else does not merge. Returns `true` when `next` was merged into `pending`.
#[must_use]
pub fn merge_delta(pending: &mut Value, next: &Value) -> bool {
    let (kind, id_key, text_key) = match next.get("kind").and_then(Value::as_str) {
        Some("message.agent.delta") => ("message.agent.delta", "msg_id", "text"),
        Some("tool.output.delta") => ("tool.output.delta", "call_id", "chunk"),
        _ => return false,
    };
    if pending.get("kind").and_then(Value::as_str) != Some(kind) {
        return false;
    }
    let (Some(a), Some(b)) = (pending.get("data"), next.get("data")) else {
        return false;
    };
    let (Some(id_a), Some(id_b)) = (
        a.get(id_key).and_then(Value::as_str),
        b.get(id_key).and_then(Value::as_str),
    ) else {
        return false;
    };
    let (Some(text_a), Some(text_b)) = (
        a.get(text_key).and_then(Value::as_str),
        b.get(text_key).and_then(Value::as_str),
    ) else {
        return false;
    };
    if id_a != id_b {
        return false;
    }
    let joined = format!("{text_a}{text_b}");
    pending["data"][text_key] = Value::String(joined);
    true
}

/// The JSON of an event as streamed and as `GET /events` serves it (ADR-0052 section 7).
#[allow(clippy::too_many_arguments)] // one stored event row, split over plain parameters
pub(crate) fn event_json(
    key: &str,
    seq: i64,
    at: wrapt_core::Timestamp,
    turn: Option<&str>,
    parent: Option<&str>,
    origin: EventOrigin,
    kind: &str,
    data: &Value,
) -> Result<Value, ThreadsError> {
    let event = Event {
        v: VERSION,
        thread: key.to_owned(),
        seq: u64::try_from(seq).map_err(unavailable)?,
        at,
        turn: turn.map(str::to_owned),
        parent: parent.map(str::to_owned),
        origin,
        kind: EventKind::from_wire(kind),
        data: data.clone(),
    };
    serde_json::to_value(event).map_err(unavailable)
}

fn system(deps: &ThreadsDeps) -> Ctx {
    Ctx::system("threads.stream", deps.clock.clone())
}

fn which(key: &str) -> Result<Which, ThreadsError> {
    repo::parse_key(key).ok_or(ThreadsError::NotFound)
}

/// The persisted chunks of `thread/output` with `seq >= from`, ascending, at most `limit`.
///
/// # Errors
/// `NotFound` for an unknown thread, `Unavailable`.
pub async fn replay(
    deps: &ThreadsDeps,
    key: &str,
    from: u64,
    limit: usize,
) -> Result<Vec<(u64, Value)>, ThreadsError> {
    let cx = system(deps);
    let which = which(key)?;
    let from = i64::try_from(from).unwrap_or(i64::MAX);
    let limit = i64::try_from(limit.clamp(1, 1000)).unwrap_or(1000);
    let key = key.to_owned();
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let key = key.clone();
        Box::pin(async move {
            let row = repo::read_system(tx, which, false).await?;
            let rows = sqlx::query(
                "SELECT seq, at, turn, parent, origin, kind, payload FROM threads.event
                 WHERE thread_id = $1 AND seq >= $2 ORDER BY seq LIMIT $3",
            )
            .bind(row.id)
            .bind(from)
            .bind(limit)
            .fetch_all(&mut **tx)
            .await?;
            let authors = crate::chat::ConsoleAuthors::load(tx, row.id, row.owner_id).await?;
            let mut out = Vec::with_capacity(rows.len());
            for r in rows {
                let seq: i64 = r.try_get("seq")?;
                let origin: String = r.try_get("origin")?;
                let turn: Option<String> = r.try_get("turn")?;
                let parent: Option<String> = r.try_get("parent")?;
                let kind: String = r.try_get("kind")?;
                let mut payload: Value = r.try_get("payload")?;
                let at = r.try_get("at")?;
                let origin = EventOrigin::parse(&origin).ok_or_else(|| unavailable("origin"))?;
                authors.fill(origin, &kind, at, &mut payload);
                let json = event_json(
                    &key,
                    seq,
                    at,
                    turn.as_deref(),
                    parent.as_deref(),
                    origin,
                    &kind,
                    &payload,
                )?;
                out.push((u64::try_from(seq).map_err(unavailable)?, json));
            }
            Ok::<_, Failure>(out)
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// The highest committed `seq` of the thread (`0` when it has no events).
///
/// # Errors
/// `NotFound`, `Unavailable`.
pub async fn head(deps: &ThreadsDeps, key: &str) -> Result<u64, ThreadsError> {
    let cx = system(deps);
    let which = which(key)?;
    let last = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(
            async move { Ok::<_, Failure>(repo::read_system(tx, which, false).await?.last_seq) },
        )
    })
    .await
    .map_err(ThreadsError::from)?;
    u64::try_from(last).map_err(unavailable)
}

/// Whether `principal` may read thread `key`'s stream: Read on the thread under its ACL, the
/// same decision as `GET /threads/{key}`. An unknown or hidden thread is `false`.
///
/// # Errors
/// `Unavailable` when the decision cannot be made now.
pub async fn authorize(
    deps: &ThreadsDeps,
    principal: &Principal,
    key: &str,
) -> Result<bool, ThreadsError> {
    let Some(which) = repo::parse_key(key) else {
        return Ok(false);
    };
    let cx = Ctx::builder(
        Actor::User {
            user_id: principal.user_id,
        },
        principal.clone(),
        deps.clock.clone(),
    )
    .build()
    .map_err(unavailable)?;
    let service = crate::service::Service::new(deps.clone());
    let mut tx = service.begin(&cx).await?;
    let Ok(row) = repo::read(&mut tx, principal, which, false).await else {
        return Ok(false);
    };
    match service.require_row(&cx, wrapt_authz::Action::Read, &row) {
        Ok(()) => Ok(true),
        Err(ThreadsError::NotFound | ThreadsError::Forbidden) => Ok(false),
        Err(e) => Err(e),
    }
}
