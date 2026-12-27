//! Purging recordings (plan D4b, D8): marking them in the transaction that changes the meeting,
//! and paying the Files purge that is owed after the commit.
//!
//! A purge for a reason that can be undone (`meeting_ineligible`: skip, objection, content purge
//! by rules) keeps the `recording_source` rows, so the sweep can fetch a fresh copy when the
//! meeting is eligible again. A purge by `retention` deletes them: that recording never comes
//! back. The Files purge itself happens after commit, driven by `recording.purge_due_at`, so a
//! crash between the two cannot leave the bytes.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_files_api::{FilesError, PurgeOutcome};

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::meeting;

/// Why a recording was purged (`recording.purge_reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PurgeReason {
    /// The meeting stopped being eligible (skip, objection, rules): can be undone.
    MeetingIneligible,
    /// A retention window ended or the meeting itself expired: never comes back.
    Retention,
}

impl PurgeReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::MeetingIneligible => "meeting_ineligible",
            Self::Retention => "retention",
        }
    }
}

/// Purges the given recordings of `meeting` in the caller's transaction, deletes their sources
/// for a retention purge and recomputes the meeting's ACL (the video may have been the only
/// reason for the private class). Returns how many rows changed.
pub(crate) async fn purge_rows(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    meeting: Uuid,
    ids: &[Uuid],
    reason: PurgeReason,
) -> Result<usize, Failure> {
    if ids.is_empty() {
        return Ok(0);
    }
    let now = cx.now();
    let changed = sqlx::query(
        "UPDATE meetings.recording SET status = 'purged', purge_reason = $3, \
           purged_at = COALESCE(purged_at, $2), sha256 = NULL, \
           purge_due_at = CASE WHEN file_id IS NOT NULL THEN COALESCE(purge_due_at, $2) \
                               ELSE purge_due_at END, \
           package_purge_due_at = CASE WHEN package_file_id IS NOT NULL \
                                       THEN COALESCE(package_purge_due_at, $2) \
                                       ELSE package_purge_due_at END, \
           updated_at = $2 \
         WHERE id = ANY($1)",
    )
    .bind(ids)
    .bind(now)
    .bind(reason.as_str())
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if reason == PurgeReason::Retention {
        sqlx::query("DELETE FROM meetings.recording_source WHERE recording_id = ANY($1)")
            .bind(ids)
            .execute(&mut **tx)
            .await?;
    }
    // Issued playback grants end before the bytes do; the call to Files follows
    // the commit, in `settle_meeting`.
    super::revoke::mark_due(tx, meeting, now).await?;
    meeting::refresh_acl(deps, tx, meeting).await?;
    Ok(usize::try_from(changed).unwrap_or(usize::MAX))
}

/// Purges every recording of a meeting that is waiting, being fetched or stored, in the
/// transaction that changed the meeting (skip, objection, the content purge, a merge). For a
/// retention purge, recordings that were skipped or failed go too, and a reversible purge is
/// made final. Nothing leaves the building here: the Files purge is owed through `purge_due_at`
/// and paid by [`settle_owed`] after the commit.
///
/// # Errors
/// A store failure.
pub(crate) async fn purge_for_meeting(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    meeting: Uuid,
    reason: PurgeReason,
) -> Result<usize, Failure> {
    let statuses: &[&str] = match reason {
        PurgeReason::MeetingIneligible => &["discovered", "fetching", "stored"],
        PurgeReason::Retention => &["discovered", "fetching", "stored", "skipped", "failed"],
    };
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM meetings.recording WHERE meeting_id = $1 AND status = ANY($2) \
         ORDER BY id FOR UPDATE",
    )
    .bind(meeting)
    .bind(statuses)
    .fetch_all(&mut **tx)
    .await?;
    let changed = purge_rows(deps, tx, cx, meeting, &ids, reason).await?;
    if reason == PurgeReason::Retention {
        // What was purged for a reason that could be undone is made final.
        let final_ids: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE meetings.recording SET purge_reason = 'retention', updated_at = $2 \
             WHERE meeting_id = $1 AND status = 'purged' AND purge_reason = 'meeting_ineligible' \
             RETURNING id",
        )
        .bind(meeting)
        .bind(cx.now())
        .fetch_all(&mut **tx)
        .await?;
        sqlx::query("DELETE FROM meetings.recording_source WHERE recording_id = ANY($1)")
            .bind(&final_ids)
            .execute(&mut **tx)
            .await?;
    }
    Ok(changed)
}

/// Whether Files answered.
pub(crate) enum Served {
    Done,
    /// A legal hold on the meeting keeps the obligation; it is checked again tomorrow.
    Held,
    /// Files is unavailable: the purge stays owed.
    Unavailable,
}

/// Asks Files to purge the file of a recording, then clears the obligation. A file under a legal
/// hold stays, the recording says so and the obligation is tried again a day later.
pub(crate) async fn serve_purge(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
    file: Uuid,
) -> Result<Served, Failure> {
    if hold_blocks(deps, cx, id, "purge_next_at").await? {
        return Ok(Served::Held);
    }
    let outcome = match deps.files.purge(cx, file).await {
        Ok(outcome) => outcome,
        Err(FilesError::NotFound) => PurgeOutcome::Purged,
        Err(e) => {
            tracing::warn!(error = %e, "the recording file purge is still owed");
            return Ok(Served::Unavailable);
        }
    };
    // A hold does not drop the obligation: the purge is tried again a day later, and
    // the release of the hold is noticed by that try.
    let held = outcome == PurgeOutcome::Held;
    let now = cx.now();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    sqlx::query(
        "UPDATE meetings.recording SET \
           purge_due_at = CASE WHEN $2 THEN purge_due_at ELSE NULL END, \
           purge_next_at = CASE WHEN $2 THEN $4 ELSE NULL END, \
           skip_reason = CASE WHEN $2 THEN 'legal_hold' \
                              WHEN skip_reason = 'legal_hold' THEN NULL ELSE skip_reason END, \
           updated_at = $3 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(held)
    .bind(now)
    .bind(super::ledger::after(now, super::ledger::HELD_RETRY))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Served::Done)
}

/// Whether a legal hold on the recording's meeting keeps the purge; if so, the next check is
/// set for tomorrow in `next_column` and the due time is kept.
async fn hold_blocks(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
    next_column: &'static str,
) -> Result<bool, Failure> {
    let mut read = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let meeting: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT meeting_id FROM meetings.recording WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *read)
            .await?;
    read.rollback().await?;
    if !super::hold::row_held(deps, cx, meeting.flatten()).await? {
        return Ok(false);
    }
    let now = cx.now();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE meetings.recording SET {next_column} = $2, updated_at = $3 WHERE id = $1"
    )))
    .bind(id)
    .bind(super::ledger::after(now, super::ledger::HELD_RETRY))
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Asks Files to purge the bundle of a recording, then clears the obligation (CC3 D4). A bundle
/// under a hold, or a meeting under a legal hold, stays and is tried again a day later.
pub(crate) async fn serve_package_purge(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
    file: Uuid,
) -> Result<Served, Failure> {
    if hold_blocks(deps, cx, id, "package_purge_next_at").await? {
        return Ok(Served::Held);
    }
    let held = match deps.files.purge(cx, file).await {
        Ok(PurgeOutcome::Held) => true,
        Ok(PurgeOutcome::Purged) | Err(FilesError::NotFound) => false,
        Err(e) => {
            tracing::warn!(error = %e, "the recording bundle purge is still owed");
            return Ok(Served::Unavailable);
        }
    };
    let now = cx.now();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    sqlx::query(
        "UPDATE meetings.recording SET \
           package_purge_due_at = CASE WHEN $2 THEN package_purge_due_at ELSE NULL END, \
           package_purge_next_at = CASE WHEN $2 THEN $4 ELSE NULL END, \
           package_file_id = CASE WHEN $2 THEN package_file_id ELSE NULL END, \
           package_state = CASE WHEN $2 THEN package_state ELSE 'none' END, \
           updated_at = $3 \
         WHERE id = $1 AND package_file_id = $5",
    )
    .bind(id)
    .bind(held)
    .bind(now)
    .bind(super::ledger::after(now, super::ledger::HELD_RETRY))
    .bind(file)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Served::Done)
}

/// Pays the Files purges that are owed (all, or one meeting's), at most `batch`; stops at the
/// first answer of "unavailable". Returns how many were paid.
pub(crate) async fn settle_owed(
    deps: &MeetingsDeps,
    cx: &Ctx,
    meeting: Option<Uuid>,
    batch: i64,
) -> Result<usize, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let owed: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, file_id FROM meetings.recording \
         WHERE purge_due_at IS NOT NULL AND file_id IS NOT NULL \
           AND (purge_next_at IS NULL OR purge_next_at <= $3) \
           AND ($1::uuid IS NULL OR meeting_id = $1) \
         ORDER BY purge_due_at, id LIMIT $2",
    )
    .bind(meeting)
    .bind(batch)
    .bind(cx.now())
    .fetch_all(&mut *tx)
    .await?;
    let bundles: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, package_file_id FROM meetings.recording \
         WHERE package_purge_due_at IS NOT NULL AND package_file_id IS NOT NULL \
           AND (package_purge_next_at IS NULL OR package_purge_next_at <= $3) \
           AND ($1::uuid IS NULL OR meeting_id = $1) \
         ORDER BY package_purge_due_at, id LIMIT $2",
    )
    .bind(meeting)
    .bind(batch)
    .bind(cx.now())
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let mut paid = 0;
    for (id, file) in owed {
        match serve_purge(deps, cx, id, file).await? {
            Served::Done => paid += 1,
            Served::Held => {}
            Served::Unavailable => break,
        }
    }
    for (id, file) in bundles {
        match serve_package_purge(deps, cx, id, file).await? {
            Served::Done => paid += 1,
            Served::Held => {}
            Served::Unavailable => break,
        }
    }
    Ok(paid)
}

/// After a commit: ends the playback grants of the meeting and pays what it owes Files. A
/// failure stays owed for the sweep.
pub(crate) async fn settle_meeting(deps: &MeetingsDeps, meeting: Uuid) {
    // Grants first: they must stop working before the bytes are deleted.
    super::revoke::revoke_media(deps, meeting).await;
    let system = Ctx::system("meetings.recordings", deps.clock.clone());
    if let Err(e) = settle_owed(deps, &system, Some(meeting), 50).await {
        tracing::warn!(error = %e, "recording purges stay owed for the sweep");
    }
}
