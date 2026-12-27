//! The fan-out of a request (plan D7): tasks per handler, the two phases, `execute_task` (what a
//! `privacy.handle_request` job runs, and what a restore runs inline), the tombstone ledger and
//! the export assembly.

use std::time::Duration;

use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_jobs::JobDraft;
use wrapt_privacy_api::events::{REQUEST_COMPLETED, RequestCompletedV1};
use wrapt_privacy_api::{
    EraseAction, EraseReport, ExportBundle, Finding, PrivacyCtx, PrivacyError, PrivacyHandler,
    RequestStatus, RequestType, SubjectIdentifiers,
};

use crate::error::{AdminResult, PrivacyAdminError};
use crate::events as ev;
use crate::jobs::{ASSEMBLE_KIND, HANDLE_KIND};

/// The start of the outcome a request carries when its export assembly gave up.
pub(crate) const ASSEMBLY_FAILED: &str = "export assembly failed";
use crate::requests::fetch_request;
use crate::rows::{RequestRow, TASK_SELECT, TaskRow, clip, hex, plus_days};
use crate::seal;
use crate::service::Privacy;
use crate::store::StoreBucket;
use crate::tombstone;

/// How long a task that waits for a cleanup sleeps between runs (plan D7).
pub const WAIT_SNOOZE: Duration = Duration::from_secs(5 * 60);

/// How long an assembled export can be downloaded.
pub const EXPORT_DAYS: i64 = 7;

/// The longest error text kept on a task.
const MAX_ERROR: usize = 300;

/// What one run of a task came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskOutcome {
    /// The handler finished; the completion check ran.
    Done,
    /// Nothing to do: the task is done already, or its request is closed or gone.
    Skipped,
    /// A cleanup is not confirmed yet; run again after [`WAIT_SNOOZE`], without using an attempt.
    Waiting,
    /// The handler was unavailable; run again with backoff.
    Retry,
    /// The task failed for good (the request is `failed`).
    Failed,
}

enum Cause {
    Unavailable(String),
    Permanent(String),
}

impl From<PrivacyError> for Cause {
    fn from(e: PrivacyError) -> Self {
        match e {
            PrivacyError::Unavailable(m) => {
                Self::Unavailable(format!("unavailable: {}", clip(&m, 200)))
            }
            PrivacyError::Invalid(m) => Self::Permanent(format!("invalid: {}", clip(&m, 200))),
            PrivacyError::Forbidden => Self::Permanent("forbidden".to_owned()),
        }
    }
}

/// Adds the new run's entries to the earlier ones. `Retained` lines describe a decision, not an
/// action, so a re-run replaces them instead of adding to them; pending cleanups are the latest
/// run's, except that a store already pending keeps its earliest deadline: a retry that reports
/// the same store pending with a fresh rolling window must not push the give-up time out, or a
/// store that never confirms would be waited on forever.
fn accumulate(existing: EraseReport, new: EraseReport) -> EraseReport {
    let earlier = existing.pending.clone();
    let mut out = existing;
    for e in new.entries {
        if matches!(e.action, EraseAction::Retained { .. }) {
            if let Some(line) = out
                .entries
                .iter_mut()
                .find(|x| x.store == e.store && x.action == e.action)
            {
                line.count = e.count;
            } else {
                out.entries.push(e);
            }
        } else {
            out.add(e.store, e.action, e.count);
        }
    }
    out.pending = new.pending;
    for p in &mut out.pending {
        let first = earlier
            .iter()
            .filter(|e| e.store == p.store && e.count > 0)
            .filter_map(|e| e.until)
            .min();
        p.until = match (first, p.until) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
    out
}

/// True when every pending cleanup has a deadline and it has passed.
fn all_pending_expired(report: &EraseReport, now: Timestamp) -> bool {
    report
        .pending
        .iter()
        .filter(|p| p.count > 0)
        .all(|p| p.until.is_some_and(|u| u <= now))
}

impl Privacy {
    /// Creates one task per registered handler (phase from its entry), pending.
    pub(crate) async fn create_tasks(
        &self,
        tx: &mut Tx,
        request_id: Uuid,
        now: Timestamp,
    ) -> AdminResult<u64> {
        let mut created = 0;
        for entry in self.registry()?.entries() {
            if entry.handler.is_none() {
                continue;
            }
            created += sqlx::query(
                "INSERT INTO privacy.request_task (request_id, module, phase, status, report, \
                 updated_at) VALUES ($1, $2, $3, 'pending', '{}', $4) \
                 ON CONFLICT (request_id, module) DO NOTHING",
            )
            .bind(request_id)
            .bind(entry.module)
            .bind(entry.phase.number())
            .bind(now)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        }
        Ok(created)
    }

    pub(crate) async fn enqueue_task_public(
        &self,
        tx: &mut Tx,
        request_id: Uuid,
        module: &str,
        generation: u64,
    ) -> AdminResult<()> {
        self.enqueue_task(tx, request_id, module, generation).await
    }

    async fn enqueue_task(
        &self,
        tx: &mut Tx,
        request_id: Uuid,
        module: &str,
        generation: u64,
    ) -> AdminResult<()> {
        self.jobs()?
            .enqueue(
                tx,
                JobDraft::new(
                    HANDLE_KIND,
                    &json!({"request_id": request_id, "module": module}),
                )
                .unique_key(&format!("privacy.task:{request_id}:{module}:{generation}")),
            )
            .await?;
        Ok(())
    }

    /// The completion check, run in the transaction that changed a task (or started the work).
    /// The caller has locked the request row.
    ///
    /// * every task done (or none): the access export is assembled, or the erasure completes;
    /// * otherwise the pending tasks that may run are enqueued: phase 1, and phase 2 once every
    ///   phase-1 task is done (a unique key makes a second enqueue a no-op).
    pub(crate) async fn advance(&self, tx: &mut Tx, request_id: Uuid) -> AdminResult<()> {
        let row = fetch_request(tx, request_id).await?;
        let status = row.status()?;
        if !matches!(status, RequestStatus::InProgress | RequestStatus::Failed) {
            return Ok(());
        }
        let tasks = Self::load_tasks(tx, request_id).await?;
        if tasks.iter().all(|t| t.status == "done") {
            return self.finish(tx, &row).await;
        }
        let phase1_done = tasks
            .iter()
            .filter(|t| t.phase == 1)
            .all(|t| t.status == "done");
        for t in &tasks {
            if t.status == "pending" && (t.phase == 1 || phase1_done) {
                self.enqueue_task(tx, request_id, &t.module, t.generation())
                    .await?;
            }
        }
        Ok(())
    }

    async fn finish(&self, tx: &mut Tx, row: &RequestRow) -> AdminResult<()> {
        let now = self.now();
        match row.request_type()? {
            RequestType::Access => {
                sqlx::query(
                    "UPDATE privacy.request SET status = 'in_progress', updated_at = $2 \
                     WHERE id = $1 AND status = 'failed'",
                )
                .bind(row.id)
                .bind(now)
                .execute(&mut **tx)
                .await?;
                self.jobs()?
                    .enqueue(
                        tx,
                        JobDraft::new(ASSEMBLE_KIND, &json!({"request_id": row.id}))
                            .unique_key(&format!("privacy.export:{}", row.id)),
                    )
                    .await?;
            }
            RequestType::Erasure => {
                let (value, _): (Value, Option<Timestamp>) = sqlx::query_as(
                    "SELECT identifiers, scrubbed_at FROM privacy.subject WHERE id = $1",
                )
                .bind(row.subject_id)
                .fetch_one(&mut **tx)
                .await?;
                let ids: SubjectIdentifiers = serde_json::from_value(value)?;
                sqlx::query(
                    "UPDATE privacy.subject SET identifiers = $2, scrubbed_at = $3, \
                     updated_at = $3 WHERE id = $1",
                )
                .bind(row.subject_id)
                .bind(self.scrubbed_identifiers(&ids))
                .bind(now)
                .execute(&mut **tx)
                .await?;
                // The request's own free text names the subject too: redact it with the
                // identifiers as they were before the scrub.
                let redactor = wrapt_privacy_api::Redactor::new(&ids.normalized())
                    .map_err(|_| PrivacyAdminError::Internal)?;
                let notes = row.notes.as_deref().and_then(|t| redactor.redact(t));
                let outcome = row.outcome.as_deref().and_then(|t| redactor.redact(t));
                if notes.is_some() || outcome.is_some() {
                    sqlx::query(
                        "UPDATE privacy.request SET notes = COALESCE($2, notes), \
                         outcome = COALESCE($3, outcome), updated_at = $4 WHERE id = $1",
                    )
                    .bind(row.id)
                    .bind(notes)
                    .bind(outcome)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                }
                self.complete_request(tx, row, now).await?;
            }
            _ => {}
        }
        Ok(())
    }

    /// The scrubbed form of a subject's identifiers: keyed hashes only. Names and handles are
    /// not hashable (they are not unique to a person), so they are dropped.
    pub(crate) fn scrubbed_identifiers(&self, ids: &SubjectIdentifiers) -> Value {
        let hashes: Vec<Value> = ids
            .hashable()
            .into_iter()
            .map(|(kind, v)| {
                json!({
                    "kind": kind.as_str(),
                    "hash_hex": hex(&tombstone::hash(&self.0.pepper, kind, &v)),
                })
            })
            .collect();
        json!({"hashes": hashes})
    }

    async fn complete_request(
        &self,
        tx: &mut Tx,
        row: &RequestRow,
        now: Timestamp,
    ) -> AdminResult<()> {
        sqlx::query(
            "UPDATE privacy.request SET status = 'completed', completed_at = $2, updated_at = $2 \
             WHERE id = $1",
        )
        .bind(row.id)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        ev::emit(
            &self.0.events,
            tx,
            REQUEST_COMPLETED,
            row.id,
            &RequestCompletedV1 {
                request_id: row.id,
                request_type: row.request_type()?,
                status: RequestStatus::Completed,
                due_at: row.due_at,
            },
        )
        .await
    }

    async fn save_report(&self, request_id: Uuid, module: &str, patch: Value) -> AdminResult<()> {
        let mut tx = self.begin(&self.system_cx()).await?;
        sqlx::query(
            "UPDATE privacy.request_task SET report = report || $3, updated_at = $4 \
             WHERE request_id = $1 AND module = $2",
        )
        .bind(request_id)
        .bind(module)
        .bind(patch)
        .bind(self.now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Marks the task `failed` and the request `failed`.
    async fn fail_task(&self, request_id: Uuid, module: &str, error: &str) -> AdminResult<()> {
        let now = self.now();
        let mut tx = self.begin(&self.system_cx()).await?;
        Self::lock_request(&mut tx, request_id).await?;
        sqlx::query(
            "UPDATE privacy.request_task SET status = 'failed', error = $3, finished_at = $4, \
             updated_at = $4 WHERE request_id = $1 AND module = $2 \
             AND status IN ('pending', 'running', 'waiting')",
        )
        .bind(request_id)
        .bind(module)
        .bind(clip(error, MAX_ERROR))
        .bind(now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE privacy.request SET status = 'failed', updated_at = $2 \
             WHERE id = $1 AND status = 'in_progress'",
        )
        .bind(request_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.0.metrics.inc_handler_failure(module);
        Ok(())
    }

    async fn handle_cause(
        &self,
        request_id: Uuid,
        module: &str,
        cause: Cause,
        attempt: u32,
        max_attempts: u32,
    ) -> AdminResult<TaskOutcome> {
        match cause {
            Cause::Unavailable(message) if attempt < max_attempts => {
                let mut tx = self.begin(&self.system_cx()).await?;
                sqlx::query(
                    "UPDATE privacy.request_task SET status = 'pending', error = $3, \
                     updated_at = $4 WHERE request_id = $1 AND module = $2",
                )
                .bind(request_id)
                .bind(module)
                .bind(clip(&message, MAX_ERROR))
                .bind(self.now())
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                self.0.metrics.inc_handler_failure(module);
                Ok(TaskOutcome::Retry)
            }
            Cause::Unavailable(message) | Cause::Permanent(message) => {
                self.fail_task(request_id, module, &message).await?;
                Ok(TaskOutcome::Failed)
            }
        }
    }

    /// Runs one handler's work on a request (plan D7). `attempt` counts from 1
    /// and `max_attempts` is the job's limit: an unavailable handler on the last attempt fails the
    /// task and the request.
    ///
    /// 1. skip a task that is done, or whose request is gone or closed;
    /// 2. mark it `running` (a resume from `waiting` uses no attempt);
    /// 3. `find` once and commit it as `report.before`, never overwritten, so a crash after the
    ///    handler committed loses no evidence;
    /// 4. erasure: `erase`, accumulate its counts, wait while cleanups are pending, then `find`
    ///    again as `report.after`; access: `export` into the store;
    /// 5. mark it `done` and run the completion check under the request's row lock.
    ///
    /// # Errors
    /// Only database trouble; a handler's failure is a [`TaskOutcome`].
    pub async fn execute_task(
        &self,
        request_id: Uuid,
        module: &str,
        attempt: u32,
        max_attempts: u32,
    ) -> AdminResult<TaskOutcome> {
        let result = self
            .execute_task_once(request_id, module, attempt, max_attempts)
            .await;
        if let Err(error) = &result
            && attempt >= max_attempts
        {
            // The job is discarded after this attempt: record the failure on the task and the
            // request, or the request stays `in_progress` for good (`:retry` restarts it).
            if let Err(record) = self.fail_task(request_id, module, &error.to_string()).await {
                tracing::warn!(error = %record, "privacy: the task failure could not be recorded");
            }
        }
        result
    }

    async fn execute_task_once(
        &self,
        request_id: Uuid,
        module: &str,
        attempt: u32,
        max_attempts: u32,
    ) -> AdminResult<TaskOutcome> {
        let row = match self.load_request(request_id).await {
            Ok(r) => r,
            Err(PrivacyAdminError::NotFound) => return Ok(TaskOutcome::Skipped),
            Err(e) => return Err(e),
        };
        if !matches!(
            row.status()?,
            RequestStatus::InProgress | RequestStatus::Failed
        ) {
            return Ok(TaskOutcome::Skipped);
        }
        let now = self.now();
        let mut tx = self.begin(&self.system_cx()).await?;
        let marked: Option<(i32, Value)> = sqlx::query_as(
            "UPDATE privacy.request_task SET status = 'running', \
             attempts = attempts + CASE WHEN status = 'waiting' THEN 0 ELSE 1 END, \
             started_at = COALESCE(started_at, $3), error = NULL, updated_at = $3 \
             WHERE request_id = $1 AND module = $2 AND status IN ('pending', 'running', 'waiting') \
             RETURNING attempts, report",
        )
        .bind(request_id)
        .bind(module)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some((attempts, report)) = marked else {
            return Ok(TaskOutcome::Skipped);
        };

        let Some(handler) = self.registry()?.handler(module) else {
            let cause = Cause::Permanent("no handler is registered for the module".to_owned());
            return self
                .handle_cause(request_id, module, cause, attempt, max_attempts)
                .await;
        };
        let (identifiers, _) = self.load_identifiers(row.subject_id).await?;
        let Some(identifiers) = identifiers else {
            let cause = Cause::Permanent("the subject's identifiers were scrubbed".to_owned());
            return self
                .handle_cause(request_id, module, cause, attempt, max_attempts)
                .await;
        };
        let holds = self.snapshot_holds().await?;
        let pcx = PrivacyCtx::system(module, self.0.clock.clone(), holds, Some(request_id));

        match self
            .run_handler(
                &row,
                &pcx,
                handler.as_ref(),
                &identifiers,
                module,
                &report,
                attempts,
            )
            .await?
        {
            Ok(Step::Waiting) => Ok(TaskOutcome::Waiting),
            Ok(Step::Completed) => {
                self.complete_task(request_id, module).await?;
                Ok(TaskOutcome::Done)
            }
            Ok(Step::Expired) => {
                let cause = Cause::Permanent(
                    "a pending cleanup was not confirmed before its deadline".to_owned(),
                );
                self.handle_cause(request_id, module, cause, attempt, max_attempts)
                    .await
            }
            Err(cause) => {
                self.handle_cause(request_id, module, cause, attempt, max_attempts)
                    .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_handler(
        &self,
        row: &RequestRow,
        pcx: &PrivacyCtx,
        handler: &dyn PrivacyHandler,
        identifiers: &SubjectIdentifiers,
        module: &str,
        report: &Value,
        attempts: i32,
    ) -> AdminResult<Result<Step, Cause>> {
        let request_id = row.id;
        if report.get("before").is_none() {
            let found: Vec<Finding> = match handler.find(pcx, identifiers).await {
                Ok(f) => f,
                Err(e) => return Ok(Err(e.into())),
            };
            self.save_report(request_id, module, json!({"before": found}))
                .await?;
        }
        match row.request_type()? {
            RequestType::Erasure => {
                let mode = row.mode()?.ok_or(PrivacyAdminError::Internal)?;
                let new = match handler.erase(pcx, identifiers, mode).await {
                    Ok(r) => r,
                    Err(e) => return Ok(Err(e.into())),
                };
                let existing: EraseReport = report
                    .get("erase")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()?
                    .unwrap_or_default();
                let acc = accumulate(existing, new);
                self.save_report(
                    request_id,
                    module,
                    json!({"erase": acc, "attempts": attempts}),
                )
                .await?;
                if acc.has_pending() {
                    if all_pending_expired(&acc, self.now()) {
                        return Ok(Ok(Step::Expired));
                    }
                    let mut tx = self.begin(&self.system_cx()).await?;
                    sqlx::query(
                        "UPDATE privacy.request_task SET status = 'waiting', updated_at = $3 \
                         WHERE request_id = $1 AND module = $2",
                    )
                    .bind(request_id)
                    .bind(module)
                    .bind(self.now())
                    .execute(&mut *tx)
                    .await?;
                    tx.commit().await?;
                    return Ok(Ok(Step::Waiting));
                }
                let after = match handler.find(pcx, identifiers).await {
                    Ok(f) => f,
                    Err(e) => return Ok(Err(e.into())),
                };
                self.save_report(request_id, module, json!({"after": after}))
                    .await?;
            }
            RequestType::Access => {
                let bundle = match handler.export(pcx, identifiers).await {
                    Ok(b) => b,
                    Err(e) => return Ok(Err(e.into())),
                };
                let bytes = serde_json::to_vec(&bundle)?;
                if let Err(e) = self
                    .0
                    .store
                    .put(
                        StoreBucket::Exports,
                        &format!("exports/{request_id}/{module}.json"),
                        bytes,
                        "application/json",
                    )
                    .await
                {
                    return Ok(Err(Cause::Unavailable(format!("unavailable: {e}"))));
                }
                self.save_report(
                    request_id,
                    module,
                    json!({"export": {
                        "sections": bundle.sections.len(),
                        "rows": bundle.row_count(),
                    }, "attempts": attempts}),
                )
                .await?;
            }
            _ => {
                return Ok(Err(Cause::Permanent(
                    "the request type has no fan-out".to_owned(),
                )));
            }
        }
        Ok(Ok(Step::Completed))
    }

    async fn complete_task(&self, request_id: Uuid, module: &str) -> AdminResult<()> {
        let now = self.now();
        let mut tx = self.begin(&self.system_cx()).await?;
        Self::lock_request(&mut tx, request_id).await?;
        sqlx::query(
            "UPDATE privacy.request_task SET status = 'done', error = NULL, finished_at = $3, \
             updated_at = $3 WHERE request_id = $1 AND module = $2",
        )
        .bind(request_id)
        .bind(module)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        self.advance(&mut tx, request_id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Writes the tombstone ledger and the sealed replay record outside Postgres, then, in one
    /// transaction, records `ledger_written_at`, creates the tasks and enqueues the phase-1 jobs
    /// (plan D7: no handler runs before the ledger exists). Idempotent.
    ///
    /// # Errors
    /// [`PrivacyAdminError::Unavailable`] when the object store or the database fails; nothing
    /// is started then.
    pub async fn write_ledger(&self, request_id: Uuid) -> AdminResult<()> {
        let row = match self.load_request(request_id).await {
            Ok(r) => r,
            Err(PrivacyAdminError::NotFound) => return Ok(()),
            Err(e) => return Err(e),
        };
        if row.request_type()? != RequestType::Erasure
            || row.ledger_written_at.is_some()
            || row.status()? != RequestStatus::Verified
        {
            return Ok(());
        }
        let mode = row.mode()?.ok_or(PrivacyAdminError::Internal)?;
        let (identifiers, _) = self.load_identifiers(row.subject_id).await?;
        let identifiers = identifiers.ok_or(PrivacyAdminError::Internal)?;
        let erased_at = row.verified_at.unwrap_or(row.created_at);
        let hashes: Vec<Value> = identifiers
            .hashable()
            .into_iter()
            .map(|(kind, v)| {
                json!({
                    "kind": kind.as_str(),
                    "hash_hex": hex(&tombstone::hash(&self.0.pepper, kind, &v)),
                })
            })
            .collect();
        let tombstones = json!({
            "request_id": request_id,
            "erased_at": erased_at,
            "mode": mode.as_str(),
            "subject_kind": identifiers.kind.as_str(),
            "hashes": hashes,
        });
        let replay = json!({
            "request_id": request_id,
            "erased_at": erased_at,
            "mode": mode.as_str(),
            "subject_kind": identifiers.kind.as_str(),
            "identifiers": identifiers,
        });
        let sealed = seal::seal(&self.0.pepper, &serde_json::to_vec(&replay)?)
            .map_err(|_| PrivacyAdminError::Internal)?;
        self.0
            .store
            .put(
                StoreBucket::Ledger,
                &format!("tombstones/{request_id}.json"),
                serde_json::to_vec(&tombstones)?,
                "application/json",
            )
            .await?;
        self.0
            .store
            .put(
                StoreBucket::Replay,
                &format!("replay/{request_id}.json"),
                sealed,
                "application/octet-stream",
            )
            .await?;

        let now = self.now();
        let mut tx = self.begin(&self.system_cx()).await?;
        let locked = Self::lock_request(&mut tx, request_id).await?;
        if locked.ledger_written_at.is_some() {
            return Ok(());
        }
        sqlx::query(
            "UPDATE privacy.request SET ledger_written_at = $2, status = 'in_progress', \
             updated_at = $2 WHERE id = $1",
        )
        .bind(request_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        self.create_tasks(&mut tx, request_id, now).await?;
        self.advance(&mut tx, request_id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Assembles `exports/<request>/export.json` from every module's part, sets the 7-day expiry
    /// and completes the request. Idempotent.
    ///
    /// # Errors
    /// [`PrivacyAdminError::Unavailable`] when a part is missing or the store fails.
    pub async fn assemble_export(&self, request_id: Uuid) -> AdminResult<()> {
        let row = match self.load_request(request_id).await {
            Ok(r) => r,
            Err(PrivacyAdminError::NotFound) => return Ok(()),
            Err(e) => return Err(e),
        };
        if row.request_type()? != RequestType::Access
            || !matches!(
                row.status()?,
                RequestStatus::InProgress | RequestStatus::Failed
            )
        {
            return Ok(());
        }
        let mut tx = self.read_tx().await?;
        let tasks: Vec<TaskRow> = Self::load_tasks(&mut tx, request_id).await?;
        drop(tx);
        if tasks.iter().any(|t| t.status != "done") {
            return Err(PrivacyAdminError::Unavailable);
        }
        let mut modules: Vec<ExportBundle> = Vec::with_capacity(tasks.len());
        for t in &tasks {
            let key = format!("exports/{request_id}/{}.json", t.module);
            let bytes = self
                .0
                .store
                .get(StoreBucket::Exports, &key)
                .await?
                .ok_or(PrivacyAdminError::Unavailable)?;
            modules.push(serde_json::from_slice(&bytes)?);
        }
        let now = self.now();
        let identifiers_kind = row.subject_kind.clone();
        let document = json!({
            "request_id": request_id,
            "generated_at": now,
            "subject_kind": identifiers_kind,
            "modules": modules,
        });
        let key = format!("exports/{request_id}/export.json");
        self.0
            .store
            .put(
                StoreBucket::Exports,
                &key,
                serde_json::to_vec(&document)?,
                "application/json",
            )
            .await?;
        let expires = plus_days(now, EXPORT_DAYS)?;
        let mut tx = self.begin(&self.system_cx()).await?;
        let locked = Self::lock_request(&mut tx, request_id).await?;
        if !matches!(
            locked.status()?,
            RequestStatus::InProgress | RequestStatus::Failed
        ) {
            return Ok(());
        }
        sqlx::query(
            "UPDATE privacy.request SET export_key = $2, export_expires_at = $3, updated_at = $4 \
             WHERE id = $1",
        )
        .bind(request_id)
        .bind(key)
        .bind(expires)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        self.complete_request(&mut tx, &locked, now).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records that assembling the export gave up: the request becomes `failed` with the reason
    /// in its outcome, so the deadline checks see it and `:retry` can restart the assembly.
    pub(crate) async fn fail_assembly(
        &self,
        request_id: Uuid,
        error: &PrivacyAdminError,
    ) -> AdminResult<()> {
        let now = self.now();
        let mut tx = self.begin(&self.system_cx()).await?;
        Self::lock_request(&mut tx, request_id).await?;
        sqlx::query(
            "UPDATE privacy.request SET status = 'failed', outcome = $2, updated_at = $3 \
             WHERE id = $1 AND status = 'in_progress' AND type = 'access' \
             AND export_key IS NULL",
        )
        .bind(request_id)
        .bind(clip(&format!("{ASSEMBLY_FAILED}: {error}"), MAX_ERROR))
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Resets nothing; reads the task row of `module` (used by restore and tests).
    pub(crate) async fn load_task(
        &self,
        request_id: Uuid,
        module: &str,
    ) -> AdminResult<Option<TaskRow>> {
        let mut tx = self.read_tx().await?;
        let sql = format!("{TASK_SELECT} WHERE request_id = $1 AND module = $2");
        Ok(sqlx::query_as::<_, TaskRow>(AssertSqlSafe(sql))
            .bind(request_id)
            .bind(module)
            .fetch_optional(&mut *tx)
            .await?)
    }

    /// The module names of a request's tasks and phases (restore runs them inline).
    pub(crate) async fn task_plan(
        &self,
        request_id: Uuid,
    ) -> AdminResult<Vec<(String, i32, String)>> {
        let mut tx = self.read_tx().await?;
        let tasks = Self::load_tasks(&mut tx, request_id).await?;
        Ok(tasks
            .into_iter()
            .map(|t| (t.module, t.phase, t.status))
            .collect())
    }
}

enum Step {
    Completed,
    Waiting,
    Expired,
}
