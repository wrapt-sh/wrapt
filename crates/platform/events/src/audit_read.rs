//! Content-free audit reads (PH1 D2, D5). Authorization belongs to the calling admin route.
//! Every query uses the append-only audit role, including batched event-to-audit links.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{FromRow, Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::actor::ActorKind;
use wrapt_core::{Ctx, ErrorCode, HasErrorCode, Timestamp};
use wrapt_db::{Db, Tx};

use crate::{AUDIT_SCHEMA, AuditCategory, AuditOutcome, EventsError};

/// An exact action, or a literal prefix (SQL wildcard characters have no special meaning).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionFilter {
    /// Match this action only.
    Exact(String),
    /// Match actions beginning with this text.
    Prefix(String),
}

/// Normalised audit predicates, shared by listing and exporting.
#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    /// Empty means every category.
    pub categories: Vec<AuditCategory>,
    /// Includes agents acting for this user.
    pub actor_user_id: Option<Uuid>,
    /// Narrows the stored actor's type.
    pub actor_type: Option<ActorKind>,
    /// One thread or loop run.
    pub agent_ref: Option<String>,
    /// The exact subject reference.
    pub subject_ref: Option<String>,
    /// An exact action or prefix.
    pub action: Option<ActionFilter>,
    /// The action's outcome.
    pub outcome: Option<AuditOutcome>,
    /// Inclusive lower time bound.
    pub from: Option<Timestamp>,
    /// Exclusive upper time bound.
    pub to: Option<Timestamp>,
}

/// A content-free audit row; client addresses are deliberately absent.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct AuditRecord {
    /// Audit row id.
    pub id: Uuid,
    /// Time of the audited action.
    pub occurred_at: Timestamp,
    /// Security, domain write, sensitive read or agent call.
    pub category: String,
    /// Action name.
    pub action: String,
    /// Success, denied or failed.
    pub outcome: String,
    /// Actor JSON as stored.
    pub actor: Value,
    /// Accountable user, including the user an agent acts for.
    pub actor_user_id: Option<Uuid>,
    /// Thread or loop run reference.
    pub agent_ref: Option<String>,
    /// Subject reference.
    pub subject_ref: Option<String>,
    /// Subject id.
    pub subject_id: Option<Uuid>,
    /// Request id, stored as text by the audit writer and exposed as a UUID.
    pub request_id: Option<Uuid>,
    /// Correlation across one action's work.
    pub correlation_id: Option<Uuid>,
    /// Domain event, if any.
    pub event_id: Option<Uuid>,
    /// Content-free details, checked at write time.
    pub details: Value,
}

/// Detail-only personal metadata, never read by the list or export queries.
#[derive(Debug, Clone, FromRow)]
pub struct AuditDetail {
    /// Ordinary audit metadata.
    #[sqlx(flatten)]
    pub entry: AuditRecord,
    /// Client address, when retained.
    pub ip: Option<String>,
    /// Client user agent, when retained.
    pub user_agent: Option<String>,
}

/// The descending `(occurred_at, id)` continuation point.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct AuditCursor {
    /// Last returned time.
    pub occurred_at: Timestamp,
    /// Tie-breaker for equal timestamps.
    pub id: Uuid,
}

impl From<&AuditRecord> for AuditCursor {
    fn from(row: &AuditRecord) -> Self {
        Self {
            occurred_at: row.occurred_at,
            id: row.id,
        }
    }
}

/// Export failures preserve database codes and distinguish an incomplete export.
#[derive(Debug, thiserror::Error)]
pub enum AuditReadError {
    /// A query or database failure.
    #[error(transparent)]
    Events(#[from] EventsError),
    /// More than the permitted number of rows matched; no file may be returned.
    #[error("more than {limit} audit entries match; narrow the filters")]
    TooManyRows {
        /// Maximum rows allowed in the file.
        limit: u32,
    },
}

impl HasErrorCode for AuditReadError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Events(error) => error.error_code(),
            Self::TooManyRows { .. } => ErrorCode::ValidationFailed,
        }
    }
}

const COLUMNS: &str = "id, occurred_at, category, action, outcome, actor, actor_user_id, \
    agent_ref, subject_ref, subject_id, request_id::uuid AS request_id, correlation_id, event_id, details";

fn predicates(sql: &mut QueryBuilder<Postgres>, query: &AuditQuery, after: Option<AuditCursor>) {
    sql.push(" WHERE true");
    if !query.categories.is_empty() {
        sql.push(" AND category = ANY(")
            .push_bind(
                query
                    .categories
                    .iter()
                    .map(|c| c.as_str())
                    .collect::<Vec<_>>(),
            )
            .push(")");
    }
    if let Some(id) = query.actor_user_id {
        sql.push(" AND actor_user_id = ").push_bind(id);
    }
    if let Some(kind) = query.actor_type {
        sql.push(" AND actor->>'type' = ").push_bind(kind.as_str());
    }
    if let Some(reference) = &query.agent_ref {
        sql.push(" AND agent_ref = ").push_bind(reference);
    }
    if let Some(reference) = &query.subject_ref {
        sql.push(" AND subject_ref = ").push_bind(reference);
    }
    if let Some(action) = &query.action {
        match action {
            ActionFilter::Exact(text) => {
                sql.push(" AND action = ").push_bind(text);
            }
            ActionFilter::Prefix(text) => {
                sql.push(" AND starts_with(action, ")
                    .push_bind(text)
                    .push(")");
            }
        }
    }
    if let Some(outcome) = query.outcome {
        sql.push(" AND outcome = ").push_bind(outcome.as_str());
    }
    if let Some(from) = query.from {
        sql.push(" AND occurred_at >= ").push_bind(from);
    }
    if let Some(to) = query.to {
        sql.push(" AND occurred_at < ").push_bind(to);
    }
    if let Some(after) = after {
        sql.push(" AND (occurred_at, id) < (")
            .push_bind(after.occurred_at)
            .push(", ")
            .push_bind(after.id)
            .push(")");
    }
}

async fn read(
    db: &Db,
    cx: &Ctx,
    query: &AuditQuery,
    after: Option<AuditCursor>,
    limit: i64,
) -> Result<Vec<AuditRecord>, EventsError> {
    let mut tx = Tx::begin(db, AUDIT_SCHEMA, cx).await?;
    let mut sql = QueryBuilder::<Postgres>::new("SELECT * FROM ((");
    sql.push("SELECT ").push(COLUMNS).push(" FROM audit.entry");
    predicates(&mut sql, query, after);
    sql.push(" ORDER BY occurred_at DESC, id DESC LIMIT ")
        .push_bind(limit)
        .push(")");
    if query.categories.is_empty() || query.categories.contains(&AuditCategory::AgentCall) {
        sql.push(" UNION ALL (SELECT ")
            .push(COLUMNS)
            .push(" FROM audit.agent_call");
        predicates(&mut sql, query, after);
        sql.push(" ORDER BY occurred_at DESC, id DESC LIMIT ")
            .push_bind(limit)
            .push(")");
    }
    sql.push(") AS matching ORDER BY occurred_at DESC, id DESC LIMIT ")
        .push_bind(limit);
    let rows = sql.build_query_as().fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows)
}

/// Reads both audit tables in descending keyset order, at most `limit` rows.
///
/// # Errors
/// A database failure.
pub async fn list(
    db: &Db,
    cx: &Ctx,
    query: &AuditQuery,
    after: Option<AuditCursor>,
    limit: u32,
) -> Result<Vec<AuditRecord>, EventsError> {
    read(db, cx, query, after, i64::from(limit)).await
}

/// Fetches at most `cap + 1` rows in **one statement**, then rejects an oversized export.
/// The caller must write exactly these rows and audit their number, without another read.
///
/// # Errors
/// A database failure or [`AuditReadError::TooManyRows`].
pub async fn export_rows(
    db: &Db,
    cx: &Ctx,
    query: &AuditQuery,
    cap: u32,
) -> Result<Vec<AuditRecord>, AuditReadError> {
    let rows = read(db, cx, query, None, i64::from(cap) + 1).await?;
    if rows.len() > cap as usize {
        return Err(AuditReadError::TooManyRows { limit: cap });
    }
    Ok(rows)
}

/// Finds a row in either table, including retained personal metadata.
///
/// # Errors
/// A database failure.
pub async fn get(db: &Db, cx: &Ctx, id: Uuid) -> Result<Option<AuditDetail>, EventsError> {
    let mut tx = Tx::begin(db, AUDIT_SCHEMA, cx).await?;
    let mut sql = QueryBuilder::<Postgres>::new("SELECT ");
    sql.push(COLUMNS)
        .push(", host(ip) AS ip, user_agent FROM audit.entry WHERE id = ")
        .push_bind(id)
        .push(" UNION ALL SELECT ")
        .push(COLUMNS)
        .push(", host(ip) AS ip, user_agent FROM audit.agent_call WHERE id = ")
        .push_bind(id)
        .push(" ORDER BY occurred_at DESC LIMIT 1");
    let row = sql.build_query_as().fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    Ok(row)
}

/// The other audit rows of the same request, newest first.
///
/// # Errors
/// A database failure.
pub async fn related(
    db: &Db,
    cx: &Ctx,
    correlation_id: Uuid,
    exclude: Uuid,
    limit: u32,
) -> Result<Vec<AuditRecord>, EventsError> {
    let mut tx = Tx::begin(db, AUDIT_SCHEMA, cx).await?;
    let mut sql = QueryBuilder::<Postgres>::new("SELECT ");
    sql.push(COLUMNS)
        .push(" FROM audit.entry WHERE correlation_id = ")
        .push_bind(correlation_id)
        .push(" AND id <> ")
        .push_bind(exclude)
        .push(" UNION ALL SELECT ")
        .push(COLUMNS)
        .push(" FROM audit.agent_call WHERE correlation_id = ")
        .push_bind(correlation_id)
        .push(" AND id <> ")
        .push_bind(exclude)
        .push(" ORDER BY occurred_at DESC, id DESC LIMIT ")
        .push_bind(i64::from(limit));
    let rows = sql.build_query_as().fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows)
}

/// Resolves domain-write audit links in one audit-role query for the whole chain.
///
/// # Errors
/// A database failure.
pub async fn event_entries(
    db: &Db,
    cx: &Ctx,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Uuid>, EventsError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut tx = Tx::begin(db, AUDIT_SCHEMA, cx).await?;
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(sqlx::AssertSqlSafe(
        "SELECT DISTINCT ON (event_id) event_id, id FROM audit.entry \
         WHERE category = 'domain_write' AND event_id = ANY($1) ORDER BY event_id, occurred_at DESC, id DESC"
    )).bind(ids).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows.into_iter().collect())
}
