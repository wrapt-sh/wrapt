//! The `meetings.recordings_sweep` job (plan D9, D4b, D5, D8, D10): every 30 minutes it brings
//! recordings that missed an event or a state change back on track.
//!
//! Steps, each bounded to 200 rows per run:
//! 1. pay the Files purges that are owed;
//! 2. purge files that were published in Files but never linked, from the ingest ledger
//!    (`recording_ingest`);
//! 3. place `unmatched` recordings whose calendar meeting has appeared and enqueue their fetch;
//! 4. delete `unmatched` recordings first seen more than `meetings.recordings.unmatched_days`
//!    ago (their sources go with them);
//! 5. enqueue the fetch of `discovered` recordings and of `fetching` ones (a job that still
//!    exists is not duplicated: the unique key holds while it is pending or running);
//! 6. bring back recordings that were skipped, or purged for `meeting_ineligible`, whose
//!    meeting is eligible again: a new generation, so a new Files identity;
//! 7. write the consent rows still missing for stored recordings;
//! 8. (CC3) end the playback grants that are owed revocation, resolve the open `package` ledger
//!    entries, queue packaging for stored recordings that wait for it (hourly while the toolchain
//!    is missing) and delete the raw originals seven days after their package became ready.
//!    Every system purge asks Privacy for holds first.
//! 9. (CC3 G4) tell Tasks what purges still owe it and queue task restrictions still owed.
//!
//! Merges are not the sweep's job: recordings move in the merge transaction (D3a).

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_files_api::FilesError;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Jobs, Misfire, Overlap, StaticSchedule};

use super::matching::Matched;
use super::{consent, enqueue_fetch, find_match, hold, ingest, ledger, package, purge, revoke};
use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::settings::{RECORDINGS_UNMATCHED_DAYS, ensure_enabled};

/// The job kind.
pub const RECORDINGS_SWEEP_KIND: &str = "meetings.recordings_sweep";

/// How many rows a step handles per run; the next run takes the rest.
const BATCH: i64 = 200;

struct Sweep(MeetingsDeps);

impl JobHandler for Sweep {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(RECORDINGS_SWEEP_KIND, self.0.clock.clone());
            if ensure_enabled(&self.0.settings, cx.principal()).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = sweep(&self.0, &cx) => result.map_err(|e| e.job_error()),
            }
        })
    }
}

/// `meetings.recordings_sweep`: see the module documentation.
#[must_use]
pub fn recordings_sweep_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: RECORDINGS_SWEEP_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Sweep(deps)),
    )
}

/// Every 30 minutes, catching up once after a missed fire.
#[must_use]
pub fn recordings_sweep_schedule() -> StaticSchedule {
    StaticSchedule {
        name: RECORDINGS_SWEEP_KIND,
        cron: "*/30 * * * *",
        timezone: "UTC",
        kind: RECORDINGS_SWEEP_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

async fn sweep(deps: &MeetingsDeps, cx: &Ctx) -> Result<(), Failure> {
    let Some(jobs) = deps.jobs.get() else {
        tracing::warn!("the recordings sweep ran without a jobs handle");
        return Ok(());
    };
    purge::settle_owed(deps, cx, None, BATCH).await?;
    revoke::settle(deps, cx, None, BATCH).await?;
    purge_unlinked_files(deps, cx).await?;
    resolve_packages(deps, cx).await?;
    rematch(deps, cx, &jobs).await?;
    delete_unmatched(deps, cx).await?;
    enqueue_waiting(deps, cx, &jobs).await?;
    enqueue_packaging(deps, cx, &jobs).await?;
    purge_raw(deps, cx).await?;
    bring_back(deps, cx, &jobs).await?;
    consent::retry_pending(deps, cx, BATCH).await?;
    // Owed task clearing and restrictions (they were the daily retention job's tail).
    crate::expire::sweep_pending(deps).await?;
    Ok(())
}

/// Step 2: files a fetch put in Files that no recording row holds (a stale generation, a skip or
/// purge that came first, a crash before linking). The ledger rows are the durable obligation:
/// each is resolved through `files.ingested`, purged and marked `cleaned`; one Files
/// does not know yet is looked at again in 30 minutes and given up on after 31 hours, so it never
/// blocks the batch. A legal hold keeps the row for a day at a time.
async fn purge_unlinked_files(deps: &MeetingsDeps, cx: &Ctx) -> Result<(), Failure> {
    let now = cx.now();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    type Row = (
        Uuid,
        i64,
        String,
        String,
        Option<Uuid>,
        Timestamp,
        Option<Uuid>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT i.recording_id, i.generation, i.owner_ref, i.ingest_ref, i.file_id, i.created_at, \
           r.file_id \
         FROM meetings.recording_ingest i \
         JOIN meetings.recording r ON r.id = i.recording_id \
         WHERE i.state = 'open' AND i.kind = 'raw' AND i.next_check_at <= $1 \
           AND NOT (r.generation = i.generation AND r.status IN ('discovered', 'fetching', 'failed')) \
         ORDER BY i.next_check_at, i.recording_id, i.generation LIMIT $2",
    )
    .bind(now)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    for (id, generation, owner, ingest_ref, known, created, held_by) in rows {
        let file = match known {
            Some(file) => Some(file),
            None => {
                let Ok(owner) = owner.parse::<Ref>() else {
                    continue;
                };
                match deps.files.ingested(cx, &owner, &ingest_ref).await {
                    Ok(found) => found.map(|m| m.id),
                    Err(FilesError::Unavailable | FilesError::Internal) => break,
                    Err(_) => None,
                }
            }
        };
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        match file {
            Some(file) if held_by == Some(file) => {
                ledger::linked(&mut tx, id, generation, file, now).await?;
                tx.commit().await?;
            }
            Some(file) => {
                tx.rollback().await?;
                if !ledger::purge_orphan(deps, cx, id, generation, file).await? {
                    break;
                }
            }
            None => {
                let give_up = ledger::after(created, ledger::UNRESOLVED_AFTER) <= now;
                sqlx::query(
                    "UPDATE meetings.recording_ingest SET \
                       state = CASE WHEN $3 THEN 'cleaned' ELSE state END, \
                       next_check_at = CASE WHEN $3 THEN next_check_at ELSE $4 END, \
                       updated_at = $5 WHERE recording_id = $1 AND generation = $2",
                )
                .bind(id)
                .bind(generation)
                .bind(give_up)
                .bind(ledger::after(now, ledger::RECHECK))
                .bind(now)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
            }
        }
    }
    Ok(())
}

/// Step 3: place `unmatched` recordings and enqueue the fetch of the ones that found a meeting.
async fn rematch(deps: &MeetingsDeps, cx: &Ctx, jobs: &Jobs) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM meetings.recording WHERE status = 'unmatched' \
         ORDER BY first_seen_at, id LIMIT $1",
    )
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    for id in rows {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        let row: Option<(String, Timestamp, Timestamp, i64)> = sqlx::query_as(
            "SELECT conference_key, started_at, ended_at, generation FROM meetings.recording \
             WHERE id = $1 AND status = 'unmatched' AND meeting_id IS NULL FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((key, started, ended, generation)) = row else {
            tx.rollback().await?;
            continue;
        };
        if let Matched::One(meeting) = find_match(&mut tx, &key, started, ended).await? {
            sqlx::query(
                "UPDATE meetings.recording SET meeting_id = $2, status = 'discovered', \
                   updated_at = $3 WHERE id = $1",
            )
            .bind(id)
            .bind(meeting)
            .bind(cx.now())
            .execute(&mut *tx)
            .await?;
            ingest::mark_organiser_sources(&mut tx, id, meeting).await?;
            enqueue_fetch(jobs, &mut tx, id, generation).await?;
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
    }
    Ok(())
}

/// Step 4: unmatched metadata does not outlive `meetings.recordings.unmatched_days`.
async fn delete_unmatched(deps: &MeetingsDeps, cx: &Ctx) -> Result<(), Failure> {
    let days = i64::from(deps.settings.get(&RECORDINGS_UNMATCHED_DAYS));
    let cutoff =
        Timestamp::from_jiff(cx.now().as_jiff() - jiff::SignedDuration::from_hours(24 * days));
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    sqlx::query(
        "DELETE FROM meetings.recording WHERE id IN ( \
           SELECT id FROM meetings.recording \
           WHERE status = 'unmatched' AND meeting_id IS NULL AND first_seen_at < $1 \
           ORDER BY first_seen_at, id LIMIT $2)",
    )
    .bind(cutoff)
    .bind(BATCH)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Step 5: a fetch for every waiting recording; the unique key makes it a no-op while a job for
/// the same generation is pending or running.
async fn enqueue_waiting(deps: &MeetingsDeps, cx: &Ctx, jobs: &Jobs) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT id, generation FROM meetings.recording \
         WHERE status IN ('discovered', 'fetching') AND meeting_id IS NOT NULL \
         ORDER BY updated_at, id LIMIT $1",
    )
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    for (id, generation) in rows {
        enqueue_fetch(jobs, &mut tx, id, generation).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Step 6: recordings that were skipped or purged for a reason that can be undone come back as
/// a new generation when their meeting is eligible again (plan D4b). Gone at the source, held
/// by a legal hold and final purges stay as they are.
async fn bring_back(deps: &MeetingsDeps, cx: &Ctx, jobs: &Jobs) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let back: Vec<(Uuid, i64)> = sqlx::query_as(
        "UPDATE meetings.recording r SET status = 'discovered', generation = r.generation + 1, \
           skip_reason = NULL, failure_reason = NULL, purge_reason = NULL, purged_at = NULL, \
           purge_due_at = NULL, file_id = NULL, size_bytes = NULL, sha256 = NULL, stored_at = NULL, \
           consent_recorded_at = NULL, attempts = 0, \
           package_state = 'none', package_file_id = NULL, probe = NULL, packaged_at = NULL, \
           package_attempts = 0, package_error = NULL, raw_purge_due_at = NULL, \
           raw_purge_next_at = NULL, raw_purged_at = NULL, package_purge_next_at = NULL, \
           updated_at = $1 \
         WHERE r.id IN ( \
           SELECT r2.id FROM meetings.recording r2 \
           JOIN meetings.meeting m ON m.id = r2.meeting_id \
           WHERE m.merged_into IS NULL AND m.purged_at IS NULL AND m.deleted_at IS NULL \
             AND m.record_decision <> 'skip' \
             AND r2.purge_due_at IS NULL AND r2.package_purge_due_at IS NULL \
             AND COALESCE(r2.skip_reason, '') NOT IN ('removed_at_source', 'legal_hold') \
             AND (r2.status = 'skipped' \
                  OR (r2.status = 'purged' AND r2.purge_reason = 'meeting_ineligible')) \
           ORDER BY r2.updated_at, r2.id LIMIT $2 FOR UPDATE OF r2) \
         RETURNING r.id, r.generation",
    )
    .bind(cx.now())
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    for (id, generation) in &back {
        enqueue_fetch(jobs, &mut tx, *id, *generation).await?;
    }
    tx.commit().await?;
    Ok(())
}

// ---- CC3: packaging, raw cleanup and package ledger -------------------------------------------

/// How long a recording may sit in `processing` before its job is considered lost.
const PROCESSING_LOST_AFTER: Duration = Duration::from_secs(5 * 60 * 60);
/// How often a recording waiting for the toolchain is tried again.
const TOOLCHAIN_RETRY: Duration = Duration::from_secs(60 * 60);

/// Queues packaging for stored recordings that wait for it: never queued (stored before CC3, or
/// the enqueue was lost), `processing` for longer than the job's timeout allows, or waiting for
/// the toolchain for an hour. The unique key makes it a no-op while a job is pending or running.
async fn enqueue_packaging(deps: &MeetingsDeps, cx: &Ctx, jobs: &Jobs) -> Result<(), Failure> {
    let now = cx.now();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT id, generation FROM meetings.recording \
         WHERE status = 'stored' AND file_id IS NOT NULL AND meeting_id IS NOT NULL \
           AND raw_purged_at IS NULL \
           AND (package_state IN ('none', 'pending') \
                OR (package_state = 'processing' AND updated_at < $1) \
                OR (package_state = 'waiting_toolchain' AND updated_at < $2)) \
         ORDER BY updated_at, id LIMIT $3",
    )
    .bind(ledger::before(now, PROCESSING_LOST_AFTER))
    .bind(ledger::before(now, TOOLCHAIN_RETRY))
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    for (id, generation) in rows {
        package::enqueue(jobs, &mut tx, id, generation).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Deletes the raw originals whose package has been ready for seven days. A legal hold on the
/// meeting, or a hold on the file in Files, keeps the obligation and the check repeats daily.
async fn purge_raw(deps: &MeetingsDeps, cx: &Ctx) -> Result<(), Failure> {
    let now = cx.now();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let due: Vec<(Uuid, Option<Uuid>, Uuid)> = sqlx::query_as(
        "SELECT id, meeting_id, file_id FROM meetings.recording \
         WHERE status = 'stored' AND package_state = 'ready' AND file_id IS NOT NULL \
           AND raw_purge_due_at <= $1 AND raw_purged_at IS NULL \
           AND (raw_purge_next_at IS NULL OR raw_purge_next_at <= $1) \
         ORDER BY raw_purge_due_at, id LIMIT $2",
    )
    .bind(now)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    for (id, meeting, file) in due {
        let blocked = if hold::row_held(deps, cx, meeting).await? {
            true
        } else {
            match deps.files.purge(cx, file).await {
                Ok(wrapt_files_api::PurgeOutcome::Held) => true,
                Ok(wrapt_files_api::PurgeOutcome::Purged) | Err(FilesError::NotFound) => false,
                Err(e) => {
                    tracing::warn!(error = %e, "a raw recording purge stays owed");
                    break;
                }
            }
        };
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        sqlx::query(
            "UPDATE meetings.recording SET \
               raw_purged_at = CASE WHEN $2 THEN NULL ELSE $3 END, \
               raw_purge_next_at = CASE WHEN $2 THEN $4 ELSE NULL END, updated_at = $3 \
             WHERE id = $1 AND raw_purged_at IS NULL",
        )
        .bind(id)
        .bind(blocked)
        .bind(now)
        .bind(ledger::after(now, ledger::HELD_RETRY))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    Ok(())
}

/// Resolves the open `package` ledger entries. A bundle Files published for a
/// recording that is still the current stored generation, but never attached (the job died or ran
/// out of attempts), is attached; any other bundle is purged under the owner the first attempt
/// used, even after a merge. An entry Files does not know yet is looked at again in 30 minutes
/// and given up on after 31 hours. Entries of a recording a job is still working on wait.
async fn resolve_packages(deps: &MeetingsDeps, cx: &Ctx) -> Result<(), Failure> {
    let now = cx.now();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    type Row = (
        Uuid,
        i64,
        String,
        String,
        Option<Uuid>,
        Timestamp,
        i64,
        String,
        String,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT i.recording_id, i.generation, i.owner_ref, i.package_ref, i.file_id, i.created_at, \
           r.generation, r.status, r.package_state \
         FROM meetings.recording_ingest i \
         JOIN meetings.recording r ON r.id = i.recording_id \
         WHERE i.state = 'open' AND i.kind = 'package' AND i.next_check_at <= $1 \
           AND NOT (r.generation = i.generation AND r.status = 'stored' \
                    AND r.package_state IN ('pending', 'processing', 'waiting_toolchain') \
                    AND r.updated_at > $3) \
         ORDER BY i.next_check_at, i.recording_id, i.generation LIMIT $2",
    )
    .bind(now)
    .bind(BATCH)
    .bind(ledger::before(now, PROCESSING_LOST_AFTER))
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    for (id, generation, owner, package_ref, known, created, current, status, _state) in rows {
        let bundle = match (known, owner.parse::<Ref>()) {
            (_, Err(_)) => continue,
            (_, Ok(owner)) => match deps.files.packaged(cx, &owner, &package_ref).await {
                Ok(found) => found,
                Err(FilesError::Unavailable | FilesError::Internal) => break,
                Err(_) => None,
            },
        };
        let Some(bundle) = bundle else {
            let give_up = ledger::after(created, ledger::UNRESOLVED_AFTER) <= now;
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
            sqlx::query(
                "UPDATE meetings.recording_ingest SET \
                   state = CASE WHEN $3 THEN 'cleaned' ELSE state END, \
                   next_check_at = CASE WHEN $3 THEN next_check_at ELSE $4 END, updated_at = $5 \
                 WHERE recording_id = $1 AND generation = $2 AND kind = 'package'",
            )
            .bind(id)
            .bind(generation)
            .bind(give_up)
            .bind(ledger::after(now, ledger::RECHECK))
            .bind(now)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            continue;
        };
        if current == generation && status == "stored" {
            // The current stored generation: attached when the meeting is still eligible, else
            // purged as an orphan; one already attached just gets its ledger row linked.
            package::attach(deps, cx, id, generation, &bundle).await?;
        } else {
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
            ledger::orphaned_kind(
                &mut tx,
                ledger::PACKAGE,
                id,
                generation,
                bundle.file_id,
                now,
            )
            .await?;
            tx.commit().await?;
            if !ledger::purge_orphan_kind(deps, cx, ledger::PACKAGE, id, generation, bundle.file_id)
                .await?
            {
                break;
            }
        }
    }
    Ok(())
}
