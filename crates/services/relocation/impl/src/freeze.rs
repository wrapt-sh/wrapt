//! The freeze of the source and its undo (plan D2, steps 1 to 6).
//!
//! [`Freezer::freeze`] enters mode `moving` durably, holds outbound work, pauses the loops,
//! suspends the threads and then waits until nothing that writes or sends is in flight anywhere
//! (the barrier of review M1), recording on the attempt what it changed so that
//! [`Freezer::unfreeze`] (Cancel) undoes exactly that and nothing else. The effects themselves
//! (jobs, loops, threads, collab, privacy) are the app's: it implements [`FreezeHooks`] over the
//! services, because this crate may not depend on them (ADR-0002).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sqlx::Row;
use tokio::time::Instant;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use wrapt_relocation_api::{AttemptState, FailureReason, Step};

use crate::mode::{HEARTBEAT_STALE, MODE_CHANNEL, ModeWatcher, POLL_INTERVAL};
use crate::state::{AttemptEvent, attempt_next};
use crate::{RelocationError, SCHEMA};

/// One job queue and whether it is paused now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueState {
    /// The queue name.
    pub name: String,
    /// Whether claims from it are paused.
    pub paused: bool,
}

/// What the app does for the freeze. Every method is idempotent.
#[async_trait]
pub trait FreezeHooks: Send + Sync {
    /// Every registered queue and whether it is paused.
    ///
    /// # Errors
    /// A message without personal data.
    async fn queue_states(&self) -> Result<Vec<QueueState>, String>;
    /// Pauses one queue; running jobs finish.
    ///
    /// # Errors
    /// A message without personal data.
    async fn pause_queue(&self, name: &str) -> Result<(), String>;
    /// Resumes one queue.
    ///
    /// # Errors
    /// A message without personal data.
    async fn resume_queue(&self, name: &str) -> Result<(), String>;
    /// Pauses every active loop with the cause `moving`; returns how many changed.
    ///
    /// # Errors
    /// A message without personal data.
    async fn freeze_loops(&self) -> Result<u32, String>;
    /// Resumes only the loops the freeze paused; returns how many changed.
    ///
    /// # Errors
    /// A message without personal data.
    async fn unfreeze_loops(&self) -> Result<u32, String>;
    /// Closes every open collaboration socket after flushing the documents.
    async fn close_collab(&self);
    /// Ends the threads the worktree check marked "end" (Group C fills this in; the default does
    /// nothing).
    ///
    /// # Errors
    /// A message without personal data.
    async fn end_marked_threads(&self) -> Result<u32, String> {
        Ok(0)
    }
    /// Suspends every live thread; returns how many changed.
    ///
    /// # Errors
    /// A message without personal data.
    async fn stop_threads(&self) -> Result<u32, String>;
    /// How many sandboxes a polling runner still has to settle after the threads were stopped
    /// (the freeze keeps internal admission open until it is 0, so their final reports arrive).
    ///
    /// # Errors
    /// A message without personal data.
    async fn settling_sandboxes(&self) -> Result<u32, String>;
    /// The kinds of the jobs that are running now (empty when none is).
    ///
    /// # Errors
    /// A message without personal data.
    async fn running_job_kinds(&self) -> Result<Vec<String>, String>;
    /// How many erasure requests are open in phase 1 or 2.
    ///
    /// # Errors
    /// A message without personal data.
    async fn open_erasures(&self) -> Result<u32, String>;
}

/// The knobs of the freeze.
#[derive(Debug, Clone)]
pub struct FreezeOptions {
    /// How long the drain may wait (`[relocation] freeze_timeout_s`, default 900 seconds).
    pub timeout: Duration,
    /// How often the drain looks again (2 seconds).
    pub poll: Duration,
    /// A heartbeat older than this marks a process dead (10 seconds).
    pub heartbeat_stale: Duration,
    /// The queue paused last, after the open erasures finish (`privacy`).
    pub last_queue: String,
}

impl FreezeOptions {
    /// The production options with `timeout`.
    #[must_use]
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            poll: POLL_INTERVAL,
            heartbeat_stale: HEARTBEAT_STALE,
            last_queue: "privacy".to_owned(),
        }
    }
}

/// Freezes and unfreezes this instance for one attempt.
#[derive(Clone)]
pub struct Freezer {
    db: Db,
    clock: Arc<dyn Clock>,
    mode: ModeWatcher,
    hooks: Arc<dyn FreezeHooks>,
    options: FreezeOptions,
}

impl std::fmt::Debug for Freezer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Freezer").finish_non_exhaustive()
    }
}

fn hook(error: String) -> RelocationError {
    RelocationError::Hook(error)
}

struct AttemptRow {
    state: AttemptState,
    failed_step: Option<Step>,
    before: Vec<String>,
    by_move: Vec<String>,
}

impl Freezer {
    /// A freezer for this process: `mode` is its watcher.
    #[must_use]
    pub fn new(
        db: Db,
        clock: Arc<dyn Clock>,
        mode: ModeWatcher,
        hooks: Arc<dyn FreezeHooks>,
        options: FreezeOptions,
    ) -> Self {
        Self {
            db,
            clock,
            mode,
            hooks,
            options,
        }
    }

    fn cx(&self) -> Ctx {
        Ctx::system("relocation.freeze", Arc::clone(&self.clock))
    }

    async fn read(tx: &mut Tx, attempt: Uuid) -> Result<AttemptRow, RelocationError> {
        let row = sqlx::query(
            "SELECT state, failed_step, queues_paused_before, queues_paused_by_move \
             FROM relocation.attempt WHERE id = $1 FOR UPDATE",
        )
        .bind(attempt)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| RelocationError::Invalid("no such move attempt".to_owned()))?;
        Ok(AttemptRow {
            state: AttemptState::parse(&row.try_get::<String, _>("state")?).ok_or_else(|| {
                RelocationError::Invalid("an attempt has an unknown state".into())
            })?,
            failed_step: row
                .try_get::<Option<String>, _>("failed_step")?
                .and_then(|s| Step::parse(&s)),
            before: row.try_get("queues_paused_before")?,
            by_move: row.try_get("queues_paused_by_move")?,
        })
    }

    async fn log(
        tx: &mut Tx,
        attempt: Uuid,
        step: &str,
        kind: &str,
        detail: serde_json::Value,
    ) -> Result<(), RelocationError> {
        sqlx::query(
            "INSERT INTO relocation.attempt_event (id, attempt_id, at, step, kind, detail) \
             VALUES ($1, $2, now(), $3, $4, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(attempt)
        .bind(step)
        .bind(kind)
        .bind(detail)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    async fn notify(tx: &mut Tx) -> Result<(), RelocationError> {
        sqlx::query("SELECT pg_notify($1, '')")
            .bind(MODE_CHANNEL)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Step 1: enters `moving` durably and moves the attempt to `freezing` (from `draft`, from a
    /// failed freeze, or again when the freeze was interrupted).
    async fn begin(&self, attempt: Uuid) -> Result<(), RelocationError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx()).await?;
        let row = Self::read(&mut tx, attempt).await?;
        let next = match row.state {
            AttemptState::Freezing => AttemptState::Freezing,
            AttemptState::Failed if row.failed_step != Some(Step::Freezing) => {
                return Err(crate::state::Refusal {
                    what: "freeze",
                    from: "failed",
                }
                .into());
            }
            AttemptState::Failed => attempt_next(row.state, AttemptEvent::Retry, row.failed_step)?,
            other => attempt_next(other, AttemptEvent::Start, None)?,
        };
        let mode: String = sqlx::query_scalar("SELECT mode FROM relocation.instance FOR UPDATE")
            .fetch_one(&mut *tx)
            .await?;
        if !matches!(mode.as_str(), "normal" | "moving") {
            return Err(RelocationError::Invalid(format!(
                "the instance cannot freeze in mode {mode}"
            )));
        }
        sqlx::query(
            "UPDATE relocation.instance SET mode = 'moving', updated_at = now() WHERE singleton",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE relocation.attempt SET state = $2, started_at = COALESCE(started_at, now()), \
             failed_step = NULL, failure_reason = NULL, failure_detail = NULL, \
             internal_closed_at = NULL, updated_at = now(), version = version + 1 WHERE id = $1",
        )
        .bind(attempt)
        .bind(next.as_str())
        .execute(&mut *tx)
        .await?;
        let kind = if row.state == AttemptState::Draft {
            "started"
        } else {
            "retried"
        };
        Self::log(&mut tx, attempt, "freezing", kind, serde_json::json!({})).await?;
        Self::notify(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn record_queue(
        &self,
        attempt: Uuid,
        before: &[String],
        by_move: &[String],
    ) -> Result<(), RelocationError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx()).await?;
        sqlx::query(
            "UPDATE relocation.attempt SET \
               queues_paused_before = ARRAY(SELECT DISTINCT x FROM unnest(queues_paused_before || $2::text[]) x ORDER BY x), \
               queues_paused_by_move = ARRAY(SELECT DISTINCT x FROM unnest(queues_paused_by_move || $3::text[]) x ORDER BY x), \
               updated_at = now() WHERE id = $1",
        )
        .bind(attempt)
        .bind(before)
        .bind(by_move)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// What still blocks the snapshot among the processes: every live process that has not
    /// acknowledged the freeze, or that did and has work in flight again.
    async fn busy_processes(&self, attempt: Uuid) -> Result<Vec<String>, RelocationError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx()).await?;
        let rows = sqlx::query(
            "SELECT p.process_id, p.kind, p.mode_seen FROM relocation.process p, \
                    relocation.attempt a \
             WHERE a.id = $1 \
               AND p.heartbeat_at > now() - make_interval(secs => $2) \
               AND NOT (p.mode_seen = 'moving' AND p.quiet_at IS NOT NULL \
                        AND p.quiet_at >= a.started_at \
                        AND (a.internal_closed_at IS NULL OR p.closed_seen)) \
             ORDER BY p.started_at",
        )
        .bind(attempt)
        .bind(self.options.heartbeat_stale.as_secs_f64())
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let mut out = Vec::new();
        for row in rows {
            let id: Uuid = row.try_get("process_id")?;
            let kind: String = row.try_get("kind")?;
            let seen: Option<String> = row.try_get("mode_seen")?;
            let why = if seen.as_deref() == Some("moving") {
                "has work in flight"
            } else {
                "has not acknowledged the freeze"
            };
            out.push(format!("process {id} ({kind}) {why}"));
        }
        Ok(out)
    }

    /// Steps 2 to 5: holds outbound work and waits for quiescence.
    async fn drain(&self, attempt: Uuid) -> Result<(), RelocationError> {
        let deadline = Instant::now() + self.options.timeout;
        self.mode.refresh().await?;
        self.hooks.close_collab().await;

        // Step 2: queues. The ones already paused are the admin's and stay paused on Cancel.
        let states = self.hooks.queue_states().await.map_err(hook)?;
        let stored = {
            let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx()).await?;
            let row = Self::read(&mut tx, attempt).await?;
            tx.rollback().await?;
            row
        };
        let paused_before: Vec<String> = states
            .iter()
            .filter(|q| q.paused && !stored.by_move.contains(&q.name))
            .map(|q| q.name.clone())
            .collect();
        self.record_queue(attempt, &paused_before, &[]).await?;
        let last = self.options.last_queue.as_str();
        for queue in states.iter().filter(|q| !q.paused && q.name != last) {
            // Recorded first: a crash between the two leaves a queue Cancel resumes harmlessly.
            self.record_queue(attempt, &[], std::slice::from_ref(&queue.name))
                .await?;
            self.hooks.pause_queue(&queue.name).await.map_err(hook)?;
        }
        // Steps 3 and 4: loops and threads.
        self.hooks.freeze_loops().await.map_err(hook)?;
        self.hooks.end_marked_threads().await.map_err(hook)?;
        self.hooks.stop_threads().await.map_err(hook)?;

        // Step 5: the drain. The `privacy` queue is paused last, once no erasure is open.
        let last_state = states.iter().find(|q| q.name == last);
        let mut last_done = last_state.is_none_or(|q| q.paused);
        let mut internal_closed = false;
        loop {
            self.mode.refresh().await?;
            self.hooks.close_collab().await;
            let erasures = self.hooks.open_erasures().await.map_err(hook)?;
            if erasures == 0 && !last_done {
                self.record_queue(attempt, &[], &[last.to_owned()]).await?;
                self.hooks.pause_queue(last).await.map_err(hook)?;
                last_done = true;
            }
            let mut active = Vec::new();
            if erasures > 0 {
                active.push(format!("{erasures} erasure request(s) still open"));
            }
            for kind in self.hooks.running_job_kinds().await.map_err(hook)? {
                active.push(format!("job {kind} is running"));
            }
            if !internal_closed {
                // A runner that is still stopping a sandbox reports through internal admission:
                // it closes only after those reports arrived. After the close nothing is
                // awaited (a late report is refused as before).
                let settling = self.hooks.settling_sandboxes().await.map_err(hook)?;
                if settling > 0 {
                    active.push(format!(
                        "{settling} thread(s) still stopping on their runners"
                    ));
                }
            }
            active.extend(self.busy_processes(attempt).await?);
            if active.is_empty() && last_done {
                // Everything is quiet with internal admission still open (the teardown reports
                // of the suspended threads arrived). Close it, then wait once more until every
                // process saw it closed and is quiet after that.
                if !self.close_internal(attempt).await? {
                    return Ok(());
                }
                internal_closed = true;
                self.mode.refresh().await?;
                continue;
            }
            if Instant::now() >= deadline {
                return Err(RelocationError::NotQuiet(active.join("; ")));
            }
            tokio::time::sleep(self.options.poll).await;
        }
    }

    /// Closes the admission of runner control-plane writes in every process. Returns whether it
    /// was open (a final wait for the processes to see it is then needed).
    async fn close_internal(&self, attempt: Uuid) -> Result<bool, RelocationError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx()).await?;
        let opened = sqlx::query(
            "UPDATE relocation.attempt SET internal_closed_at = now() \
             WHERE id = $1 AND internal_closed_at IS NULL",
        )
        .bind(attempt)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if opened {
            Self::notify(&mut tx).await?;
        }
        tx.commit().await?;
        Ok(opened)
    }

    async fn fail(&self, attempt: Uuid, reason: &str, detail: &str) -> Result<(), RelocationError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx()).await?;
        let row = Self::read(&mut tx, attempt).await?;
        let next = attempt_next(row.state, AttemptEvent::Fail(Step::Freezing), None)?;
        let detail: String = detail.chars().take(2048).collect();
        sqlx::query(
            "UPDATE relocation.attempt SET state = $2, failed_step = 'freezing', \
             internal_closed_at = NULL, \
             failure_reason = $3, failure_detail = $4, updated_at = now(), version = version + 1 \
             WHERE id = $1",
        )
        .bind(attempt)
        .bind(next.as_str())
        .bind(reason)
        .bind(&detail)
        .execute(&mut *tx)
        .await?;
        Self::log(
            &mut tx,
            attempt,
            "freezing",
            "failed",
            serde_json::json!({"reason": reason}),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Step 6: the instance is frozen; the attempt enters `exporting`.
    async fn finish(&self, attempt: Uuid) -> Result<(), RelocationError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx()).await?;
        let row = Self::read(&mut tx, attempt).await?;
        let next = attempt_next(row.state, AttemptEvent::Frozen, None)?;
        sqlx::query(
            "UPDATE relocation.attempt SET state = $2, updated_at = now(), version = version + 1 \
             WHERE id = $1",
        )
        .bind(attempt)
        .bind(next.as_str())
        .execute(&mut *tx)
        .await?;
        Self::log(
            &mut tx,
            attempt,
            "freezing",
            "finished",
            serde_json::json!({"queues_paused": row.by_move.len()}),
        )
        .await?;
        Self::notify(&mut tx).await?;
        tx.commit().await?;
        self.mode.refresh().await?;
        Ok(())
    }

    /// Freezes the instance for `attempt` (a `draft`, a failed freeze, or an interrupted one) and
    /// waits until it is quiet. On success the attempt is `exporting`.
    ///
    /// # Errors
    /// [`RelocationError::NotQuiet`] when the timeout passed (the attempt is then `failed` with
    /// reason `not_quiet`, the mode stays `moving`: Retry or Cancel); a hook or database failure
    /// fails the attempt with reason `freeze_failed`.
    pub async fn freeze(&self, attempt: Uuid) -> Result<(), RelocationError> {
        self.begin(attempt).await?;
        match self.drain(attempt).await {
            Ok(()) => self.finish(attempt).await,
            Err(RelocationError::NotQuiet(detail)) => {
                self.fail(attempt, FailureReason::NOT_QUIET, &detail)
                    .await?;
                Err(RelocationError::NotQuiet(detail))
            }
            Err(error) => {
                if let Err(second) = self
                    .fail(attempt, "freeze_failed", &error.to_string())
                    .await
                {
                    tracing::warn!(%second, "the failed freeze could not be recorded");
                }
                Err(error)
            }
        }
    }

    /// Cancel's undo of steps 1 to 3 (plan D2): the `moving` loops resume, the queues the move
    /// paused resume (never the ones that were paused before), the attempt becomes `cancelled`
    /// and the mode returns to `normal`, which opens the HTTP gate, the consumers and the kind
    /// gate. Threads stay suspended and people resume them.
    ///
    /// # Errors
    /// A refusal when the attempt is past the cutover; a hook or database failure.
    pub async fn unfreeze(&self, attempt: Uuid) -> Result<(), RelocationError> {
        let stored = {
            let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx()).await?;
            let row = Self::read(&mut tx, attempt).await?;
            attempt_next(row.state, AttemptEvent::Cancel, row.failed_step)?;
            tx.rollback().await?;
            row
        };
        if stored.state != AttemptState::Draft {
            self.hooks.unfreeze_loops().await.map_err(hook)?;
            for queue in stored
                .by_move
                .iter()
                .filter(|q| !stored.before.contains(*q))
            {
                self.hooks.resume_queue(queue).await.map_err(hook)?;
            }
        }
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx()).await?;
        let row = Self::read(&mut tx, attempt).await?;
        let next = attempt_next(row.state, AttemptEvent::Cancel, row.failed_step)?;
        sqlx::query(
            "UPDATE relocation.attempt SET state = $2, finished_at = now(), updated_at = now(), \
             target_release_pending = target_receive_id IS NOT NULL, version = version + 1 \
             WHERE id = $1",
        )
        .bind(attempt)
        .bind(next.as_str())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE relocation.instance SET mode = 'normal', updated_at = now() \
             WHERE singleton AND mode = 'moving'",
        )
        .execute(&mut *tx)
        .await?;
        Self::log(
            &mut tx,
            attempt,
            "cancel",
            "cancelled",
            serde_json::json!({"queues_resumed": stored.by_move.len() - stored.by_move.iter().filter(|q| stored.before.contains(*q)).count()}),
        )
        .await?;
        Self::notify(&mut tx).await?;
        tx.commit().await?;
        self.mode.refresh().await?;
        Ok(())
    }
}
