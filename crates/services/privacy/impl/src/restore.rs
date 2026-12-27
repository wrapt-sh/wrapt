//! Restoring tombstones after a database restore (plan D10). The ledger outside
//! Postgres survives a restore; this loads it back and re-applies every erasure the restored
//! database does not show as completed, using the sealed replay records (which keep the complete
//! selectors for 40 days, longer than any backup).

use serde::Deserialize;
use uuid::Uuid;
use wrapt_core::principal::SYSTEM_USER_ID;
use wrapt_core::time::Timestamp;
use wrapt_privacy_api::{
    EraseMode, RequestStatus, RestoreReport, RestoreTask, SubjectIdentifiers, SubjectKind,
};

use crate::error::{AdminResult, PrivacyAdminError};
use crate::fanout::TaskOutcome;
use crate::requests::DEADLINE_DAYS;
use crate::rows::{from_hex, plus_days};
use crate::seal;
use crate::service::Privacy;
use crate::store::StoreBucket;

/// Inline attempts per task: a restore has no job backoff to lean on.
const INLINE_ATTEMPTS: u32 = 3;

#[derive(Debug, Deserialize)]
struct HashEntry {
    kind: String,
    hash_hex: String,
}

#[derive(Debug, Deserialize)]
struct TombstoneFile {
    request_id: Uuid,
    erased_at: Timestamp,
    hashes: Vec<HashEntry>,
}

#[derive(Debug, Deserialize)]
struct ReplayFile {
    request_id: Uuid,
    mode: EraseMode,
    subject_kind: SubjectKind,
    identifiers: SubjectIdentifiers,
}

impl Privacy {
    /// Loads every tombstone object into `privacy.tombstone`, then re-applies every replay
    /// record whose request the database does not show as completed or closed: a new erasure
    /// request (`source = restore`, `reapply_of`, accountable user the system, ledger already
    /// written) whose tasks run **inline**, phase 1 then phase 2, with no worker. A task that is
    /// left `waiting` gets its job enqueued for the workers.
    ///
    /// # Errors
    /// Only a store listing or a database failure; a bad object or a failed task is counted in
    /// [`RestoreReport::failed`].
    pub async fn restore_tombstones(&self) -> AdminResult<RestoreReport> {
        let mut report = RestoreReport::default();
        for key in self
            .0
            .store
            .list(StoreBucket::Ledger, "tombstones/")
            .await?
        {
            match self.load_tombstone_object(&key).await {
                Ok(()) => report.tombstones_loaded += 1,
                Err(error) => {
                    tracing::warn!(%error, "privacy: a tombstone object could not be loaded");
                    report.failed += 1;
                }
            }
        }
        for key in self.0.store.list(StoreBucket::Replay, "replay/").await? {
            match self.reapply(&key, &mut report).await {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(%error, "privacy: a replay record could not be applied");
                    report.failed += 1;
                }
            }
        }
        self.count_unfinished(&mut report).await?;
        Ok(report)
    }

    /// Success is the persisted state: every replay request of this or an earlier restore that
    /// is not completed or closed is unfinished, with its tasks that are not done.
    async fn count_unfinished(&self, report: &mut RestoreReport) -> AdminResult<()> {
        let mut tx = self.read_tx().await?;
        let open: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM privacy.request WHERE source = 'restore' \
             AND status NOT IN ('completed', 'closed', 'rejected')",
        )
        .fetch_one(&mut *tx)
        .await?;
        let tasks: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT t.request_id, t.module, t.status FROM privacy.request_task t \
             JOIN privacy.request r ON r.id = t.request_id \
             WHERE r.source = 'restore' AND r.status NOT IN ('completed', 'closed', 'rejected') \
             AND t.status <> 'done' ORDER BY r.received_at, t.request_id, t.phase, t.module",
        )
        .fetch_all(&mut *tx)
        .await?;
        drop(tx);
        report.unfinished = u64::try_from(open).unwrap_or(0);
        report.unfinished_tasks = tasks
            .into_iter()
            .map(|(request, module, status)| RestoreTask {
                request,
                module,
                status,
            })
            .collect();
        Ok(())
    }

    /// A re-run resumes: tasks that failed earlier get a new attempt budget and the request goes
    /// back to `in_progress`.
    async fn reset_failed(&self, request_id: Uuid) -> AdminResult<()> {
        let now = self.now();
        let mut tx = self.begin(&self.system_cx()).await?;
        sqlx::query(
            "UPDATE privacy.request_task SET status = 'pending', attempts = 0, error = NULL, \
             report = jsonb_set(report, '{gen}', \
               to_jsonb(COALESCE((report->>'gen')::bigint, 0) + 1)), updated_at = $2 \
             WHERE request_id = $1 AND status = 'failed'",
        )
        .bind(request_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE privacy.request SET status = 'in_progress', updated_at = $2 \
             WHERE id = $1 AND status = 'failed'",
        )
        .bind(request_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn load_tombstone_object(&self, key: &str) -> AdminResult<()> {
        let bytes = self
            .0
            .store
            .get(StoreBucket::Ledger, key)
            .await?
            .ok_or(PrivacyAdminError::Internal)?;
        let file: TombstoneFile = serde_json::from_slice(&bytes)?;
        let mut tx = self.begin(&self.system_cx()).await?;
        for entry in &file.hashes {
            let hash = from_hex(&entry.hash_hex).ok_or(PrivacyAdminError::Internal)?;
            if hash.len() != 32 || wrapt_privacy_api::IdentifierKind::parse(&entry.kind).is_none() {
                return Err(PrivacyAdminError::Internal);
            }
            sqlx::query(
                "INSERT INTO privacy.tombstone (id_hash, kind, request_id, erased_at) \
                 VALUES ($1, $2, $3, $4) ON CONFLICT (id_hash) DO NOTHING",
            )
            .bind(&hash[..])
            .bind(&entry.kind)
            .bind(file.request_id)
            .bind(file.erased_at)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn reapply(&self, key: &str, report: &mut RestoreReport) -> AdminResult<()> {
        let sealed = self
            .0
            .store
            .get(StoreBucket::Replay, key)
            .await?
            .ok_or(PrivacyAdminError::Internal)?;
        let plain = seal::open(&self.0.pepper, &sealed).map_err(|_| PrivacyAdminError::Internal)?;
        let replay: ReplayFile = serde_json::from_slice(&plain)?;
        // Requests the database knows about: the original, or an earlier re-application.
        let mut tx = self.read_tx().await?;
        let known: Vec<(Uuid, String, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, status, reapply_of FROM privacy.request WHERE id = $1 OR reapply_of = $1",
        )
        .bind(replay.request_id)
        .fetch_all(&mut *tx)
        .await?;
        drop(tx);
        if known.iter().any(|(_, status, _)| {
            matches!(
                RequestStatus::parse(status),
                Some(RequestStatus::Completed | RequestStatus::Closed)
            )
        }) {
            report.replays_skipped += 1;
            return Ok(());
        }
        let request_id = match known
            .iter()
            .find(|(_, _, of)| *of == Some(replay.request_id))
        {
            Some((id, _, _)) => *id,
            None => self.create_reapply(&replay).await?,
        };
        report.replays_applied += 1;
        self.reset_failed(request_id).await?;
        self.run_inline(request_id, report).await
    }

    async fn create_reapply(&self, replay: &ReplayFile) -> AdminResult<Uuid> {
        let now = self.now();
        let subject_id = Uuid::now_v7();
        let request_id = Uuid::now_v7();
        let mut identifiers = replay.identifiers.normalized();
        identifiers.kind = replay.subject_kind;
        let system = SYSTEM_USER_ID.as_uuid();
        let mut tx = self.begin(&self.system_cx()).await?;
        sqlx::query(
            "INSERT INTO privacy.subject (id, kind, identifiers, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $4)",
        )
        .bind(subject_id)
        .bind(replay.subject_kind.as_str())
        .bind(serde_json::to_value(&identifiers)?)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO privacy.request (id, type, erase_mode, subject_id, source, status, \
             received_at, due_at, notes, created_by, verified_by, verified_at, ledger_written_at, \
             reapply_of, created_at, updated_at) \
             VALUES ($1, 'erasure', $2, $3, 'restore', 'in_progress', $4, $5, NULL, $6, $6, $4, \
             $4, $7, $4, $4)",
        )
        .bind(request_id)
        .bind(replay.mode.as_str())
        .bind(subject_id)
        .bind(now)
        .bind(plus_days(now, DEADLINE_DAYS)?)
        .bind(system)
        .bind(replay.request_id)
        .execute(&mut *tx)
        .await?;
        self.create_tasks(&mut tx, request_id, now).await?;
        tx.commit().await?;
        Ok(request_id)
    }

    /// Runs every task of a request that is not done inline: phase 1, then phase 2 once phase 1
    /// is done. A task left `waiting` is handed to the workers.
    async fn run_inline(&self, request_id: Uuid, report: &mut RestoreReport) -> AdminResult<()> {
        for phase in [1i32, 2] {
            let plan = self.task_plan(request_id).await?;
            if phase == 2 && plan.iter().any(|(_, p, s)| *p == 1 && s != "done") {
                break;
            }
            for (module, p, status) in plan {
                if p != phase || status == "done" {
                    continue;
                }
                let mut attempt = 1;
                loop {
                    let outcome = self
                        .execute_task(request_id, &module, attempt, INLINE_ATTEMPTS)
                        .await?;
                    match outcome {
                        TaskOutcome::Done | TaskOutcome::Skipped => break,
                        TaskOutcome::Waiting => {
                            // The workers pick it up (they snooze until the cleanup confirms).
                            self.enqueue_waiting(request_id, &module, report).await;
                            break;
                        }
                        TaskOutcome::Retry => attempt += 1,
                        TaskOutcome::Failed => {
                            report.failed += 1;
                            break;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn enqueue_waiting(&self, request_id: Uuid, module: &str, report: &mut RestoreReport) {
        let result = async {
            let generation = self
                .load_task(request_id, module)
                .await?
                .map_or(0, |t| t.generation());
            let mut tx = self.begin(&self.system_cx()).await?;
            self.enqueue_task_public(&mut tx, request_id, module, generation)
                .await?;
            tx.commit().await?;
            AdminResult::Ok(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, "privacy: a waiting task could not be handed to the workers");
            report.failed += 1;
        }
    }
}

impl Privacy {
    /// The move's key probe (OV4f plan D5): opens one sealed replay record with the pepper this
    /// instance was built with. `Empty` when the replay bucket holds no record; `Failed` (naming
    /// the store, never a value) when one exists and the pepper does not open it.
    ///
    /// # Errors
    /// The object store failed.
    pub async fn probe_replay(&self) -> AdminResult<wrapt_core::KeyProbe> {
        use wrapt_core::KeyProbe;
        let Some(key) = self
            .0
            .store
            .list(StoreBucket::Replay, "replay/")
            .await?
            .into_iter()
            .min()
        else {
            return Ok(KeyProbe::Empty);
        };
        let sealed = self
            .0
            .store
            .get(StoreBucket::Replay, &key)
            .await?
            .ok_or(PrivacyAdminError::Internal)?;
        Ok(match seal::open(&self.0.pepper, &sealed) {
            Ok(_) => KeyProbe::Ok,
            Err(_) => KeyProbe::Failed(
                "privacy.replay cannot be opened with the configured pepper".to_owned(),
            ),
        })
    }
}
