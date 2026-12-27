//! The `files.sweep` job (plan D12): expires abandoned uploads, settles crashed completion
//! attempts and drains the cleanup ledger.
//!
//! **No database transaction is open while a store call runs** (the pool's idle-in-transaction
//! timeout is 30 s and store calls may take 120 s): every phase reads or locks in a short
//! transaction, talks to the store with none open, and records the result in another. Batches
//! are 100 rows; the locking statements use `FOR UPDATE SKIP LOCKED`, so overlapping runs and
//! concurrent users of a row (a completion, a legal hold) never wait for each other.
//!
//! The job is idempotent: a crash anywhere leaves the ledger rows (or the pending upload) that
//! the next run finishes. It emits no event: nothing it removes was ever visible, or it was
//! already removed by a user or an erasure.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::{HasErrorCode, Timestamp};
use wrapt_db::Tx;
use wrapt_files_api::FilesError;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::SCHEMA;
use crate::config::FilesConfig;
use crate::repo::{self, Reason};
use crate::store::{ObjectStore, StoreError};
use crate::{FilesDeps, error};

/// The job kind and the schedule's name.
pub const KIND: &str = "files.sweep";
/// The queue the sweep runs on.
const QUEUE: &str = "maintenance";
/// A pending media row nobody works on is a tombstone after this long (24 h).
const PENDING_MEDIA_TTL_S: u64 = 24 * 3600;
/// Rows per batch of every phase.
const BATCH: i64 = 100;

/// A ledger row (`files.cleanup`).
#[derive(Debug, Clone, FromRow)]
struct Entry {
    bucket: String,
    key: String,
    object_id: Option<Uuid>,
    multipart_id: Option<String>,
    not_before: Timestamp,
    reason: String,
}

/// An expired upload: the object row and the upload's multipart id.
#[derive(Debug, Clone, FromRow)]
struct Expired {
    id: Uuid,
    bucket: String,
    key: String,
    multipart_id: Option<String>,
}

/// An open ingest attempt that is stale.
#[derive(Debug, Clone, FromRow)]
struct StaleIngest {
    id: Uuid,
    bucket: String,
    key: String,
    upload_id: String,
}

/// An ingest attempt the sweep aborted.
#[derive(Debug, Clone, FromRow)]
struct StaleIngestDone {
    object_id: Uuid,
    bucket: String,
    key: String,
    upload_id: String,
}

/// What a content entry's object row says.
#[derive(Debug, Clone, FromRow)]
struct Content {
    key: String,
    status: String,
    legal_hold: bool,
    purge_claimed_at: Option<Timestamp>,
}

/// How draining one entry ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drained {
    /// The store confirmed the delete (or the entry was dropped on purpose) and the row is gone.
    Done,
    /// The entry stays for the next run (an upload that is still alive after its abort).
    Later,
    /// A store call failed; the entry stays.
    Failed,
}

struct Sweep {
    store: Arc<dyn ObjectStore>,
    config: Arc<FilesConfig>,
}

fn job(error: &FilesError) -> JobError {
    JobError::retryable(error.to_string())
}

fn db(error: &wrapt_db::DbError) -> JobError {
    JobError::retryable(format!("database error: {:?}", error.error_code()))
}

fn minus(ts: Timestamp, secs: u64) -> Timestamp {
    let secs = i64::try_from(secs).unwrap_or(i64::MAX / 4);
    Timestamp::from_jiff(
        ts.as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(secs))
            .unwrap_or(jiff::Timestamp::MIN),
    )
}

fn plus(ts: Timestamp, secs: u64) -> Timestamp {
    let secs = i64::try_from(secs).unwrap_or(i64::MAX / 4);
    Timestamp::from_jiff(
        ts.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap_or(jiff::Timestamp::MAX),
    )
}

impl Sweep {
    async fn begin(jc: &JobCtx) -> Result<Tx, JobError> {
        Tx::begin(jc.db(), SCHEMA, jc.cx())
            .await
            .map_err(|e| db(&e))
    }

    async fn commit(tx: Tx) -> Result<(), JobError> {
        tx.commit().await.map_err(|e| db(&e))
    }

    fn check_cancelled(jc: &JobCtx) -> Result<(), JobError> {
        if jc.cancelled().is_cancelled() {
            Err(JobError::Cancelled)
        } else {
            Ok(())
        }
    }

    // ------------------------------------------------------------------ phase 1

    /// Phase 1: pending uploads whose last URL has expired become tombstones; their keys go to
    /// the ledger (after `settle`, because a client's write may still be in flight).
    async fn expire_uploads(&self, jc: &JobCtx, now: Timestamp) -> Result<u64, JobError> {
        let not_before = plus(now, self.config.settle_s);
        let mut after = Uuid::nil();
        let mut expired = 0u64;
        loop {
            Self::check_cancelled(jc)?;
            // A: the candidates (no lock, no store call).
            let mut tx = Self::begin(jc).await?;
            let candidates: Vec<Expired> = sqlx::query_as(
                "SELECT o.id, o.bucket, o.key, u.multipart_id FROM files.object o \
                 JOIN files.upload u ON u.object_id = o.id \
                 WHERE o.status = 'pending' AND u.expires_at <= $1 AND o.id > $2 \
                 ORDER BY o.id LIMIT $3",
            )
            .bind(now)
            .bind(after)
            .bind(BATCH)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| job(&error::sql(e)))?;
            Self::commit(tx).await?;
            let Some(last) = candidates.last() else {
                return Ok(expired);
            };
            after = last.id;
            let full = candidates.len() as i64 == BATCH;

            // B: abort the multipart uploads, with no transaction open. A failure is not fatal:
            // the ledger entry aborts again until the store no longer knows the upload.
            for c in &candidates {
                if let Some(upload) = &c.multipart_id
                    && let Err(e) = self.store.abort_multipart(&c.bucket, &c.key, upload).await
                {
                    tracing::warn!(error = %e, "files.sweep: an abort failed; the ledger will retry");
                }
            }

            // C: lock, re-check and apply.
            let ids: Vec<Uuid> = candidates.iter().map(|c| c.id).collect();
            let mut tx = Self::begin(jc).await?;
            let locked: Vec<Expired> = sqlx::query_as(
                "SELECT o.id, o.bucket, o.key, u.multipart_id FROM files.object o \
                 JOIN files.upload u ON u.object_id = o.id \
                 WHERE o.id = ANY($1) AND o.status = 'pending' AND u.expires_at <= $2 \
                 ORDER BY o.id FOR UPDATE OF o SKIP LOCKED",
            )
            .bind(&ids)
            .bind(now)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| job(&error::sql(e)))?;
            for row in &locked {
                repo::ledger_insert(
                    &mut tx,
                    &row.bucket,
                    &row.key,
                    Some(row.id),
                    row.multipart_id.as_deref(),
                    not_before,
                    Reason::Expired,
                )
                .await
                .map_err(|e| job(&e))?;
                repo::tombstone(&mut tx, row.id, now)
                    .await
                    .map_err(|e| job(&e))?;
                repo::delete_upload(&mut tx, row.id)
                    .await
                    .map_err(|e| job(&e))?;
            }
            Self::commit(tx).await?;
            expired += locked.len() as u64;
            if !full {
                return Ok(expired);
            }
        }
    }

    // ------------------------------------------------------------------ phase 2

    /// Phase 2: completion attempts older than `settle` move to the ledger.
    async fn settle_attempts(&self, jc: &JobCtx, now: Timestamp) -> Result<u64, JobError> {
        let cutoff = minus(now, self.config.settle_s);
        let mut settled = 0u64;
        loop {
            Self::check_cancelled(jc)?;
            let mut tx = Self::begin(jc).await?;
            let moved = sqlx::query(
                "WITH due AS (SELECT id FROM files.attempt WHERE started_at <= $1 \
                              ORDER BY started_at, id LIMIT $3 FOR UPDATE SKIP LOCKED), \
                      gone AS (DELETE FROM files.attempt a USING due WHERE a.id = due.id \
                               RETURNING a.bucket, a.key, a.object_id) \
                 INSERT INTO files.cleanup (bucket, key, object_id, multipart_id, not_before, reason) \
                 SELECT bucket, key, object_id, NULL, $2, 'superseded' FROM gone \
                 ON CONFLICT (bucket, key) DO UPDATE SET \
                   not_before = GREATEST(files.cleanup.not_before, EXCLUDED.not_before)",
            )
            .bind(cutoff)
            .bind(now)
            .bind(BATCH)
            .execute(&mut *tx)
            .await
            .map_err(|e| job(&error::sql(e)))?
            .rows_affected();
            Self::commit(tx).await?;
            settled += moved;
            if (moved as i64) < BATCH {
                return Ok(settled);
            }
        }
    }

    // ------------------------------------------------------------------ ingest phases

    /// Open server-side ingest attempts older than `ingest_ttl_s`: the multipart upload is
    /// aborted, the attempt's key goes to the ledger (which aborts again until the store no
    /// longer knows the upload) and the attempt is `aborted`. A late publication finds it so and
    /// retires its own key.
    async fn abort_stale_ingests(&self, jc: &JobCtx, now: Timestamp) -> Result<u64, JobError> {
        let cutoff = minus(now, self.config.ingest_ttl_s);
        let mut after = Uuid::nil();
        let mut aborted = 0u64;
        loop {
            Self::check_cancelled(jc)?;
            let mut tx = Self::begin(jc).await?;
            let candidates: Vec<StaleIngest> = sqlx::query_as(
                "SELECT id, bucket, key, upload_id FROM files.ingest_attempt \
                 WHERE state = 'open' AND created_at <= $1 AND id > $2 ORDER BY id LIMIT $3",
            )
            .bind(cutoff)
            .bind(after)
            .bind(BATCH)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| job(&error::sql(e)))?;
            Self::commit(tx).await?;
            let Some(last) = candidates.last() else {
                return Ok(aborted);
            };
            after = last.id;
            let full = candidates.len() as i64 == BATCH;
            for c in &candidates {
                if let Err(e) = self
                    .store
                    .abort_multipart(&c.bucket, &c.key, &c.upload_id)
                    .await
                {
                    tracing::warn!(error = %e, "files.sweep: an abort failed; the ledger will retry");
                }
            }
            let ids: Vec<Uuid> = candidates.iter().map(|c| c.id).collect();
            let mut tx = Self::begin(jc).await?;
            let done: Vec<StaleIngestDone> = sqlx::query_as(
                "WITH due AS (SELECT id FROM files.ingest_attempt \
                              WHERE id = ANY($1) AND state = 'open' AND created_at <= $3 \
                              ORDER BY id FOR UPDATE SKIP LOCKED) \
                 UPDATE files.ingest_attempt a SET state = 'aborted', updated_at = $2 \
                 FROM due WHERE a.id = due.id \
                 RETURNING a.object_id, a.bucket, a.key, a.upload_id",
            )
            .bind(&ids)
            .bind(now)
            .bind(cutoff)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| job(&error::sql(e)))?;
            for d in &done {
                repo::ledger_insert(
                    &mut tx,
                    &d.bucket,
                    &d.key,
                    Some(d.object_id),
                    Some(&d.upload_id),
                    now,
                    Reason::Superseded,
                )
                .await
                .map_err(|e| job(&e))?;
            }
            Self::commit(tx).await?;
            aborted += done.len() as u64;
            if !full {
                return Ok(aborted);
            }
        }
    }

    /// Pending media rows untouched for 24 hours and without an open attempt become tombstones
    /// (their attempts' keys are already in the ledger, and the row never had bytes of its own).
    async fn expire_pending_media(&self, jc: &JobCtx, now: Timestamp) -> Result<u64, JobError> {
        let cutoff = minus(now, PENDING_MEDIA_TTL_S);
        let mut expired = 0u64;
        loop {
            Self::check_cancelled(jc)?;
            let mut tx = Self::begin(jc).await?;
            let done = sqlx::query(
                "UPDATE files.object SET status = 'deleted', deleted_at = $2, updated_at = $2 \
                 WHERE id IN (SELECT o.id FROM files.object o \
                              WHERE o.purpose = 'media' AND o.status = 'pending' \
                                AND o.updated_at <= $1 \
                                AND NOT EXISTS (SELECT 1 FROM files.ingest_attempt a \
                                                WHERE a.object_id = o.id AND a.state = 'open') \
                              ORDER BY o.id LIMIT $3 FOR UPDATE OF o SKIP LOCKED)",
            )
            .bind(cutoff)
            .bind(now)
            .bind(BATCH)
            .execute(&mut *tx)
            .await
            .map_err(|e| job(&error::sql(e)))?
            .rows_affected();
            Self::commit(tx).await?;
            expired += done;
            if (done as i64) < BATCH {
                return Ok(expired);
            }
        }
    }

    // ------------------------------------------------------------------ phase 3

    /// Phase 3: deletes the keys of every due ledger entry. Returns how many entries failed.
    async fn drain(&self, jc: &JobCtx, now: Timestamp) -> Result<u32, JobError> {
        let mut failures = 0u32;
        let mut cursor: Option<(String, String)> = None;
        loop {
            Self::check_cancelled(jc)?;
            let (after_bucket, after_key) = cursor.clone().unwrap_or_default();
            let mut tx = Self::begin(jc).await?;
            let batch: Vec<Entry> = sqlx::query_as(
                "SELECT bucket, key, object_id, multipart_id, not_before, reason \
                 FROM files.cleanup WHERE not_before <= $1 AND (bucket, key) > ($2, $3) \
                 ORDER BY bucket, key LIMIT $4 FOR UPDATE SKIP LOCKED",
            )
            .bind(now)
            .bind(&after_bucket)
            .bind(&after_key)
            .bind(BATCH)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| job(&error::sql(e)))?;
            // The locks end here: no transaction is open while the store is called.
            Self::commit(tx).await?;
            let Some(last) = batch.last() else {
                return Ok(failures);
            };
            cursor = Some((last.bucket.clone(), last.key.clone()));
            let full = batch.len() as i64 == BATCH;
            for entry in &batch {
                Self::check_cancelled(jc)?;
                if self.drain_entry(jc, entry, now).await? == Drained::Failed {
                    failures += 1;
                }
            }
            if !full {
                return Ok(failures);
            }
        }
    }

    async fn drain_entry(
        &self,
        jc: &JobCtx,
        entry: &Entry,
        now: Timestamp,
    ) -> Result<Drained, JobError> {
        if let Some(upload) = &entry.multipart_id {
            return self.drain_multipart(jc, entry, upload, now).await;
        }
        let is_content = matches!(entry.reason.as_str(), "deleted" | "erased");
        if is_content && let Some(object_id) = entry.object_id {
            // Content entries go through the durable purge claim.
            if let Some(done) = self.drain_content(jc, entry, object_id, now).await? {
                return Ok(done);
            }
        }
        match crate::store::delete_key_or_prefix(self.store.as_ref(), &entry.bucket, &entry.key)
            .await
        {
            Ok(_) => {
                self.finish(jc, entry, now).await?;
                Ok(Drained::Done)
            }
            Err(e) => {
                Self::warn(&e);
                Ok(Drained::Failed)
            }
        }
    }

    fn warn(error: &StoreError) {
        tracing::warn!(error = %error, "files.sweep: a store call failed; the entry stays in the ledger");
    }

    /// A multipart key: abort again, then list parts until the store no longer knows the upload
    /// (a part upload in progress can succeed after an abort), then delete the key.
    async fn drain_multipart(
        &self,
        jc: &JobCtx,
        entry: &Entry,
        upload: &str,
        now: Timestamp,
    ) -> Result<Drained, JobError> {
        if let Err(e) = self
            .store
            .abort_multipart(&entry.bucket, &entry.key, upload)
            .await
        {
            Self::warn(&e);
            return Ok(Drained::Failed);
        }
        match self
            .store
            .list_parts(&entry.bucket, &entry.key, upload)
            .await
        {
            Err(StoreError::NoSuchUpload) => {}
            Ok(_) => return Ok(Drained::Later),
            Err(e) => {
                Self::warn(&e);
                return Ok(Drained::Failed);
            }
        }
        match crate::store::delete_key_or_prefix(self.store.as_ref(), &entry.bucket, &entry.key)
            .await
        {
            Ok(_) => {
                self.finish(jc, entry, now).await?;
                Ok(Drained::Done)
            }
            Err(e) => {
                Self::warn(&e);
                Ok(Drained::Failed)
            }
        }
    }

    /// The durable purge claim of a content entry. `None` means "not a content entry after
    /// all" (the object's key moved on): the caller treats it like any other entry.
    async fn drain_content(
        &self,
        jc: &JobCtx,
        entry: &Entry,
        object_id: Uuid,
        now: Timestamp,
    ) -> Result<Option<Drained>, JobError> {
        // (a) A short transaction locks the object: a hold wins, otherwise the claim commits.
        let mut tx = Self::begin(jc).await?;
        let object: Option<Content> = sqlx::query_as(
            "SELECT key, status, legal_hold, purge_claimed_at FROM files.object \
             WHERE id = $1 FOR UPDATE",
        )
        .bind(object_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| job(&error::sql(e)))?;
        let Some(object) = object.filter(|o| o.key == entry.key) else {
            Self::commit(tx).await?;
            return Ok(None);
        };
        if object.legal_hold || object.status != "deleted" {
            // The hold wins (`expire` schedules the file again after the release); a live file is
            // never purged by a stale entry.
            Self::drop_entry(&mut tx, entry).await?;
            Self::commit(tx).await?;
            return Ok(Some(Drained::Done));
        }
        if object.purge_claimed_at.is_none() {
            sqlx::query("UPDATE files.object SET purge_claimed_at = $2 WHERE id = $1")
                .bind(object_id)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(|e| job(&error::sql(e)))?;
        }
        Self::commit(tx).await?;

        // (b) Every version is deleted, outside any transaction; a failure or a crash leaves the
        // claim and the ledger row for the next run.
        if let Err(e) =
            crate::store::delete_key_or_prefix(self.store.as_ref(), &entry.bucket, &entry.key).await
        {
            Self::warn(&e);
            return Ok(Some(Drained::Failed));
        }

        // (c) The store confirmed: record it and drop the entry.
        self.finish(jc, entry, now).await?;
        Ok(Some(Drained::Done))
    }

    async fn drop_entry(tx: &mut Tx, entry: &Entry) -> Result<(), JobError> {
        // Only the row that was read: a later `not_before` (a key tracked again) stays.
        sqlx::query("DELETE FROM files.cleanup WHERE bucket = $1 AND key = $2 AND not_before = $3")
            .bind(&entry.bucket)
            .bind(&entry.key)
            .bind(entry.not_before)
            .execute(&mut **tx)
            .await
            .map_err(|e| job(&error::sql(e)))?;
        Ok(())
    }

    /// After the store confirmed the delete: `purged_at` when the key is the published bytes of
    /// a file whose purge was claimed, then the ledger row.
    async fn finish(&self, jc: &JobCtx, entry: &Entry, now: Timestamp) -> Result<(), JobError> {
        let mut tx = Self::begin(jc).await?;
        if let Some(object_id) = entry.object_id {
            sqlx::query(
                "UPDATE files.object SET purged_at = COALESCE(purged_at, $3) \
                 WHERE id = $1 AND key = $2 AND purge_claimed_at IS NOT NULL",
            )
            .bind(object_id)
            .bind(&entry.key)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(|e| job(&error::sql(e)))?;
        }
        Self::drop_entry(&mut tx, entry).await?;
        Self::commit(tx).await
    }
}

impl JobHandler for Sweep {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let now = cx.cx().now();
            let ingests = self.abort_stale_ingests(cx, now).await?;
            let media = self.expire_pending_media(cx, now).await?;
            let expired = self.expire_uploads(cx, now).await?;
            let settled = self.settle_attempts(cx, now).await?;
            let failures = self.drain(cx, now).await?;
            tracing::info!(
                expired,
                settled,
                ingests,
                media,
                failures,
                "files.sweep finished"
            );
            if failures > 0 {
                return Err(JobError::retryable(format!(
                    "{failures} ledger entries could not be deleted; the ledger keeps them"
                )));
            }
            Ok(())
        })
    }
}

/// The kind and its handler. The handler runs as the system and opens its transactions in
/// schema `files`.
#[must_use]
pub fn sweep_job(deps: FilesDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Sweep {
            store: deps.store,
            config: deps.config,
        }),
    )
}

/// Every 10 minutes (UTC), once after a missed fire, never overlapping.
#[must_use]
pub fn sweep_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "*/10 * * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
