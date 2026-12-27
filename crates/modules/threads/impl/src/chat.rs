//! The one append-and-publish path of a thread's chat (plan D5). Events from the sandbox side
//! (ingest) and events the core originates (system notes: mode switch, resume, rotation,
//! handover, error cards, PR cards) are stored by the same function, so they share
//! `seq`, large-field handling and delivery.
//!
//! * [`append`] stores one event, and [`append_many`] a batch of them (the sandbox ingest, plan
//!   F5: a constant number of set-based statements), in the caller's transaction (the caller
//!   holds the thread row `FOR UPDATE`) and return the [`Appended`] events to publish **after**
//!   the commit with [`publish`]. `append` is `append_many` with one event. Delivery is
//!   recoverable: if the process dies between commit and publish, the stream's head
//!   reconciliation delivers the event within a couple of seconds.
//! * [`post_system`] is the public entry for other groups: it appends a `system` event
//!   (`origin = system`) in its own transaction and publishes it.

use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_threads_api::events::v1::MAX_INLINE_BYTES;
use wrapt_threads_api::{EventOrigin, ThreadsError};

use crate::repo::{self, Which};
use crate::service::{Failure, unavailable};
use crate::stream::event_json;
use crate::{SCHEMA, ThreadsDeps};

/// An event to store.
#[derive(Debug, Clone)]
pub(crate) struct NewChatEvent {
    /// Unique per event; a retry of the same event reuses it.
    pub(crate) event_id: Uuid,
    pub(crate) at: Timestamp,
    pub(crate) turn: Option<String>,
    /// The tool-use id of the subagent that produced it (TC7).
    pub(crate) parent: Option<String>,
    pub(crate) origin: EventOrigin,
    pub(crate) kind: String,
    pub(crate) data: Value,
}

/// Who typed a thread's console messages (OS5c-3 D6). Only the owner types in the console
/// (THR-FR-41, THR-FR-60), so a console line is the owner's at the time it was typed: the
/// `from_user` of the earliest completed handover that completed after it, else today's owner.
/// Worked out when events are read; nothing is stored.
pub(crate) struct ConsoleAuthors {
    owner: Uuid,
    /// Completed handovers, oldest first: when each completed and whom it took the thread from.
    handovers: Vec<(Timestamp, Uuid)>,
}

impl ConsoleAuthors {
    pub(crate) async fn load(tx: &mut Tx, thread_id: Uuid, owner: Uuid) -> Result<Self, Failure> {
        let handovers = sqlx::query_as::<_, (Timestamp, Uuid)>(
            "SELECT completed_at, from_user FROM threads.thread_handover
             WHERE thread_id = $1 AND phase = 'completed' AND completed_at IS NOT NULL
             ORDER BY completed_at, id",
        )
        .bind(thread_id)
        .fetch_all(&mut **tx)
        .await?;
        Ok(Self { owner, handovers })
    }

    /// Gives a console `message.user` without `by` the owner of its time. Every other event, and
    /// a message that names its author, is left as it is.
    pub(crate) fn fill(&self, origin: EventOrigin, kind: &str, at: Timestamp, data: &mut Value) {
        if origin != EventOrigin::Console || kind != "message.user" {
            return;
        }
        let Value::Object(map) = data else {
            return;
        };
        if map.contains_key("by") {
            return;
        }
        let by = self
            .handovers
            .iter()
            .find(|(completed, _)| *completed > at)
            .map_or(self.owner, |(_, from)| *from);
        map.insert("by".to_owned(), Value::String(by.to_string()));
    }

    /// [`Self::fill`] on an event already in its streamed form.
    pub(crate) fn fill_json(&self, event: &mut Value) {
        let (Some(origin), Some(kind), Some(at)) = (
            event["origin"].as_str().and_then(EventOrigin::parse),
            event["kind"].as_str().map(str::to_owned),
            event["at"]
                .as_str()
                .and_then(|at| at.parse::<Timestamp>().ok()),
        ) else {
            return;
        };
        self.fill(origin, &kind, at, &mut event["data"]);
    }
}

/// An event that is stored and waits for its live publication.
#[derive(Debug, Clone)]
pub(crate) struct Appended {
    pub(crate) key: String,
    pub(crate) seq: i64,
    /// The event as streamed (schema v1).
    pub(crate) json: Value,
}

/// Replaces every top-level string field over [`MAX_INLINE_BYTES`] by a `<field>_ref` blob
/// reference (`output` becomes `output_ref`, `diff` becomes `diff_ref`) and returns the blobs.
fn split_large(data: &mut Value) -> Vec<(String, Vec<u8>)> {
    let Value::Object(map) = data else {
        return Vec::new();
    };
    let large: Vec<String> = map
        .iter()
        .filter(|(_, v)| v.as_str().is_some_and(|s| s.len() > MAX_INLINE_BYTES))
        .map(|(k, _)| k.clone())
        .collect();
    let mut blobs = Vec::new();
    for field in large {
        if let Some(Value::String(text)) = map.remove(&field) {
            blobs.push((field, text.into_bytes()));
        }
    }
    blobs
}

/// Stores `event` as the next `seq` of the thread: [`append_many`] with one event, so every
/// caller shares one path. The caller holds the thread row `FOR UPDATE` and publishes the result
/// after the commit.
pub(crate) async fn append(
    tx: &mut Tx,
    thread_id: Uuid,
    number: i64,
    generation: i64,
    event: NewChatEvent,
) -> Result<Appended, Failure> {
    let mut stored = append_many(tx, thread_id, number, generation, vec![event]).await?;
    Ok(stored
        .pop()
        .ok_or_else(|| unavailable("append stored no event"))?)
}

/// Stores `events` as the next contiguous `seq`s of the thread, in order, with a constant number
/// of statements (plan F5): one reservation of the range, then one set-based insert each for the
/// blobs (only when a field is over 64 KB), the events and the receipts. Nothing runs for an empty
/// list. The caller holds the thread row `FOR UPDATE` and publishes the result after the commit;
/// the reservation stays in the caller's transaction, so a failure leaves no gap.
pub(crate) async fn append_many(
    tx: &mut Tx,
    thread_id: Uuid,
    number: i64,
    generation: i64,
    mut events: Vec<NewChatEvent>,
) -> Result<Vec<Appended>, Failure> {
    if events.is_empty() {
        return Ok(Vec::new());
    }
    let count = i64::try_from(events.len()).map_err(unavailable)?;
    let last: i64 = sqlx::query_scalar(
        "UPDATE threads.thread SET last_seq = last_seq + $2 WHERE id = $1 RETURNING last_seq",
    )
    .bind(thread_id)
    .bind(count)
    .fetch_one(&mut **tx)
    .await?;
    let first = last - count + 1;
    let mut seqs = Vec::with_capacity(events.len());
    let mut blob_ids = Vec::new();
    let mut blob_seqs = Vec::new();
    let mut blob_fields = Vec::new();
    let mut blob_content = Vec::new();
    let mut blob_bytes = Vec::new();
    let mut blob_at = Vec::new();
    for (k, event) in events.iter_mut().enumerate() {
        let seq = first + i64::try_from(k).map_err(unavailable)?;
        seqs.push(seq);
        for (field, content) in split_large(&mut event.data) {
            let id = Uuid::now_v7();
            blob_ids.push(id);
            blob_seqs.push(seq);
            blob_bytes.push(i64::try_from(content.len()).map_err(unavailable)?);
            blob_at.push(event.at);
            if let Value::Object(map) = &mut event.data {
                map.insert(format!("{field}_ref"), json!(format!("blob:{id}")));
            }
            blob_fields.push(field);
            blob_content.push(content);
        }
    }
    if !blob_ids.is_empty() {
        sqlx::query(
            "INSERT INTO threads.event_blob (id, thread_id, seq, field, content, bytes, created_at)
             SELECT u.id, $1, u.seq, u.field, u.content, u.bytes, u.created_at
             FROM unnest($2::uuid[], $3::int8[], $4::text[], $5::bytea[], $6::int8[], $7::timestamptz[])
                  AS u(id, seq, field, content, bytes, created_at)",
        )
        .bind(thread_id)
        .bind(&blob_ids)
        .bind(&blob_seqs)
        .bind(&blob_fields)
        .bind(&blob_content)
        .bind(&blob_bytes)
        .bind(&blob_at)
        .execute(&mut **tx)
        .await?;
    }
    let ats: Vec<Timestamp> = events.iter().map(|e| e.at).collect();
    let ids: Vec<Uuid> = events.iter().map(|e| e.event_id).collect();
    let turns: Vec<Option<String>> = events.iter().map(|e| e.turn.clone()).collect();
    let parents: Vec<Option<String>> = events.iter().map(|e| e.parent.clone()).collect();
    let origins: Vec<&str> = events.iter().map(|e| e.origin.as_str()).collect();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    let payloads: Vec<&Value> = events.iter().map(|e| &e.data).collect();
    sqlx::query(
        "INSERT INTO threads.event (thread_id, seq, at, generation, turn, origin, kind, actor, payload, event_id, parent)
         SELECT $1, u.seq, u.at, $2, u.turn, u.origin, u.kind, NULL, u.payload, u.event_id, u.parent
         FROM unnest($3::int8[], $4::timestamptz[], $5::text[], $6::text[], $7::text[], $8::jsonb[], $9::uuid[], $10::text[])
              AS u(seq, at, turn, origin, kind, payload, event_id, parent)",
    )
    .bind(thread_id)
    .bind(generation)
    .bind(&seqs)
    .bind(&ats)
    .bind(&turns)
    .bind(&origins)
    .bind(&kinds)
    .bind(&payloads)
    .bind(&ids)
    .bind(&parents)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO threads.event_receipt (thread_id, event_id, seq, received_at)
         SELECT $1, u.event_id, u.seq, u.at
         FROM unnest($2::uuid[], $3::int8[], $4::timestamptz[]) AS u(event_id, seq, at)
         ON CONFLICT DO NOTHING",
    )
    .bind(thread_id)
    .bind(&ids)
    .bind(&seqs)
    .bind(&ats)
    .execute(&mut **tx)
    .await?;
    let key = format!("TH-{number}");
    let mut stored = Vec::with_capacity(events.len());
    for (event, seq) in events.iter().zip(seqs) {
        let json = event_json(
            &key,
            seq,
            event.at,
            event.turn.as_deref(),
            event.parent.as_deref(),
            event.origin,
            &event.kind,
            &event.data,
        )?;
        stored.push(Appended {
            key: key.clone(),
            seq,
            json,
        });
    }
    Ok(stored)
}

/// Appends a system note (`origin = system`) in the caller's transaction.
pub(crate) async fn append_system(
    tx: &mut Tx,
    thread_id: Uuid,
    number: i64,
    generation: i64,
    at: Timestamp,
    code: &str,
    text: &str,
) -> Result<Appended, Failure> {
    append(
        tx,
        thread_id,
        number,
        generation,
        NewChatEvent {
            parent: None,
            event_id: Uuid::now_v7(),
            at,
            turn: None,
            origin: EventOrigin::System,
            kind: "system".to_owned(),
            data: json!({"code": code, "text": text}),
        },
    )
    .await
}

/// Publishes committed events to the live subscribers. Call after the commit.
pub(crate) async fn publish(deps: &ThreadsDeps, appended: &[Appended]) {
    for a in appended {
        if let Ok(seq) = u64::try_from(a.seq) {
            deps.sink.output(&deps.db, &a.key, seq, &a.json).await;
        }
    }
}

/// Appends a `system` event to thread `key`'s chat and publishes it: the one entry other
/// groups use for system cards (error, PR, containment, rotation notes).
/// `extra` members are stored beside `code` and `text`.
///
/// Returns the event's `seq`.
///
/// # Errors
/// `NotFound`, `Unavailable`.
pub async fn post_system(
    deps: &ThreadsDeps,
    key: &str,
    code: &str,
    text: &str,
    extra: Option<Map<String, Value>>,
) -> Result<u64, ThreadsError> {
    let cx = Ctx::system("threads.chat", deps.clock.clone());
    let which: Which = repo::parse_key(key).ok_or(ThreadsError::NotFound)?;
    let (code, text) = (code.to_owned(), text.to_owned());
    let at = cx.now();
    let appended = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (code, text, extra) = (code.clone(), text.clone(), extra.clone());
        Box::pin(async move {
            let row = repo::read_system(tx, which, true).await?;
            let generation: i64 =
                sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = $1")
                    .bind(row.id)
                    .fetch_optional(&mut **tx)
                    .await?
                    .unwrap_or(0);
            let mut data = json!({"code": code, "text": text});
            if let (Some(extra), Value::Object(map)) = (extra, &mut data) {
                for (k, v) in extra {
                    map.entry(k).or_insert(v);
                }
            }
            append(
                tx,
                row.id,
                row.number,
                generation,
                NewChatEvent {
                    parent: None,
                    event_id: Uuid::now_v7(),
                    at,
                    turn: None,
                    origin: EventOrigin::System,
                    kind: "system".to_owned(),
                    data,
                },
            )
            .await
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    publish(deps, std::slice::from_ref(&appended)).await;
    u64::try_from(appended.seq).map_err(unavailable)
}
