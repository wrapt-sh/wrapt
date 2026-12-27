//! Legal holds on system purges (CC3 plan D4). `files.purge` only sees a hold set on
//! the file itself; the privacy sweeper's holds (C15) sit on entities. Before raw cleanup, owed
//! purges, package cleanup and retention, the sweep and the jobs ask Privacy whether the meeting
//! (and, from CC3 G3, the companies it is linked to) is held. A held meeting keeps its
//! obligation: the due time stays and the check is repeated daily.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;

/// The entities whose legal hold keeps the data of `meeting`: the meeting itself and the CRM
/// companies it is linked to (CC3 D6); every system purge asks about exactly this list.
///
/// # Errors
/// A store failure.
pub(crate) async fn hold_subjects(
    deps: &MeetingsDeps,
    cx: &Ctx,
    meeting: Uuid,
) -> Result<Vec<Uuid>, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let companies: Vec<Uuid> = sqlx::query_scalar(
        "SELECT company_id FROM meetings.meeting_company \
         WHERE meeting_id = $1 AND company_id IS NOT NULL ORDER BY company_id",
    )
    .bind(meeting)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let mut subjects = vec![meeting];
    subjects.extend(companies);
    Ok(subjects)
}

/// Whether any of `meetings` (or a subject of theirs) is under a legal hold. A Privacy failure
/// counts as held: nothing is deleted on a guess, and the next check tries again.
///
/// # Errors
/// A store failure.
pub(crate) async fn meetings_held(
    deps: &MeetingsDeps,
    cx: &Ctx,
    meetings: &[Uuid],
) -> Result<bool, Failure> {
    let mut subjects = Vec::new();
    for meeting in meetings {
        subjects.extend(hold_subjects(deps, cx, *meeting).await?);
    }
    subjects.sort_unstable();
    subjects.dedup();
    if subjects.is_empty() {
        return Ok(false);
    }
    match deps.privacy.held(cx, &subjects).await {
        Ok(held) => Ok(!held.is_empty()),
        Err(e) => {
            tracing::warn!(error = %e, "legal holds could not be read; the purge waits");
            Ok(true)
        }
    }
}

/// Whether the meeting a recording belongs to is held, now or when its ledger entry was written
/// (a merge may have moved the recording since).
///
/// # Errors
/// A store failure.
pub(crate) async fn recording_held(
    deps: &MeetingsDeps,
    cx: &Ctx,
    recording: Uuid,
    generation: i64,
    kind: &str,
) -> Result<bool, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let current: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT meeting_id FROM meetings.recording WHERE id = $1")
            .bind(recording)
            .fetch_optional(&mut *tx)
            .await?;
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT owner_meeting_id FROM meetings.recording_ingest \
         WHERE recording_id = $1 AND generation = $2 AND kind = $3",
    )
    .bind(recording)
    .bind(generation)
    .bind(kind)
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    let meetings: Vec<Uuid> = current.flatten().into_iter().chain(owner).collect();
    meetings_held(deps, cx, &meetings).await
}

/// Whether the meeting a recording row belongs to is held.
///
/// # Errors
/// A store failure.
pub(crate) async fn row_held(
    deps: &MeetingsDeps,
    cx: &Ctx,
    meeting: Option<Uuid>,
) -> Result<bool, Failure> {
    match meeting {
        Some(m) => meetings_held(deps, cx, &[m]).await,
        None => Ok(false),
    }
}
