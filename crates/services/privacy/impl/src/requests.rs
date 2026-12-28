//! The request lifecycle an admin drives: intake, verification, reject, close, retry and the
//! reads (plan D7, D8, D12). Every method authorizes itself: `require_admin` everywhere (agents
//! are refused), plus `require_step_up` for verify and retry.

use std::cmp::Ordering;

use serde_json::json;
use sqlx::AssertSqlSafe;
use uuid::Uuid;
use wrapt_authz::require_admin;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_events::AuditCategory;
use wrapt_jobs::JobDraft;
use wrapt_privacy_api::events::{REQUEST_OPENED, RequestOpenedV1};
use wrapt_privacy_api::{
    Intake, PrivacyError, Redactor, Request, RequestDetail, RequestFilter, RequestPage,
    RequestSource, RequestStatus, RequestType, SubjectIdentifiers,
};

use crate::audit;
use crate::error::{AdminResult, PrivacyAdminError};
use crate::events as ev;
use crate::fanout::ASSEMBLY_FAILED;
use crate::jobs::LEDGER_KIND;
use crate::rows::{REQUEST_SELECT, RequestRow, TaskRow, plus_days, secs_between};
use crate::service::Privacy;
use crate::store::StoreBucket;
use crate::tombstone;

/// A request is due this many days after it arrived (GDPR Art. 12(3)).
pub const DEADLINE_DAYS: i64 = 30;

/// The longest note, outcome or reason, in characters.
const MAX_TEXT: usize = 4_000;
/// The most requests a list returns.
pub const MAX_LIST_LIMIT: u32 = 200;

fn bad_text(pointer: &str, text: &str) -> AdminResult<String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(PrivacyAdminError::invalid(pointer, "must not be empty"));
    }
    if text.chars().count() > MAX_TEXT {
        return Err(PrivacyAdminError::invalid(
            pointer,
            format!("must have at most {MAX_TEXT} characters"),
        ));
    }
    Ok(text.to_owned())
}

/// Validates the raw identifiers of an intake: at least one, names of three characters or more,
/// handles that start with `@`, emails with an `@`.
fn validate_identifiers(raw: &SubjectIdentifiers) -> AdminResult<()> {
    if raw.is_empty() {
        return Err(PrivacyAdminError::invalid(
            "/identifiers",
            "at least one identifier is required",
        ));
    }
    for email in raw
        .emails
        .iter()
        .map(|e| e.trim())
        .filter(|e| !e.is_empty())
    {
        if !email.contains('@') || email.chars().count() < 3 {
            return Err(PrivacyAdminError::invalid(
                "/identifiers/emails",
                "an email must contain `@`",
            ));
        }
    }
    Redactor::new(raw).map_err(|e| match e {
        PrivacyError::Invalid(message) => {
            let pointer = if message.contains("handle") {
                "/identifiers/handles"
            } else {
                "/identifiers/names"
            };
            PrivacyAdminError::invalid(pointer, message)
        }
        _ => PrivacyAdminError::Internal,
    })?;
    if raw.normalized().is_empty() {
        return Err(PrivacyAdminError::invalid(
            "/identifiers",
            "at least one identifier is required",
        ));
    }
    Ok(())
}

impl Privacy {
    /// Logs a request: validates it, stores the subject and the request (`received`, due in 30
    /// days), audits it and emits `privacy.request.opened`.
    ///
    /// # Errors
    /// [`PrivacyAdminError::Forbidden`] for a non-admin or an agent;
    /// [`PrivacyAdminError::Invalid`] naming the field.
    pub async fn intake(&self, cx: &Ctx, intake: Intake) -> AdminResult<Request> {
        Self::admin(cx)?;
        match (intake.request_type, intake.erase_mode) {
            (RequestType::Erasure, None) => {
                return Err(PrivacyAdminError::invalid(
                    "/erase_mode",
                    "an erasure request needs an erase mode",
                ));
            }
            (t, Some(_)) if t != RequestType::Erasure => {
                return Err(PrivacyAdminError::invalid(
                    "/erase_mode",
                    "only an erasure request takes an erase mode",
                ));
            }
            _ => {}
        }
        if intake.source == RequestSource::Restore {
            return Err(PrivacyAdminError::invalid(
                "/source",
                "must be `admin` or `mailbox`",
            ));
        }
        let mut raw = intake.identifiers.clone();
        raw.kind = intake.subject_kind;
        validate_identifiers(&raw)?;
        let identifiers = raw.normalized();
        let now = cx.now();
        let received_at = intake.received_at.unwrap_or(now);
        if received_at > now {
            return Err(PrivacyAdminError::invalid(
                "/received_at",
                "must not be in the future",
            ));
        }
        let notes = match intake.notes.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(n) if n.chars().count() > MAX_TEXT => {
                return Err(PrivacyAdminError::invalid(
                    "/notes",
                    format!("must have at most {MAX_TEXT} characters"),
                ));
            }
            Some(n) => Some(n.to_owned()),
        };
        let due_at = plus_days(received_at, DEADLINE_DAYS)?;
        let subject_id = Uuid::now_v7();
        let request_id = Uuid::now_v7();
        let mut tx = self.begin(cx).await?;
        sqlx::query(
            "INSERT INTO privacy.subject (id, kind, identifiers, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $4)",
        )
        .bind(subject_id)
        .bind(intake.subject_kind.as_str())
        .bind(serde_json::to_value(&identifiers)?)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO privacy.request (id, type, erase_mode, subject_id, source, status, \
             received_at, due_at, notes, created_by, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, 'received', $6, $7, $8, $9, $10, $10)",
        )
        .bind(request_id)
        .bind(intake.request_type.as_str())
        .bind(intake.erase_mode.map(wrapt_privacy_api::EraseMode::as_str))
        .bind(subject_id)
        .bind(intake.source.as_str())
        .bind(received_at)
        .bind(due_at)
        .bind(notes)
        .bind(cx.principal().user_id.as_uuid())
        .bind(now)
        .execute(&mut *tx)
        .await?;
        ev::emit(
            &self.0.events,
            &mut tx,
            REQUEST_OPENED,
            request_id,
            &RequestOpenedV1 {
                request_id,
                request_type: intake.request_type,
                status: RequestStatus::Received,
                due_at,
            },
        )
        .await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::DomainWrite,
            "privacy.request.intake",
            Some(request_id),
            json!({"request_id": request_id.to_string(), "type": intake.request_type.as_str()}),
        )
        .await?;
        let row = fetch_request(&mut tx, request_id).await?;
        tx.commit().await?;
        row.into_dto()
    }

    /// Verifies the subject's identity: resolves the identifiers, then starts the work for the
    /// request's type (plan D7).
    ///
    /// * access: one task per registered handler, phase-1 jobs enqueued, `in_progress`;
    /// * erasure: tombstones inserted, only `privacy.ledger` enqueued, `verified` (no handler
    ///   job runs until the ledger is written);
    /// * rectification, restriction, objection: `in_progress`, no tasks.
    ///
    /// # Errors
    /// [`PrivacyAdminError::Forbidden`], [`PrivacyAdminError::StepUpRequired`],
    /// [`PrivacyAdminError::NotFound`], [`PrivacyAdminError::Conflict`] unless the request is
    /// `received`.
    pub async fn verify(&self, cx: &Ctx, id: Uuid) -> AdminResult<Request> {
        self.admin_step_up(cx)?;
        let row = self.load_request(id).await?;
        if row.status()? != RequestStatus::Received {
            return Err(PrivacyAdminError::Conflict(
                "only a received request can be verified".to_owned(),
            ));
        }
        let (stored, _) = self.load_identifiers(row.subject_id).await?;
        let mut identifiers = stored.ok_or(PrivacyAdminError::Internal)?;
        // Resolvers run outside the transaction: they call other modules.
        let system = self.system_cx();
        for resolver in self.resolvers() {
            resolver
                .resolve(&system, &mut identifiers)
                .await
                .map_err(|e| match e {
                    PrivacyError::Unavailable(_) => PrivacyAdminError::Unavailable,
                    PrivacyError::Invalid(m) => PrivacyAdminError::invalid("/identifiers", m),
                    PrivacyError::Forbidden => PrivacyAdminError::Forbidden,
                })?;
        }
        let identifiers = identifiers.normalized();
        let request_type = row.request_type()?;
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        let locked = Self::lock_request(&mut tx, id).await?;
        if locked.status()? != RequestStatus::Received {
            return Err(PrivacyAdminError::Conflict(
                "only a received request can be verified".to_owned(),
            ));
        }
        sqlx::query("UPDATE privacy.subject SET identifiers = $2, updated_at = $3 WHERE id = $1")
            .bind(locked.subject_id)
            .bind(serde_json::to_value(&identifiers)?)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        let status = match request_type {
            RequestType::Erasure => RequestStatus::Verified,
            _ => RequestStatus::InProgress,
        };
        sqlx::query(
            "UPDATE privacy.request SET verified_by = $2, verified_at = $3, status = $4, \
             updated_at = $3 WHERE id = $1",
        )
        .bind(id)
        .bind(cx.principal().user_id.as_uuid())
        .bind(now)
        .bind(status.as_str())
        .execute(&mut *tx)
        .await?;
        match request_type {
            RequestType::Access => {
                self.create_tasks(&mut tx, id, now).await?;
                self.advance(&mut tx, id).await?;
            }
            RequestType::Erasure => {
                for (kind, value) in identifiers.hashable() {
                    let hash = tombstone::hash(&self.0.pepper, kind, &value);
                    sqlx::query(
                        "INSERT INTO privacy.tombstone (id_hash, kind, request_id, erased_at) \
                         VALUES ($1, $2, $3, $4) ON CONFLICT (id_hash) DO NOTHING",
                    )
                    .bind(&hash[..])
                    .bind(kind.as_str())
                    .bind(id)
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
                }
                self.jobs()?
                    .enqueue(
                        &mut tx,
                        JobDraft::new(LEDGER_KIND, &json!({"request_id": id}))
                            .unique_key(&format!("privacy.ledger:{id}")),
                    )
                    .await?;
            }
            _ => {}
        }
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            "privacy.request.verify",
            Some(id),
            json!({"request_id": id.to_string(), "type": request_type.as_str()}),
        )
        .await?;
        let row = fetch_request(&mut tx, id).await?;
        tx.commit().await?;
        row.into_dto()
    }

    /// Rejects a `received` request (not a data subject's, or not verifiable).
    ///
    /// # Errors
    /// [`PrivacyAdminError::Conflict`] unless the request is `received`; field errors.
    pub async fn reject(&self, cx: &Ctx, id: Uuid, reason: &str) -> AdminResult<Request> {
        Self::admin(cx)?;
        let reason = bad_text("/reason", reason)?;
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        let locked = Self::lock_request(&mut tx, id).await?;
        if locked.status()? != RequestStatus::Received {
            return Err(PrivacyAdminError::Conflict(
                "only a received request can be rejected".to_owned(),
            ));
        }
        sqlx::query(
            "UPDATE privacy.request SET status = 'rejected', outcome = $2, updated_at = $3 \
             WHERE id = $1",
        )
        .bind(id)
        .bind(reason)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::DomainWrite,
            "privacy.request.reject",
            Some(id),
            json!({"request_id": id.to_string()}),
        )
        .await?;
        let row = fetch_request(&mut tx, id).await?;
        tx.commit().await?;
        row.into_dto()
    }

    /// Closes a request with its outcome. Allowed from `completed`, `failed`, and `in_progress`
    /// for the manual types (rectification, restriction, objection).
    ///
    /// # Errors
    /// [`PrivacyAdminError::Conflict`] from any other state; field errors.
    pub async fn close(&self, cx: &Ctx, id: Uuid, outcome: &str) -> AdminResult<Request> {
        Self::admin(cx)?;
        let outcome = bad_text("/outcome", outcome)?;
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        let locked = Self::lock_request(&mut tx, id).await?;
        let status = locked.status()?;
        let allowed = matches!(status, RequestStatus::Completed | RequestStatus::Failed)
            || (status == RequestStatus::InProgress && locked.request_type()?.is_manual());
        if !allowed {
            return Err(PrivacyAdminError::Conflict(
                "the request cannot be closed in its current state".to_owned(),
            ));
        }
        sqlx::query(
            "UPDATE privacy.request SET status = 'closed', outcome = $2, closed_by = $3, \
             closed_at = $4, updated_at = $4 WHERE id = $1",
        )
        .bind(id)
        .bind(outcome)
        .bind(cx.principal().user_id.as_uuid())
        .bind(now)
        .execute(&mut *tx)
        .await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::DomainWrite,
            "privacy.request.close",
            Some(id),
            json!({"request_id": id.to_string(), "from": status.as_str()}),
        )
        .await?;
        let row = fetch_request(&mut tx, id).await?;
        tx.commit().await?;
        row.into_dto()
    }

    /// Retries a `failed` request: failed tasks go back to `pending` (a new retry generation, so
    /// their jobs are new) and the runnable ones are enqueued again. A `verified` erasure whose
    /// ledger was never written enqueues `privacy.ledger` again.
    ///
    /// # Errors
    /// [`PrivacyAdminError::StepUpRequired`]; [`PrivacyAdminError::Conflict`] when there is
    /// nothing to retry.
    pub async fn retry(&self, cx: &Ctx, id: Uuid) -> AdminResult<Request> {
        self.admin_step_up(cx)?;
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        let locked = Self::lock_request(&mut tx, id).await?;
        let status = locked.status()?;
        let mut retried = 0u64;
        if status == RequestStatus::Verified
            && locked.request_type()? == RequestType::Erasure
            && locked.ledger_written_at.is_none()
        {
            self.jobs()?
                .enqueue(
                    &mut tx,
                    JobDraft::new(LEDGER_KIND, &json!({"request_id": id}))
                        .unique_key(&format!("privacy.ledger:{id}")),
                )
                .await?;
        } else if status == RequestStatus::Failed {
            if locked.request_type()? == RequestType::Access {
                self.reopen_assembly(&mut tx, id, now).await?;
            }
            retried = sqlx::query(
                "UPDATE privacy.request_task SET status = 'pending', error = NULL, \
                 report = jsonb_set(report, '{gen}', \
                   to_jsonb(COALESCE((report->>'gen')::bigint, 0) + 1)), updated_at = $2 \
                 WHERE request_id = $1 AND status = 'failed'",
            )
            .bind(id)
            .bind(now)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            sqlx::query(
                "UPDATE privacy.request SET status = 'in_progress', updated_at = $2 WHERE id = $1",
            )
            .bind(id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            self.advance(&mut tx, id).await?;
        } else {
            return Err(PrivacyAdminError::Conflict(
                "only a failed request can be retried".to_owned(),
            ));
        }
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            "privacy.request.retry",
            Some(id),
            json!({"request_id": id.to_string(), "tasks": retried}),
        )
        .await?;
        let row = fetch_request(&mut tx, id).await?;
        tx.commit().await?;
        row.into_dto()
    }

    /// Prepares the retry of a failed access request: the failure note of an assembly that gave
    /// up is cleared, and a handler whose part of the export is missing from the store goes back
    /// to `pending` so that its part is generated again.
    async fn reopen_assembly(&self, tx: &mut Tx, id: Uuid, now: Timestamp) -> AdminResult<()> {
        sqlx::query("UPDATE privacy.request SET outcome = NULL WHERE id = $1 AND outcome LIKE $2")
            .bind(id)
            .bind(format!("{ASSEMBLY_FAILED}%"))
            .execute(&mut **tx)
            .await?;
        let done: Vec<String> = sqlx::query_scalar(
            "SELECT module FROM privacy.request_task WHERE request_id = $1 AND status = 'done'",
        )
        .bind(id)
        .fetch_all(&mut **tx)
        .await?;
        for module in done {
            let key = format!("exports/{id}/{module}.json");
            if self
                .0
                .store
                .get(StoreBucket::Exports, &key)
                .await?
                .is_none()
            {
                sqlx::query(
                    "UPDATE privacy.request_task SET status = 'pending', error = NULL, \
                     report = jsonb_set(report, '{gen}', \
                       to_jsonb(COALESCE((report->>'gen')::bigint, 0) + 1)), updated_at = $3 \
                     WHERE request_id = $1 AND module = $2",
                )
                .bind(id)
                .bind(&module)
                .bind(now)
                .execute(&mut **tx)
                .await?;
            }
        }
        Ok(())
    }

    /// How many erasure requests are open in phase 1 or 2: verified (not yet started) or in
    /// progress. The move's freeze waits for zero before it pauses the `privacy` queue, so a
    /// bundle never carries a half-done erasure (OV4f D2 step 5). A failed request
    /// waits for a person's retry and is not counted.
    ///
    /// # Errors
    /// [`PrivacyAdminError::Forbidden`] for a non-admin or an agent.
    pub async fn open_erasure_count(&self, cx: &Ctx) -> AdminResult<u32> {
        Self::admin(cx)?;
        let mut tx = self.read_tx().await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM privacy.request \
             WHERE type = 'erasure' AND status IN ('verified', 'in_progress')",
        )
        .fetch_one(&mut *tx)
        .await?;
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    /// A request with its subject's identifiers (or `scrubbed`), its tasks and the days left.
    ///
    /// # Errors
    /// [`PrivacyAdminError::NotFound`].
    pub async fn get(&self, cx: &Ctx, id: Uuid) -> AdminResult<RequestDetail> {
        Self::admin(cx)?;
        let row = self.load_request(id).await?;
        let (identifiers, scrubbed) = self.load_identifiers(row.subject_id).await?;
        let mut tx = self.read_tx().await?;
        let tasks: Vec<TaskRow> = Self::load_tasks(&mut tx, id).await?;
        let now = cx.now();
        let export_ready = row.export_key.is_some()
            && row
                .export_expires_at
                .is_some_and(|e| e.cmp(&now) == Ordering::Greater);
        let days_left = secs_between(now, row.due_at).div_euclid(86_400);
        Ok(RequestDetail {
            request: row.into_dto()?,
            identifiers,
            scrubbed,
            tasks: tasks
                .into_iter()
                .map(TaskRow::into_view)
                .collect::<AdminResult<_>>()?,
            days_left,
            export_ready,
        })
    }

    /// Requests, newest first. `cursor` is the last id of the previous page.
    ///
    /// # Errors
    /// [`PrivacyAdminError::Forbidden`].
    pub async fn list(
        &self,
        cx: &Ctx,
        filter: RequestFilter,
        cursor: Option<Uuid>,
        limit: u32,
    ) -> AdminResult<RequestPage> {
        Self::admin(cx)?;
        let limit = limit.clamp(1, MAX_LIST_LIMIT);
        let mut tx = self.read_tx().await?;
        let sql = format!(
            "{REQUEST_SELECT} WHERE ($1::text IS NULL OR r.status = $1) \
             AND ($2::text IS NULL OR r.type = $2) AND ($3::uuid IS NULL OR r.id < $3) \
             ORDER BY r.id DESC LIMIT $4"
        );
        let rows = sqlx::query_as::<_, RequestRow>(AssertSqlSafe(sql))
            .bind(filter.status.map(RequestStatus::as_str))
            .bind(filter.request_type.map(RequestType::as_str))
            .bind(cursor)
            .bind(i64::from(limit) + 1)
            .fetch_all(&mut *tx)
            .await?;
        let mut items: Vec<Request> = rows
            .into_iter()
            .map(RequestRow::into_dto)
            .collect::<AdminResult<_>>()?;
        let next = if items.len() > limit as usize {
            items.truncate(limit as usize);
            items.last().map(|r| r.id)
        } else {
            None
        };
        Ok(RequestPage { items, next })
    }

    /// The registry as the Record of Processing Activities.
    ///
    /// # Errors
    /// [`PrivacyAdminError::Forbidden`]; [`PrivacyAdminError::Unavailable`] before the registry is
    /// bound, and when the activities cannot be read.
    pub async fn ropa(&self, cx: &Ctx) -> AdminResult<wrapt_privacy_api::Ropa> {
        require_admin(cx.principal())?;
        let activities = match self.0.activities.get() {
            None => Vec::new(),
            Some(source) => source.activities(cx).await.map_err(|message| {
                tracing::warn!(%message, "privacy: the switched activities could not be read");
                PrivacyAdminError::Unavailable
            })?,
        };
        Ok(self.registry()?.ropa(activities))
    }
}

/// Re-reads a request inside `tx`.
pub(crate) async fn fetch_request(tx: &mut Tx, id: Uuid) -> AdminResult<RequestRow> {
    let sql = format!("{REQUEST_SELECT} WHERE r.id = $1");
    sqlx::query_as::<_, RequestRow>(AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(PrivacyAdminError::NotFound)
}
