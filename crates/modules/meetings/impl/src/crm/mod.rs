//! CRM linking (CC3 plan D6, C6): the match job, the timeline feed, the re-match consumers and
//! "Add to CRM".
//!
//! **Inputs and generations.** `meeting.crm_input_gen` is advanced, in the same
//! transaction, by every change of what the CRM is asked: the external participants, the meeting
//! owner and the two flags (private, recruiting). [`touch`] derives a fingerprint of those inputs
//! and advances the generation only when it differs from the stored one, so a caller just calls
//! it after it changed anything; [`rematch`] advances it unconditionally (a CRM domain change).
//! The job reads the generation, asks the CRM, and writes only when the generation is still the
//! one it read.
//!
//! **Fact version.** `meeting.crm_fact_version` is advanced, in the writing
//! transaction, by every change that alters what the feed says (title, times, status, held
//! evidence, summary, visibility, companies, merge, skip). SQL that changes one of those columns
//! carries `crm_fact_version = crm_fact_version + 1` or calls [`bump_fact`]; a bump that was not
//! needed only costs the CRM one more idempotent fact. The feed reads the version and the state
//! it derives the fact from in one query.

pub(crate) mod consumers;
pub(crate) mod decide;
pub(crate) mod feed;
pub(crate) mod guests;
pub(crate) mod matching;
pub(crate) mod merged;
pub(crate) mod reconcile;
pub(crate) mod unmerge_restore;
pub(crate) mod unmerged;

use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_jobs::JobDraft;

use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::meeting::MeetingRow;

pub use consumers::{
    CRM_DOMAIN_CONSUMER, CRM_REMATCH_DOMAIN_KIND, crm_domain_consumer, rematch_domain_job,
};
pub use feed::{CRM_FEED_CONSUMER, FEED_TRIGGERS, crm_feed_consumer};
#[cfg(feature = "test-hooks")]
pub use matching::hooks;
pub use matching::{
    CRM_MATCH_KIND, CRM_REMATCH_KIND, CRM_SWEEP_KIND, crm_match_job, crm_rematch_daily_schedule,
    crm_rematch_hourly_schedule, crm_rematch_job, crm_sweep_job,
};
pub use merged::{CRM_MERGED_CONSUMER, CRM_MERGED_KIND, crm_merged_consumer, crm_merged_job};
pub use reconcile::{
    DIRECTORY_MERGED_RECONCILE, DirectoryMergedProgress, DirectoryMergedReconciler,
    directory_merged_reconcile_job, directory_merged_reconcile_schedule, request_directory_merged,
};
pub use unmerged::{
    DIRECTORY_UNMERGED_CONSUMER, DIRECTORY_UNMERGED_RECONCILE, DirectoryUnmergedProgress,
    DirectoryUnmergedReconciler, directory_unmerged_consumer, directory_unmerged_reconcile_job,
    directory_unmerged_reconcile_schedule, request_directory_unmerged,
};

/// What the match job asks the CRM about a meeting.
#[derive(Debug, Clone)]
pub(crate) struct Inputs {
    pub owner: Option<Uuid>,
    /// External people with an address, rooms excluded: `(email, display name)`.
    pub participants: Vec<(String, String)>,
    pub private: bool,
    pub recruiting: bool,
}

/// The external participants of a meeting, sorted by address.
pub(crate) async fn external_participants(
    tx: &mut Tx,
    meeting: Uuid,
) -> Result<Vec<(String, String)>, Failure> {
    Ok(sqlx::query_as(
        "SELECT email, display_name FROM meetings.participant \
         WHERE meeting_id = $1 AND email IS NOT NULL AND NOT internal AND NOT is_room \
         ORDER BY email",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await?)
}

pub(crate) async fn inputs(tx: &mut Tx, row: &MeetingRow) -> Result<Inputs, Failure> {
    // Suggestions go to the meeting owner; a meeting without one asks on behalf of its first
    // internal participant.
    let owner = match row.owner_user_id {
        Some(o) => Some(o),
        None => {
            sqlx::query_scalar(
                "SELECT user_id FROM meetings.participant \
                 WHERE meeting_id = $1 AND internal AND user_id IS NOT NULL \
                 ORDER BY user_id LIMIT 1",
            )
            .bind(row.id)
            .fetch_optional(&mut **tx)
            .await?
        }
    };
    Ok(Inputs {
        owner,
        participants: external_participants(tx, row.id).await?,
        private: row.is_private(),
        recruiting: row.category == "candidate",
    })
}

impl Inputs {
    /// A stable digest of the inputs (names are not part of it: they never change a match).
    fn fingerprint(&self) -> String {
        let mut h = Sha256::new();
        h.update(self.owner.map(|o| o.to_string()).unwrap_or_default());
        h.update([u8::from(self.private), u8::from(self.recruiting)]);
        for (email, _) in &self.participants {
            h.update(email.as_bytes());
            h.update([0]);
        }
        format!("{:x}", h.finalize())
    }
}

/// Advances the input generation and enqueues the match job, when the inputs of `row` differ from
/// the ones the generation was last advanced for. Call it in the transaction that changed
/// participants, owner, privacy or category.
///
/// # Errors
/// A store failure.
pub(crate) async fn touch(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    row: &MeetingRow,
) -> Result<(), Failure> {
    if row.merged_into.is_some() {
        return Ok(());
    }
    let hash = inputs(tx, row).await?.fingerprint();
    let stored: Option<String> =
        sqlx::query_scalar("SELECT crm_input_hash FROM meetings.meeting WHERE id = $1")
            .bind(row.id)
            .fetch_one(&mut **tx)
            .await?;
    if stored.as_deref() == Some(hash.as_str()) {
        return Ok(());
    }
    advance(deps, tx, row.id, Some(&hash)).await
}

/// As [`touch`], loading the row first.
pub(crate) async fn touch_id(deps: &MeetingsDeps, tx: &mut Tx, id: Uuid) -> Result<(), Failure> {
    let row = crate::meeting::load(tx, id, false).await?;
    touch(deps, tx, &row).await
}

/// Advances the input generation whatever the inputs are and enqueues the match job: a merge, or
/// a change of the CRM's domains.
///
/// # Errors
/// A store failure.
pub(crate) async fn rematch(deps: &MeetingsDeps, tx: &mut Tx, id: Uuid) -> Result<(), Failure> {
    let merged: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT merged_into FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
    if merged.is_none_or(|m| m.is_some()) {
        return Ok(());
    }
    advance(deps, tx, id, None).await
}

async fn advance(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    id: Uuid,
    hash: Option<&str>,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE meetings.meeting SET crm_input_gen = crm_input_gen + 1, \
           crm_input_hash = COALESCE($2, crm_input_hash) WHERE id = $1",
    )
    .bind(id)
    .bind(hash)
    .execute(&mut **tx)
    .await?;
    enqueue_match(deps, tx, id).await
}

/// Enqueues the match job of one meeting, once while it is pending or running. Without a jobs
/// handle (a tool) the hourly sweep finds the meeting by its generations.
pub(crate) async fn enqueue_match(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    id: Uuid,
) -> Result<(), Failure> {
    if let Some(jobs) = deps.jobs.get() {
        jobs.enqueue(
            tx,
            JobDraft::new(CRM_MATCH_KIND, &json!({"meeting_id": id}))
                .unique_key(&format!("crm_match:{id}")),
        )
        .await?;
    }
    Ok(())
}
