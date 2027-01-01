//! Consumer and dead-letter operations for the admin service. Callers authorize requests;
//! error strings must be content-gated against the accompanying event snapshot.

use crate::{
    AclSnapshot, AuditCategory, AuditDraft, AuditOutcome, Events, EventsError, SCHEMA, audit,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{AssertSqlSafe, FromRow};
use std::collections::BTreeMap;
use uuid::Uuid;
use wrapt_core::{Ctx, ErrorCode, HasErrorCode, Timestamp};
use wrapt_db::{Db, Tx};

/// A failure of an administrative operation. Messages never carry event content.
#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    /// An infrastructure or event delivery failure.
    #[error(transparent)]
    Events(#[from] EventsError),
    /// A missing consumer or dead letter.
    #[error("consumer or dead letter not found")]
    NotFound,
    /// A resolved dead letter or an expired event cannot be retried.
    #[error("the dead letter is resolved or its event has expired")]
    Conflict,
    /// Reset cursors stay within the retained feed's bounds.
    #[error("to_feed_seq must be between zero and the feed head")]
    InvalidReset,
}
impl HasErrorCode for AdminError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Events(e) => e.error_code(),
            Self::NotFound => ErrorCode::NotFound,
            Self::Conflict => ErrorCode::Conflict,
            Self::InvalidReset => ErrorCode::ValidationFailed,
        }
    }
}
impl From<sqlx::Error> for AdminError {
    fn from(e: sqlx::Error) -> Self {
        Self::Events(e.into())
    }
}
impl From<wrapt_db::DbError> for AdminError {
    fn from(e: wrapt_db::DbError) -> Self {
        Self::Events(e.into())
    }
}

/// The ACL and module of the event whose error may quote content.
#[derive(Debug, Clone, FromRow)]
pub struct ErrorEvent {
    /// Subject id, including resource-limited grants.
    pub subject_id: Uuid,
    /// Owning module.
    pub module: String,
    /// Immutable ACL snapshot.
    #[sqlx(json)]
    pub acl: AclSnapshot,
}
/// Operational consumer metadata, before HTTP error visibility is applied.
#[derive(Debug, Clone)]
pub struct ConsumerStatus {
    /// Registered or historical consumer name.
    pub name: String,
    /// Whether the running binary registers it.
    pub registered: bool,
    /// Active, blocked or not_started.
    pub state: String,
    /// Stable failure reason.
    pub blocked_reason: Option<String>,
    /// Sensitive error text from a blocked consumer; authorize against error_event.
    pub last_error: Option<String>,
    /// Cursor, absent before the first run.
    pub last_feed_seq: Option<i64>,
    /// Current feed head.
    pub head_feed_seq: i64,
    /// Non-negative distance from the cursor to the head.
    pub lag: i64,
    /// Unresolved dead letters.
    pub open_dead_letters: i64,
    /// Last cursor update.
    pub updated_at: Option<Timestamp>,
    /// Snapshot of the blocked event, absent after retention.
    pub error_event: Option<ErrorEvent>,
}
/// Which dead letters to return.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeadLetterState {
    /// Unresolved only.
    #[default]
    Open,
    /// Resolved only.
    Resolved,
    /// Both states.
    All,
}
/// Optional consumer and resolution filters.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeadLetterFilter {
    /// One consumer, or all consumers.
    pub consumer: Option<String>,
    /// Resolution state.
    pub state: DeadLetterState,
}
/// Stable newest-first continuation position.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DeadLetterCursor {
    /// Park time.
    pub parked_at: Timestamp,
    /// Tie-breaker.
    pub id: Uuid,
}
/// A parked delivery before its error text has been authorized.
#[derive(Debug, Clone, FromRow)]
pub struct DeadLetter {
    /// Dead-letter id.
    pub id: Uuid,
    /// Consumer name.
    pub consumer: String,
    /// Event id (survives retention).
    pub event_id: Uuid,
    /// Event type, absent after retention.
    pub event_type: Option<String>,
    /// Subject reference, absent after retention.
    pub subject_ref: Option<String>,
    /// Original feed position.
    pub feed_seq: i64,
    /// Stable failure reason.
    pub reason: String,
    /// Sensitive error; authorize against error_event before returning it.
    pub error: String,
    /// Attempts during the last delivery.
    pub attempts: i64,
    /// First parking time.
    pub parked_at: Timestamp,
    /// Resolution time.
    pub resolved_at: Option<Timestamp>,
    /// Snapshot used for content authorization.
    #[sqlx(skip)]
    pub error_event: Option<ErrorEvent>,
}
impl DeadLetter {
    /// Continuation immediately after this row.
    #[must_use]
    pub fn cursor(&self) -> DeadLetterCursor {
        DeadLetterCursor {
            parked_at: self.parked_at,
            id: self.id,
        }
    }
}

/// All registered consumers plus historical rows, sorted by name.
/// Only blocked consumers carry errors tied to the event after their cursor.
/// # Errors
/// A database failure or malformed stored snapshot.
pub async fn consumer_statuses(
    events: &Events,
    db: &Db,
    cx: &Ctx,
) -> Result<Vec<ConsumerStatus>, AdminError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    #[derive(FromRow)]
    struct Raw {
        name: String,
        state: String,
        blocked_reason: Option<String>,
        last_error: Option<String>,
        last_feed_seq: i64,
        updated_at: Timestamp,
    }
    let head: i64 = sqlx::query_scalar("SELECT coalesce(max(feed_seq),0) FROM events.outbox")
        .fetch_one(&mut *tx)
        .await?;
    let rows: Vec<Raw> = sqlx::query_as(
        "SELECT name,state,blocked_reason,last_error,last_feed_seq,updated_at FROM events.consumer",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut result: BTreeMap<String, ConsumerStatus> = events
        .consumer_names()
        .into_iter()
        .map(|name| {
            (
                name.into(),
                ConsumerStatus {
                    name: name.into(),
                    registered: true,
                    state: "not_started".into(),
                    blocked_reason: None,
                    last_error: None,
                    last_feed_seq: None,
                    head_feed_seq: head,
                    lag: head,
                    open_dead_letters: 0,
                    updated_at: None,
                    error_event: None,
                },
            )
        })
        .collect();
    for r in rows {
        let last_error = r.last_error.filter(|_| r.state == "blocked");
        let error_event = if last_error.is_some() {
            sqlx::query_as::<_, ErrorEvent>(
                "SELECT subject_id,module,acl FROM events.outbox WHERE feed_seq = $1 + 1 LIMIT 1",
            )
            .bind(r.last_feed_seq)
            .fetch_optional(&mut *tx)
            .await?
        } else {
            None
        };
        let registered = result.contains_key(&r.name);
        result.insert(
            r.name.clone(),
            ConsumerStatus {
                name: r.name,
                registered,
                state: r.state,
                blocked_reason: r.blocked_reason,
                last_error,
                last_feed_seq: Some(r.last_feed_seq),
                head_feed_seq: head,
                lag: head.saturating_sub(r.last_feed_seq).max(0),
                open_dead_letters: 0,
                updated_at: Some(r.updated_at),
                error_event,
            },
        );
    }
    let counts:Vec<(String,i64)>=sqlx::query_as("SELECT consumer,count(*) FROM events.dead_letter WHERE resolved_at IS NULL GROUP BY consumer").fetch_all(&mut *tx).await?;
    for (name, count) in counts {
        if let Some(r) = result.get_mut(&name) {
            r.open_dead_letters = count;
        }
    }
    tx.commit().await?;
    Ok(result.into_values().collect())
}

const LETTER_COLUMNS: &str = "SELECT d.id,d.consumer,d.event_id,o.type AS event_type,o.subject_ref,d.feed_seq,d.reason,d.error,d.attempts,d.parked_at,d.resolved_at FROM events.dead_letter d LEFT JOIN LATERAL (SELECT type,subject_ref FROM events.outbox WHERE id=d.event_id ORDER BY occurred_at DESC LIMIT 1) o ON true ";
async fn snapshot(tx: &mut Tx, id: Uuid) -> Result<Option<ErrorEvent>, AdminError> {
    Ok(sqlx::query_as("SELECT subject_id,module,acl FROM events.outbox WHERE id=$1 ORDER BY occurred_at DESC LIMIT 1").bind(id).fetch_optional(&mut **tx).await?)
}
/// Dead letters in stable newest-first order, allowing one lookahead row for a 200-row page.
/// # Errors
/// A database failure or malformed snapshot.
pub async fn dead_letters(
    db: &Db,
    cx: &Ctx,
    filter: &DeadLetterFilter,
    after: Option<DeadLetterCursor>,
    limit: u32,
) -> Result<Vec<DeadLetter>, AdminError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let resolved = match filter.state {
        DeadLetterState::All => None,
        DeadLetterState::Open => Some(false),
        DeadLetterState::Resolved => Some(true),
    };
    let mut rows:Vec<DeadLetter>=sqlx::query_as(AssertSqlSafe(format!("{LETTER_COLUMNS} WHERE ($1::text IS NULL OR d.consumer=$1) AND ($2::bool IS NULL OR (d.resolved_at IS NOT NULL)=$2) AND ($3::timestamptz IS NULL OR (d.parked_at,d.id)<($3,$4)) ORDER BY d.parked_at DESC,d.id DESC LIMIT $5")))
        .bind(&filter.consumer).bind(resolved).bind(after.map(|c|c.parked_at)).bind(after.map(|c|c.id)).bind(i64::from(limit.clamp(1,201))).fetch_all(&mut *tx).await?;
    for row in &mut rows {
        row.error_event = snapshot(&mut tx, row.event_id).await?;
    }
    tx.commit().await?;
    Ok(rows)
}
/// One dead letter, even after its event has expired.
/// # Errors
/// Not found, or a database failure.
pub async fn dead_letter(db: &Db, cx: &Ctx, id: Uuid) -> Result<DeadLetter, AdminError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let mut row: DeadLetter =
        sqlx::query_as(AssertSqlSafe(format!("{LETTER_COLUMNS} WHERE d.id=$1")))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AdminError::NotFound)?;
    row.error_event = snapshot(&mut tx, row.event_id).await?;
    tx.commit().await?;
    Ok(row)
}
/// Clears a blocked cursor; returns whether anything changed.
/// # Errors
/// A database failure.
pub async fn unblock_in(tx: &mut Tx, name: &str) -> Result<bool, EventsError> {
    // A reported gap (its audit entry exists) no longer keeps the consumer blocked once an admin
    // unblocks it; an unreported one stays for the consumer's next step to report (D8).
    sqlx::query("DELETE FROM events.consumer_gap WHERE consumer=$1 AND reported_at IS NOT NULL")
        .bind(name)
        .execute(&mut **tx)
        .await?;
    let changed = sqlx::query("UPDATE events.consumer SET state='active',blocked_reason=NULL,last_error=NULL,updated_at=now() WHERE name=$1 AND (state <> 'active' OR blocked_reason IS NOT NULL OR last_error IS NOT NULL)").bind(name).execute(&mut **tx).await?.rows_affected()>0;
    if changed {
        wake_consumer(tx, name).await?;
    }
    Ok(changed)
}
/// Addresses the running consumer `name` through `events_wake`, inside the caller's transaction:
/// delivered only on commit. A rare admin write, not a domain transaction.
async fn wake_consumer(tx: &mut Tx, name: &str) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_notify($1, $2)")
        .bind(crate::WAKE_CHANNEL)
        .bind(crate::wake::consumers_payload(&[name]))
        .execute(&mut **tx)
        .await?;
    Ok(())
}
/// Resets a cursor in the caller's transaction and returns its old position on change.
/// Moving the cursor clears its old error, preserving the state and blocked reason;
/// a blocked consumer still needs an explicit unblock.
/// The service validates registration before calling this function.
/// # Errors
/// Invalid bounds or a database failure.
pub async fn reset_cursor_in(
    tx: &mut Tx,
    name: &str,
    to_feed_seq: i64,
) -> Result<Option<i64>, AdminError> {
    let head: i64 = sqlx::query_scalar("SELECT coalesce(max(feed_seq),0) FROM events.outbox")
        .fetch_one(&mut **tx)
        .await?;
    if !(0..=head).contains(&to_feed_seq) {
        return Err(AdminError::InvalidReset);
    }
    let inserted =
        sqlx::query("INSERT INTO events.consumer(name) VALUES($1) ON CONFLICT DO NOTHING")
            .bind(name)
            .execute(&mut **tx)
            .await?
            .rows_affected()
            > 0;
    let old: i64 =
        sqlx::query_scalar("SELECT last_feed_seq FROM events.consumer WHERE name=$1 FOR UPDATE")
            .bind(name)
            .fetch_one(&mut **tx)
            .await?;
    if old == to_feed_seq && !inserted {
        return Ok(None);
    }
    sqlx::query("UPDATE events.consumer SET last_feed_seq=$2,last_error=NULL,updated_at=now() WHERE name=$1")
        .bind(name)
        .bind(to_feed_seq)
        .execute(&mut **tx)
        .await?;
    wake_consumer(tx, name).await?;
    Ok(Some(old))
}
/// Resolves a dead letter without invoking its handler. Returns the locked metadata.
/// # Errors
/// Not found, already resolved, an expired event, or a database failure.
pub async fn skip_dead_letter_in(tx: &mut Tx, id: Uuid) -> Result<DeadLetter, AdminError> {
    let row: Option<(Option<Timestamp>,)> =
        sqlx::query_as("SELECT resolved_at FROM events.dead_letter WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
    match row {
        None => return Err(AdminError::NotFound),
        Some((Some(_),)) => return Err(AdminError::Conflict),
        _ => {}
    }
    let mut row: DeadLetter =
        sqlx::query_as(AssertSqlSafe(format!("{LETTER_COLUMNS} WHERE d.id=$1")))
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    row.error_event = snapshot(tx, row.event_id).await?;
    if row.error_event.is_none() {
        return Err(AdminError::Conflict);
    }
    row.resolved_at = Some(
        sqlx::query_scalar(
            "UPDATE events.dead_letter SET resolved_at=now() WHERE id=$1 RETURNING resolved_at",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await?,
    );
    Ok(row)
}
/// Outcome of retrying one parked delivery.
#[derive(Debug)]
pub struct DeadLetterOutcome {
    /// Whether the handler accepted the event.
    pub resolved: bool,
    /// Updated parked-delivery metadata.
    pub dead_letter: DeadLetter,
}
/// Retries one parked event after committing the request audit row.
/// # Errors
/// Not found, conflict, or an audit/database failure. No handler runs before the request commits.
pub async fn retry_dead_letter(
    events: &Events,
    db: &Db,
    cx: &Ctx,
    id: Uuid,
) -> Result<DeadLetterOutcome, AdminError> {
    let row = dead_letter(db, cx, id).await?;
    let spec = events
        .consumer_spec(&row.consumer)
        .ok_or(AdminError::NotFound)?;
    request_retry(db, cx, &row).await?;
    let never = std::pin::pin!(std::future::pending::<()>());
    let resolved = crate::consumers::retry_one(events, spec, db, cx, id, never, None, true)
        .await?
        .ok_or(AdminError::Conflict)?;
    Ok(DeadLetterOutcome {
        resolved,
        dead_letter: dead_letter(db, cx, id).await?,
    })
}
/// Writes into the audit trail that the caller wants `row` tried again.
/// # Errors
/// Conflict when it is settled or its event is gone, or a database failure.
pub async fn request_retry(db: &Db, cx: &Ctx, row: &DeadLetter) -> Result<(), AdminError> {
    if row.resolved_at.is_some() || row.error_event.is_none() {
        return Err(AdminError::Conflict);
    }
    audit_alone(
        db,
        cx,
        "events.dead_letter.retry_requested",
        json!({"consumer":row.consumer,"dead_letter_id":row.id,"event_id":row.event_id}),
    )
    .await
}
/// Writes into the audit trail what came of a retry whose handler runs in another program.
/// # Errors
/// A database failure.
pub async fn record_retry(
    db: &Db,
    cx: &Ctx,
    row: &DeadLetter,
    resolved: bool,
) -> Result<(), AdminError> {
    audit_alone(
        db,
        cx,
        "events.dead_letter.retried",
        json!({"consumer":row.consumer,"dead_letter_id":row.id,"event_id":row.event_id,"resolved":resolved}),
    )
    .await
}
async fn audit_alone(
    db: &Db,
    cx: &Ctx,
    action: &str,
    details: serde_json::Value,
) -> Result<(), AdminError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    audit::record(&mut tx, security(cx, action, details)).await?;
    tx.commit().await?;
    Ok(())
}
/// Replays open dead letters, committing the request first and auditing each result atomically.
/// # Errors
/// Unknown consumer or an audit/database failure.
pub async fn replay_parked(
    events: &Events,
    db: &Db,
    cx: &Ctx,
    name: &str,
) -> Result<crate::consumers::ReplayOutcome, AdminError> {
    let spec = events.consumer_spec(name).ok_or(AdminError::NotFound)?;
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let rows:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM events.dead_letter WHERE consumer=$1 AND resolved_at IS NULL ORDER BY feed_seq").bind(name).fetch_all(&mut *tx).await?;
    audit::record(
        &mut tx,
        security(
            cx,
            "events.consumer.replay_requested",
            json!({"consumer":name,"open":rows.len()}),
        ),
    )
    .await?;
    tx.commit().await?;
    let mut outcome = crate::consumers::ReplayOutcome::default();
    for id in rows {
        let never = std::pin::pin!(std::future::pending::<()>());
        match crate::consumers::retry_one(events, spec, db, cx, id, never, None, true).await? {
            Some(true) => {
                outcome.replayed += 1;
                outcome.resolved += 1;
            }
            Some(false) => {
                outcome.replayed += 1;
            }
            None => {}
        }
    }
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.dead_letter WHERE consumer=$1 AND resolved_at IS NULL",
    )
    .bind(name)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    outcome.still_parked = u32::try_from(open).unwrap_or(u32::MAX);
    Ok(outcome)
}
fn security(cx: &Ctx, action: &str, details: serde_json::Value) -> AuditDraft {
    let mut draft =
        AuditDraft::new(AuditCategory::Security, action, AuditOutcome::Success).details(details);
    draft.request_id = Some(cx.request_id());
    draft
}
