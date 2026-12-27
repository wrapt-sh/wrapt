//! Bounded outbox lookups for the audit viewer (PH1 D4). Outbox SQL runs only as `harness_events`;
//! audit links are resolved in a separate, batched audit-role transaction.

use serde_json::Value;
use sqlx::{AssertSqlSafe, FromRow};
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, Tx};

use crate::{AclSnapshot, EventsError, SCHEMA, audit_read};

/// A stored event before HTTP content authorization. Never send its payload without an ACL check.
#[derive(Debug, Clone, FromRow)]
pub struct AuditEvent {
    /// Event id.
    pub id: Uuid,
    /// Registered event type.
    pub event_type: String,
    /// Owning module used in the content visibility predicate.
    pub module: String,
    /// Stored payload version.
    pub schema_version: i16,
    /// Event time.
    pub occurred_at: Timestamp,
    /// Actor as stored.
    pub actor: Value,
    /// Subject reference.
    pub subject_ref: String,
    /// Subject id for resource-limited grants.
    pub subject_id: Uuid,
    /// Subject version after the event.
    pub subject_version: Option<i64>,
    /// Content; subject to authorization by the caller.
    pub payload: Value,
    /// Content routing facets; subject to the same check as the payload.
    pub facets: Option<Value>,
    /// Stored ACL snapshot, not the subject's current ACL.
    #[sqlx(json)]
    pub acl: AclSnapshot,
    /// Parent event or command id.
    pub causation_id: Option<Uuid>,
    /// Request correlation.
    pub correlation_id: Uuid,
}

/// Content-free event metadata for navigation through a causation chain.
#[derive(Debug, Clone, FromRow)]
pub struct EventSummary {
    /// Event id.
    pub id: Uuid,
    /// Registered type.
    pub event_type: String,
    /// Time of the event.
    pub occurred_at: Timestamp,
    /// Subject reference.
    pub subject_ref: String,
    /// Stored actor.
    pub actor: Value,
    /// Domain-write audit row, if the consumer has recorded one.
    #[sqlx(skip)]
    pub audit_entry_id: Option<Uuid>,
}

/// The retained event, its ancestors (root first) and its immediate effects (feed order).
#[derive(Debug, Clone)]
pub struct EventChain {
    /// `None` means the event has expired from the outbox.
    pub event: Option<AuditEvent>,
    /// At most 25 ancestors, with cycle protection.
    pub causes: Vec<EventSummary>,
    /// At most 50 immediate effects.
    pub effects: Vec<EventSummary>,
}

/// Reads a retained event and its bounded chain, resolving audit links in a separate role.
///
/// # Errors
/// A database failure or invalid stored ACL JSON.
pub async fn chain(db: &Db, cx: &Ctx, id: Uuid) -> Result<EventChain, EventsError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let event: Option<AuditEvent> = sqlx::query_as(AssertSqlSafe(
        "SELECT id, type AS event_type, module, schema_version, occurred_at, actor, subject_ref, \
         subject_id, subject_version, payload, facets, acl, causation_id, correlation_id \
         FROM events.outbox WHERE id = $1 ORDER BY occurred_at DESC LIMIT 1",
    ))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if event.is_none() {
        tx.commit().await?;
        return Ok(EventChain {
            event,
            causes: Vec::new(),
            effects: Vec::new(),
        });
    }
    let mut causes: Vec<EventSummary> = sqlx::query_as(AssertSqlSafe(
        "WITH RECURSIVE ancestors AS ( \
           SELECT o.*, 1 AS depth, ARRAY[$1, o.id] AS path FROM events.outbox o \
           WHERE o.id = (SELECT causation_id FROM events.outbox WHERE id = $1 ORDER BY occurred_at DESC LIMIT 1) AND o.id <> $1 \
           UNION ALL \
           SELECT o.*, a.depth + 1, a.path || o.id FROM events.outbox o \
           JOIN ancestors a ON o.id = a.causation_id WHERE a.depth < 25 AND NOT o.id = ANY(a.path) \
         ) SELECT id, type AS event_type, occurred_at, subject_ref, actor FROM ancestors ORDER BY depth DESC LIMIT 25"
    )).bind(id).fetch_all(&mut *tx).await?;
    let mut effects: Vec<EventSummary> = sqlx::query_as(AssertSqlSafe(
        "SELECT id, type AS event_type, occurred_at, subject_ref, actor FROM events.outbox \
         WHERE causation_id = $1 ORDER BY feed_seq ASC NULLS LAST, occurred_at, id LIMIT 50",
    ))
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let ids: Vec<_> = causes.iter().chain(&effects).map(|row| row.id).collect();
    let links = audit_read::event_entries(db, cx, &ids).await?;
    for summary in causes.iter_mut().chain(&mut effects) {
        summary.audit_entry_id = links.get(&summary.id).copied();
    }
    Ok(EventChain {
        event,
        causes,
        effects,
    })
}
