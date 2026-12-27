//! Stored rows and the small helpers every part of the service shares.

use serde_json::Value;
use sqlx::AssertSqlSafe;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_privacy_api::{
    EraseMode, Request, RequestSource, RequestStatus, RequestType, SubjectIdentifiers, SubjectKind,
    TaskStatus, TaskView,
};

use crate::error::{AdminResult, PrivacyAdminError};
use crate::service::Privacy;

/// The columns of a request joined with its subject's kind.
pub(crate) const REQUEST_SELECT: &str = "SELECT r.id, r.type AS request_type, r.erase_mode, \
    r.subject_id, s.kind AS subject_kind, r.source, r.status, r.received_at, r.due_at, r.notes, \
    r.outcome, r.created_by, r.verified_by, r.verified_at, r.ledger_written_at, r.completed_at, \
    r.closed_by, r.closed_at, r.alerted_at, r.escalated_at, r.export_key, r.export_expires_at, \
    r.reapply_of, r.created_at, r.updated_at \
    FROM privacy.request r JOIN privacy.subject s ON s.id = r.subject_id";

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct RequestRow {
    pub id: Uuid,
    pub request_type: String,
    pub erase_mode: Option<String>,
    pub subject_id: Uuid,
    pub subject_kind: String,
    pub source: String,
    pub status: String,
    pub received_at: Timestamp,
    pub due_at: Timestamp,
    pub notes: Option<String>,
    pub outcome: Option<String>,
    pub created_by: Uuid,
    pub verified_by: Option<Uuid>,
    pub verified_at: Option<Timestamp>,
    pub ledger_written_at: Option<Timestamp>,
    pub completed_at: Option<Timestamp>,
    pub closed_by: Option<Uuid>,
    pub closed_at: Option<Timestamp>,
    pub alerted_at: Option<Timestamp>,
    pub escalated_at: Option<Timestamp>,
    pub export_key: Option<String>,
    pub export_expires_at: Option<Timestamp>,
    pub reapply_of: Option<Uuid>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl RequestRow {
    pub(crate) fn request_type(&self) -> AdminResult<RequestType> {
        RequestType::parse(&self.request_type).ok_or(PrivacyAdminError::Internal)
    }

    pub(crate) fn status(&self) -> AdminResult<RequestStatus> {
        RequestStatus::parse(&self.status).ok_or(PrivacyAdminError::Internal)
    }

    pub(crate) fn mode(&self) -> AdminResult<Option<EraseMode>> {
        match &self.erase_mode {
            None => Ok(None),
            Some(m) => EraseMode::parse(m)
                .map(Some)
                .ok_or(PrivacyAdminError::Internal),
        }
    }

    pub(crate) fn into_dto(self) -> AdminResult<Request> {
        Ok(Request {
            id: self.id,
            request_type: self.request_type()?,
            erase_mode: self.mode()?,
            subject_id: self.subject_id,
            subject_kind: SubjectKind::parse(&self.subject_kind)
                .ok_or(PrivacyAdminError::Internal)?,
            source: RequestSource::parse(&self.source).ok_or(PrivacyAdminError::Internal)?,
            status: self.status()?,
            received_at: self.received_at,
            due_at: self.due_at,
            notes: self.notes,
            outcome: self.outcome,
            created_by: self.created_by,
            verified_by: self.verified_by,
            verified_at: self.verified_at,
            ledger_written_at: self.ledger_written_at,
            completed_at: self.completed_at,
            closed_by: self.closed_by,
            closed_at: self.closed_at,
            alerted_at: self.alerted_at,
            escalated_at: self.escalated_at,
            export_expires_at: self.export_expires_at,
            reapply_of: self.reapply_of,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct TaskRow {
    pub module: String,
    pub phase: i32,
    pub status: String,
    pub attempts: i32,
    pub report: Value,
    pub error: Option<String>,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
}

pub(crate) const TASK_SELECT: &str = "SELECT module, phase, status, attempts, report, error, \
    started_at, finished_at FROM privacy.request_task";

impl TaskRow {
    pub(crate) fn status(&self) -> AdminResult<TaskStatus> {
        TaskStatus::parse(&self.status).ok_or(PrivacyAdminError::Internal)
    }

    /// The retry generation recorded in the report (0 until the first retry).
    pub(crate) fn generation(&self) -> u64 {
        self.report.get("gen").and_then(Value::as_u64).unwrap_or(0)
    }

    pub(crate) fn into_view(self) -> AdminResult<TaskView> {
        Ok(TaskView {
            status: self.status()?,
            module: self.module,
            phase: self.phase,
            attempts: self.attempts,
            report: self.report,
            error: self.error,
            started_at: self.started_at,
            finished_at: self.finished_at,
        })
    }
}

/// `ts` plus `secs` seconds.
pub(crate) fn plus_secs(ts: Timestamp, secs: i64) -> AdminResult<Timestamp> {
    ts.as_jiff()
        .checked_add(jiff::SignedDuration::from_secs(secs))
        .map(Timestamp::from_jiff)
        .map_err(|_| PrivacyAdminError::Internal)
}

/// `ts` plus `days` days (24 hours each, UTC).
pub(crate) fn plus_days(ts: Timestamp, days: i64) -> AdminResult<Timestamp> {
    plus_secs(ts, days * 86_400)
}

/// Whole seconds from `from` to `to` (negative when `to` is earlier).
pub(crate) fn secs_between(from: Timestamp, to: Timestamp) -> i64 {
    i64::try_from((to.as_nanosecond() - from.as_nanosecond()) / 1_000_000_000).unwrap_or(0)
}

/// Lowercase hexadecimal.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Reads lowercase or uppercase hexadecimal.
pub(crate) fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok())
        .collect()
}

/// Cuts a message to `max` characters on a character boundary.
pub(crate) fn clip(message: &str, max: usize) -> String {
    message.chars().take(max).collect()
}

/// The stored identifiers of a subject.
pub(crate) fn parse_identifiers(value: Value) -> AdminResult<SubjectIdentifiers> {
    Ok(serde_json::from_value(value)?)
}

impl Privacy {
    /// A read-only transaction (rolled back when dropped).
    pub(crate) async fn read_tx(&self) -> AdminResult<Tx> {
        self.begin(&self.system_cx()).await
    }

    /// As [`read_tx`](Self::read_tx), on the lookup pool.
    pub(crate) async fn lookup_tx(&self) -> AdminResult<Tx> {
        let db = self.0.lookup_db.get().unwrap_or(&self.0.db);
        Ok(Tx::begin(db, crate::SCHEMA, &self.system_cx()).await?)
    }

    /// Loads a request with its subject's kind.
    pub(crate) async fn load_request(&self, id: Uuid) -> AdminResult<RequestRow> {
        let mut tx = self.read_tx().await?;
        let sql = format!("{REQUEST_SELECT} WHERE r.id = $1");
        sqlx::query_as::<_, RequestRow>(AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(PrivacyAdminError::NotFound)
    }

    /// Loads and locks a request in `tx`.
    pub(crate) async fn lock_request(tx: &mut Tx, id: Uuid) -> AdminResult<RequestRow> {
        let sql = format!("{REQUEST_SELECT} WHERE r.id = $1 FOR UPDATE OF r");
        sqlx::query_as::<_, RequestRow>(AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(PrivacyAdminError::NotFound)
    }

    /// The tasks of a request, by module.
    pub(crate) async fn load_tasks(tx: &mut Tx, request_id: Uuid) -> AdminResult<Vec<TaskRow>> {
        let sql = format!("{TASK_SELECT} WHERE request_id = $1 ORDER BY module");
        Ok(sqlx::query_as::<_, TaskRow>(AssertSqlSafe(sql))
            .bind(request_id)
            .fetch_all(&mut **tx)
            .await?)
    }

    /// The stored identifiers of a request's subject; `None` when scrubbed.
    pub(crate) async fn load_identifiers(
        &self,
        subject_id: Uuid,
    ) -> AdminResult<(Option<SubjectIdentifiers>, bool)> {
        let mut tx = self.read_tx().await?;
        let (identifiers, scrubbed): (Value, Option<Timestamp>) =
            sqlx::query_as("SELECT identifiers, scrubbed_at FROM privacy.subject WHERE id = $1")
                .bind(subject_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(PrivacyAdminError::NotFound)?;
        if scrubbed.is_some() {
            return Ok((None, true));
        }
        Ok((Some(parse_identifiers(identifiers)?), false))
    }
}
