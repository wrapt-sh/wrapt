//! Native video recordings (CC1b): Meet and Zoom cloud recordings found by the integrations
//! streams, matched to meetings (ADR-0046 K2), fetched into the store by `meetings.fetch_recording`
//! and announced by `meetings.meeting.recorded`. A recording is not a capture (plan D1): it never
//! counts as imported content, so it cannot make a meeting organisation-visible or searchable.

mod consent;
mod fetch;
mod hold;
mod ingest;
mod ledger;
mod matching;
mod package;
mod purge;
mod revoke;
mod sweep;

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_jobs::{JobDraft, Jobs};

use crate::failure::Failure;

pub use fetch::{FETCH_RECORDING_KIND, fetch_recording_job};
pub(crate) use hold::meetings_held;
pub use ingest::{RECORDING_INGEST_CONSUMER, recording_ingest_consumer};
pub use package::{PACKAGE_RECORDING_KIND, package_recording_job};
pub(crate) use purge::{PurgeReason, purge_for_meeting, purge_rows, settle_meeting};
pub use revoke::{REVOKE_MEDIA_KIND, revoke_media_job};
pub(crate) use revoke::{enqueue_revoke, mark_due as mark_media_revocation, revoke_media};
pub use sweep::{RECORDINGS_SWEEP_KIND, recordings_sweep_job, recordings_sweep_schedule};

/// Whether the meeting has a recording being fetched or stored: media is content for the private
/// class (plan D4a).
pub(crate) async fn has_media(tx: &mut Tx, meeting: Uuid) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM meetings.recording \
         WHERE meeting_id = $1 AND status IN ('fetching', 'stored'))",
    )
    .bind(meeting)
    .fetch_one(&mut **tx)
    .await?)
}

/// Enqueues the fetch of one recording generation, once while it is pending or running.
pub(crate) async fn enqueue_fetch(
    jobs: &Jobs,
    tx: &mut Tx,
    recording: Uuid,
    generation: i64,
) -> Result<(), Failure> {
    jobs.enqueue(
        tx,
        JobDraft::new(
            FETCH_RECORDING_KIND,
            &json!({"recording_id": recording, "generation": generation}),
        )
        .unique_key(&format!("fetch_recording:{recording}:g{generation}")),
    )
    .await?;
    Ok(())
}

/// The live meeting a recording belongs to, by conference key and overlap (plan D3).
pub(crate) async fn find_match(
    tx: &mut Tx,
    conference_key: &str,
    started: Timestamp,
    ended: Timestamp,
) -> Result<matching::Matched, Failure> {
    type Row = (
        Uuid,
        Option<Timestamp>,
        Option<Timestamp>,
        Option<Timestamp>,
        Option<Timestamp>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, actual_start, actual_end, scheduled_start, scheduled_end \
         FROM meetings.meeting \
         WHERE conference_key = $1 AND merged_into IS NULL AND purged_at IS NULL \
           AND deleted_at IS NULL",
    )
    .bind(conference_key)
    .fetch_all(&mut **tx)
    .await?;
    let candidates: Vec<matching::Candidate> = rows
        .into_iter()
        .filter_map(|(id, a_start, a_end, s_start, s_end)| {
            let (start, end) = matching::interval((a_start, a_end), (s_start, s_end))?;
            Some(matching::Candidate { id, start, end })
        })
        .collect();
    Ok(matching::choose(
        started.as_jiff().as_second(),
        ended.as_jiff().as_second(),
        &candidates,
    ))
}

/// Moves every recording of a merged meeting to the survivor, in the merge transaction and
/// before the survivor's restrictiveness and purge rules apply (plan D3a). The stored file keeps
/// its owner and key: later work goes by `file_id`, never by the owner prefix.
pub(crate) async fn repoint_on_merge(
    tx: &mut Tx,
    merged: Uuid,
    survivor: Uuid,
) -> Result<(), Failure> {
    sqlx::query("UPDATE meetings.recording SET meeting_id = $2 WHERE meeting_id = $1")
        .bind(merged)
        .bind(survivor)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Resets the failed recordings of a meeting, and the ones skipped as removed at the source (a
/// connection that cannot see a file reads it as gone), to `discovered` (attempts are kept) and
/// enqueues their fetch again, and queues the packaging of stored recordings whose packaging
/// failed; returns how many were reset (`:retry`, plan D9).
pub(crate) async fn retry_failed(
    jobs: &Jobs,
    tx: &mut Tx,
    meeting: Uuid,
    now: Timestamp,
) -> Result<usize, Failure> {
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(
        "UPDATE meetings.recording SET status = 'discovered', failure_reason = NULL, \
           skip_reason = NULL, updated_at = $2, \
           generation = CASE WHEN status = 'skipped' THEN generation + 1 ELSE generation END \
         WHERE meeting_id = $1 \
           AND (status = 'failed' OR (status = 'skipped' AND skip_reason = 'removed_at_source')) \
         RETURNING id, generation",
    )
    .bind(meeting)
    .bind(now)
    .fetch_all(&mut **tx)
    .await?;
    for (id, generation) in &rows {
        enqueue_fetch(jobs, tx, *id, *generation).await?;
    }
    // Stored recordings whose packaging failed are packaged again (CC3 G2 carry-over): the
    // attempt counter restarts, and the package job of that generation is queued.
    let failed: Vec<(Uuid, i64)> = sqlx::query_as(
        "UPDATE meetings.recording SET package_state = 'pending', package_error = NULL, \
           package_attempts = 0, updated_at = $2 \
         WHERE meeting_id = $1 AND status = 'stored' AND package_state = 'failed' \
           AND file_id IS NOT NULL \
         RETURNING id, generation",
    )
    .bind(meeting)
    .bind(now)
    .fetch_all(&mut **tx)
    .await?;
    for (id, generation) in &failed {
        package::enqueue(jobs, tx, *id, *generation).await?;
    }
    Ok(rows.len() + failed.len())
}
