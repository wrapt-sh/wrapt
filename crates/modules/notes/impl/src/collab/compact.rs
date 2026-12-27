//! Compaction (plan D7 "Compaction"): folds old update rows into the document's snapshot.
//!
//! Per document one transaction: `pg_advisory_xact_lock` on `notes.compact:<id>` (overlapping
//! compactors serialize), the snapshot row locked `FOR UPDATE` (an empty one is inserted first
//! when absent), the rows with `seq > upto_seq` that are older than 60 s **and not newer than the
//! projection's `doc_seq`** (attribution reaches the projection first), applied to the snapshot
//! state; the new state (zstd) is written with the new `upto_seq` only when it is greater than the
//! stored one, and exactly the folded rows are deleted. Rows of one document are written only by
//! the leader, one write in flight, so seq order is commit order and nothing below the chosen
//! bound can appear later. Compaction needs no leader and runs in a worker.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, DbError, Tx, TxOptions};
use wrapt_doc_format::yjs;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use yrs::updates::encoder::Encode;
use yrs::{ReadTxn, Transact};

use super::config::{CollabHooks, CommitFault, CommitSite};
use super::loader::{apply_update, unzip};
use crate::SCHEMA;

/// The job kind.
pub const COMPACT_KIND: &str = "notes.compact";

/// Rows younger than this are never folded (D7).
pub const MIN_ROW_AGE: Duration = Duration::from_secs(60);

/// A document with more rows than this is a candidate.
const CANDIDATE_ROWS: i64 = 200;
/// A document with more update bytes than this is a candidate.
const CANDIDATE_BYTES: i64 = 1024 * 1024;
/// A document whose newest row is older than this is a candidate.
const CANDIDATE_IDLE: Duration = Duration::from_secs(10 * 60);

/// What one compaction did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactOutcome {
    /// Rows folded into the snapshot.
    pub folded: usize,
    /// The snapshot's `upto_seq` afterwards.
    pub upto_seq: i64,
}

/// Why a compaction failed.
#[derive(Debug, thiserror::Error)]
pub enum CompactError {
    /// The note does not exist.
    #[error("no such note")]
    NotFound,
    /// Stored bytes are not a valid document.
    #[error("the stored document is corrupt: {0}")]
    Corrupt(String),
    /// The database failed (or the commit was refused by a test).
    #[error("database error: {0}")]
    Db(String),
}

impl From<DbError> for CompactError {
    fn from(error: DbError) -> Self {
        Self::Db(error.to_string())
    }
}

impl From<sqlx::Error> for CompactError {
    fn from(error: sqlx::Error) -> Self {
        if matches!(&error, sqlx::Error::Database(e) if e.code().as_deref() == Some("23503")) {
            Self::NotFound
        } else {
            Self::Db(error.to_string())
        }
    }
}

fn cutoff(clock: &Arc<dyn Clock>, age: Duration) -> Timestamp {
    let now = clock.now();
    jiff::SignedDuration::try_from(age)
        .ok()
        .and_then(|age| now.as_jiff().checked_sub(age).ok())
        .map_or(now, Timestamp::from_jiff)
}

/// Compacts one document (see the module documentation). `min_age` is [`MIN_ROW_AGE`] in
/// production.
///
/// # Errors
/// [`CompactError`].
pub async fn compact_note(
    db: &Db,
    clock: &Arc<dyn Clock>,
    hooks: Option<&Arc<dyn CollabHooks>>,
    note: Uuid,
    min_age: Duration,
) -> Result<CompactOutcome, CompactError> {
    compact_inner(db, clock, hooks, note, min_age, false).await
}

/// [`compact_note`] for privacy maintenance (the forced compaction after a redaction): its
/// transaction is exempt from the purge fence, so old update bytes that name an erased person
/// leave the store even while a failed purge keeps the fence set.
///
/// # Errors
/// [`CompactError`].
pub(crate) async fn compact_note_exempt(
    db: &Db,
    clock: &Arc<dyn Clock>,
    hooks: Option<&Arc<dyn CollabHooks>>,
    note: Uuid,
    min_age: Duration,
) -> Result<CompactOutcome, CompactError> {
    compact_inner(db, clock, hooks, note, min_age, true).await
}

async fn compact_inner(
    db: &Db,
    clock: &Arc<dyn Clock>,
    hooks: Option<&Arc<dyn CollabHooks>>,
    note: Uuid,
    min_age: Duration,
    exempt: bool,
) -> Result<CompactOutcome, CompactError> {
    let cx = Ctx::system("notes.compact", Arc::clone(clock));
    let mut tx = Tx::begin_with(
        db,
        SCHEMA,
        &cx,
        TxOptions {
            statement_timeout: Some(Duration::from_secs(120)),
        },
    )
    .await?;
    if exempt {
        crate::fence::exempt(&mut tx).await?;
    }
    let key = note.to_string();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('notes.compact:' || $1, 0))")
        .bind(&key)
        .execute(&mut *tx)
        .await?;
    if let Some(hooks) = hooks {
        hooks.after_compact_lock(note).await;
    }
    sqlx::query(
        "INSERT INTO notes.doc_snapshot (note_id, upto_seq, state, state_vector, created_at)
         VALUES ($1, 0, ''::bytea, ''::bytea, $2)
         ON CONFLICT (note_id) DO NOTHING",
    )
    .bind(note)
    .bind(clock.now())
    .execute(&mut *tx)
    .await?;
    let snapshot =
        sqlx::query("SELECT upto_seq, state FROM notes.doc_snapshot WHERE note_id = $1 FOR UPDATE")
            .bind(note)
            .fetch_one(&mut *tx)
            .await?;
    let upto: i64 = snapshot.try_get("upto_seq")?;
    let stored: Vec<u8> = snapshot.try_get("state")?;
    let projected: Option<i64> =
        sqlx::query_scalar("SELECT doc_seq FROM notes.projection WHERE note_id = $1")
            .bind(note)
            .fetch_optional(&mut *tx)
            .await?;
    let bound = projected.unwrap_or(0);
    let old = cutoff(clock, min_age);
    let rows = sqlx::query(
        "SELECT seq, update FROM notes.doc_update
         WHERE note_id = $1 AND seq > $2 AND seq <= $3 AND created_at <= $4
           AND seq < COALESCE(
                (SELECT min(seq) FROM notes.doc_update
                 WHERE note_id = $1 AND seq > $2 AND created_at > $4),
                9223372036854775807)
         ORDER BY seq",
    )
    .bind(note)
    .bind(upto)
    .bind(bound)
    .bind(old)
    .fetch_all(&mut *tx)
    .await?;
    let Some(last) = rows.last() else {
        tx.rollback().await?;
        return Ok(CompactOutcome {
            folded: 0,
            upto_seq: upto,
        });
    };
    let new_upto: i64 = last.try_get("seq")?;
    let doc = yjs::new_doc(None);
    if !stored.is_empty() {
        let state = unzip(&stored).map_err(|e| CompactError::Corrupt(e.to_string()))?;
        apply_update(&doc, &state).map_err(CompactError::Corrupt)?;
    }
    let mut seqs = Vec::with_capacity(rows.len());
    for row in &rows {
        let seq: i64 = row.try_get("seq")?;
        let bytes: Vec<u8> = row.try_get("update")?;
        apply_update(&doc, &bytes).map_err(CompactError::Corrupt)?;
        seqs.push(seq);
    }
    let state = zstd::bulk::compress(&yjs::encode_state(&doc), 3)
        .map_err(|e| CompactError::Db(e.to_string()))?;
    let state_vector = doc.transact().state_vector().encode_v1();
    let written = sqlx::query(
        "UPDATE notes.doc_snapshot SET upto_seq = $2, state = $3, state_vector = $4, created_at = $5
         WHERE note_id = $1 AND upto_seq < $2",
    )
    .bind(note)
    .bind(new_upto)
    .bind(&state)
    .bind(&state_vector)
    .bind(clock.now())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if written != 1 {
        // The snapshot is already further; never lower it.
        tx.rollback().await?;
        return Ok(CompactOutcome {
            folded: 0,
            upto_seq: upto,
        });
    }
    sqlx::query("DELETE FROM notes.doc_update WHERE note_id = $1 AND seq = ANY($2)")
        .bind(note)
        .bind(&seqs)
        .execute(&mut *tx)
        .await?;
    let mut fault = CommitFault::None;
    if let Some(hooks) = hooks {
        hooks.before_commit(CommitSite::Compaction, note).await;
        fault = hooks.commit_fault(CommitSite::Compaction, note);
    }
    if fault == CommitFault::FailBeforeCommit {
        tx.rollback().await?;
        return Err(CompactError::Db("commit refused by a test".to_owned()));
    }
    tx.commit().await?;
    Ok(CompactOutcome {
        folded: seqs.len(),
        upto_seq: new_upto,
    })
}

/// Documents worth compacting: more than 200 rows after the snapshot, more than 1 MB of updates,
/// or a newest row older than 10 minutes.
///
/// # Errors
/// [`CompactError::Db`].
pub async fn candidates(
    db: &Db,
    clock: &Arc<dyn Clock>,
    limit: i64,
) -> Result<Vec<Uuid>, CompactError> {
    let cx = Ctx::system("notes.compact", Arc::clone(clock));
    let mut tx = Tx::begin(db, SCHEMA, &cx).await?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT u.note_id FROM notes.doc_update u
         LEFT JOIN notes.doc_snapshot s ON s.note_id = u.note_id
         WHERE u.seq > COALESCE(s.upto_seq, 0)
         GROUP BY u.note_id
         HAVING count(*) > $1 OR sum(octet_length(u.update)) > $2 OR max(u.created_at) < $3
         LIMIT $4",
    )
    .bind(CANDIDATE_ROWS)
    .bind(CANDIDATE_BYTES)
    .bind(cutoff(clock, CANDIDATE_IDLE))
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(ids)
}

struct Compact {
    clock: Arc<dyn Clock>,
}

impl JobHandler for Compact {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let ids = candidates(cx.db(), &self.clock, 200)
                .await
                .map_err(|_| JobError::retryable("the compaction candidates cannot be read"))?;
            let (mut done, mut failed) = (0_usize, 0_usize);
            for id in &ids {
                match compact_note(cx.db(), &self.clock, None, *id, MIN_ROW_AGE).await {
                    Ok(outcome) => done += outcome.folded,
                    Err(error) => {
                        failed += 1;
                        tracing::warn!(note = %id, %error, "a document could not be compacted");
                    }
                }
            }
            tracing::info!(
                candidates = ids.len(),
                rows = done,
                failed,
                "notes.compact finished"
            );
            if failed > 0 && failed == ids.len() {
                return Err(JobError::retryable("no candidate could be compacted"));
            }
            Ok(())
        })
    }
}

/// The `notes.compact` kind and its handler (maintenance queue).
#[must_use]
pub fn compact_job(clock: Arc<dyn Clock>) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: COMPACT_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Compact { clock }),
    )
}

/// Every five minutes, never overlapping.
#[must_use]
pub fn compact_schedule() -> StaticSchedule {
    StaticSchedule {
        name: COMPACT_KIND,
        cron: "*/5 * * * *",
        timezone: "UTC",
        kind: COMPACT_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}
