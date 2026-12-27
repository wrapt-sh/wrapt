//! "Don't import", objection and the purge they share with retention (plan D12, D19).
//!
//! A purge removes, in one transaction, exactly what a recording exposes: transcripts' lines and
//! speakers, summaries and their edits, chapters, decisions, topics, mentions and the
//! `discussed_in` links the insights made, the text, due phrase and evidence of every action
//! item, the free text of feedback and the model's stored answer. What stays is an id, a task
//! reference and a state, so Tasks and the meeting's title and date still reconcile.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::Version;
use wrapt_db::Tx;
use wrapt_graph::{Access, LinkKey, LinkSource};
use wrapt_jobs::JobDraft;
use wrapt_meetings_api::dto::{MeetingDetail, SkipRequest};
use wrapt_meetings_api::events::{
    CONSENT_OBJECTED, ConsentObjectedV1, MEETING_RECORDING_SKIPPED, MeetingRecordingSkippedV2,
};
use wrapt_meetings_api::{DecisionReason, MeetingsError, SkipReason};
use wrapt_privacy_api::{ConsentDraft, ConsentPurpose, ConsentState};

use crate::access::{is_owner, unavailable};
use crate::deps::MeetingsDeps;
use crate::events::emit;
use crate::failure::Failure;
use crate::meeting;
use crate::read;
use crate::recordings::{PurgeReason, purge_for_meeting, settle_meeting};
use crate::subscriptions::IMPORT_KIND;
use crate::write::{Need, Open, open, touch};

const DISCUSSED_IN: &str = "discussed_in";

/// Removes the content of a meeting (the list above) in the caller's transaction. Suggested tasks
/// are marked for withdrawal and accepted tasks for the clearing of their excerpt; the caller
/// sends both to Tasks after the commit (`process::suggest::sync`).
///
/// # Errors
/// A store or graph failure.
pub(crate) async fn purge_content(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    meeting: Uuid,
    recordings: PurgeReason,
) -> Result<(), Failure> {
    let now = cx.now();
    sqlx::query(
        "INSERT INTO meetings.capture_event (id, capture_id, status, reason, at) \
         SELECT gen_random_uuid(), id, 'skipped', NULL, $2 FROM meetings.capture \
         WHERE meeting_id = $1 AND (status = 'imported' OR content_kept)",
    )
    .bind(meeting)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE meetings.capture SET \
           status = CASE WHEN status = 'imported' OR content_kept \
                         THEN 'skipped' ELSE status END, content_kept = false, \
           summary_md = NULL, summary_edited_md = NULL, summary_edited_by = NULL, \
           summary_edited_at = NULL, web_url = NULL, updated_at = $2 \
         WHERE meeting_id = $1",
    )
    .bind(meeting)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    sqlx::query("DELETE FROM meetings.chapter WHERE meeting_id = $1")
        .bind(meeting)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "DELETE FROM meetings.transcript_segment WHERE transcript_id IN \
         (SELECT id FROM meetings.transcript WHERE meeting_id = $1)",
    )
    .bind(meeting)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM meetings.transcript_speaker WHERE transcript_id IN \
         (SELECT id FROM meetings.transcript WHERE meeting_id = $1)",
    )
    .bind(meeting)
    .execute(&mut **tx)
    .await?;
    // The transcript rows stay as empty shells: runs and numbering still point at them.
    sqlx::query(
        "UPDATE meetings.transcript SET is_current = false, content_hash = '' WHERE meeting_id = $1",
    )
    .bind(meeting)
    .execute(&mut **tx)
    .await?;

    sqlx::query("DELETE FROM meetings.decision WHERE meeting_id = $1")
        .bind(meeting)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM meetings.action_item_followup WHERE meeting_id = $1")
        .bind(meeting)
        .execute(&mut **tx)
        .await?;
    // Follow-up drafts are text about the meeting: they go with its content.
    sqlx::query("DELETE FROM meetings.meeting_draft WHERE meeting_id = $1")
        .bind(meeting)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM meetings.meeting_topic WHERE meeting_id = $1")
        .bind(meeting)
        .execute(&mut **tx)
        .await?;

    let linked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT entity_id FROM meetings.mention WHERE meeting_id = $1 AND linked",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await?;
    for entity in linked {
        deps.graph
            .unlink(
                tx,
                Access::System,
                LinkKey {
                    from: entity,
                    to: meeting,
                    kind: DISCUSSED_IN.to_owned(),
                    source: LinkSource::System,
                    anchor: None,
                },
            )
            .await?;
    }
    sqlx::query("DELETE FROM meetings.mention WHERE meeting_id = $1")
        .bind(meeting)
        .execute(&mut **tx)
        .await?;

    sqlx::query(
        "UPDATE meetings.action_item SET \
           c1_pending = CASE \
             WHEN task_ref IS NOT NULL AND state = 'suggested' THEN 'dismiss' \
             WHEN task_ref IS NOT NULL AND state = 'accepted' THEN 'clear' \
             WHEN c1_pending IN ('dismiss', 'clear') THEN c1_pending \
             ELSE NULL END, \
           state = CASE WHEN state = 'suggested' THEN 'superseded' ELSE state END, \
           text = '', due_phrase = NULL, evidence_spans = '[]', dismiss_reason = NULL, \
           updated_at = $2 \
         WHERE meeting_id = $1",
    )
    .bind(meeting)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE meetings.feedback SET note = NULL, reason = NULL WHERE meeting_id = $1")
        .bind(meeting)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "UPDATE meetings.insight_run SET output = NULL, stats = '{}', error_code = NULL \
         WHERE meeting_id = $1",
    )
    .bind(meeting)
    .execute(&mut **tx)
    .await?;
    // The native videos of the meeting are content too (CC1b D8): marked here, in the same
    // transaction; Files is asked after the commit.
    purge_for_meeting(deps, tx, cx, meeting, recordings).await?;
    Ok(())
}

/// Sends Tasks what a purge owes it (withdrawals and excerpt clearing). Failures stay pending on
/// the items for the next try (the daily sweep).
pub(crate) async fn settle_tasks(deps: &MeetingsDeps, meeting: Uuid) {
    let system = Ctx::system("meetings", deps.clock.clone());
    if let Err(e) = crate::process::suggest::sync(deps, &system, meeting).await {
        tracing::warn!(error = %e, "Tasks was not told of a purge; it stays pending");
    }
}

async fn internal_participant(
    tx: &mut Tx,
    meeting: Uuid,
    user: Uuid,
) -> Result<bool, MeetingsError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM meetings.participant \
         WHERE meeting_id = $1 AND user_id = $2 AND internal)",
    )
    .bind(meeting)
    .bind(user)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

/// "Don't import" and objections (plan D12, D17): before the import any internal participant,
/// after it the meeting owner.
pub(crate) async fn skip(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    request: SkipRequest,
    expected: Option<Version>,
) -> Result<MeetingDetail, MeetingsError> {
    let Open { mut tx, row } = open(deps, cx, key, expected, Need::Edit).await?;
    let Some(skipped) = skip_in(deps, cx, &mut tx, &row, request).await? else {
        // Already skipped: nothing more to do, whoever asked.
        tx.rollback().await.map_err(unavailable)?;
        return read::get(deps, cx, key).await;
    };
    tx.commit().await.map_err(unavailable)?;
    skipped.after_commit(deps).await;
    read::get(deps, cx, key).await
}

/// What a skip owes after its commit.
pub(crate) struct Skipped {
    meeting: Uuid,
    content: bool,
}

impl Skipped {
    /// Files is asked to remove the videos and Tasks is told of the purge. Both are marked in the
    /// transaction and retried by the sweeps, so this is the fast path.
    pub(crate) async fn after_commit(&self, deps: &MeetingsDeps) {
        settle_meeting(deps, self.meeting).await;
        if self.content {
            settle_tasks(deps, self.meeting).await;
        }
    }
}

/// [`skip`] in the caller's transaction, with the locked `row`. `None` when the meeting is
/// already skipped (nothing was written).
pub(crate) async fn skip_in(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    row: &meeting::MeetingRow,
    request: SkipRequest,
) -> Result<Option<Skipped>, MeetingsError> {
    let tx = &mut *tx;
    let p = cx.principal();
    let id = row.id;
    let content = meeting::has_content(tx, id).await.map_err(unavailable)?;
    let allowed =
        is_owner(p, row) || (!content && internal_participant(tx, id, p.user_id.as_uuid()).await?);
    if !allowed {
        return Err(MeetingsError::Forbidden);
    }
    // A hold suspends the skip as it suspends deletion (ADR-0045 line 129): an admin releases
    // the hold first.
    let system = Ctx::system("meetings", deps.clock.clone());
    if crate::recordings::meetings_held(deps, &system, &[id])
        .await
        .map_err(unavailable)?
    {
        return Err(MeetingsError::LegalHold);
    }
    if row.record_decision == "skip" {
        return Ok(None);
    }
    let (reason, why) = match request.reason {
        SkipReason::ManualSkip => ("manual_skip", DecisionReason::ManualSkip),
        SkipReason::Objection => ("objection", DecisionReason::Objection),
    };
    sqlx::query(
        "UPDATE meetings.meeting SET record_decision = 'skip', decision_reason = $2, \
           decision_by = $3, \
           insights_state = CASE WHEN insights_state IN \
             ('queued', 'running', 'waiting_eu_route') THEN 'none' ELSE insights_state END \
         WHERE id = $1",
    )
    .bind(id)
    .bind(reason)
    .bind(p.user_id.as_uuid())
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    // A skipped or objected meeting has no right to a video, imported content or not.
    purge_for_meeting(deps, tx, cx, id, PurgeReason::MeetingIneligible)
        .await
        .map_err(unavailable)?;
    if content {
        purge_content(deps, tx, cx, id, PurgeReason::MeetingIneligible)
            .await
            .map_err(unavailable)?;
        sqlx::query(
            "UPDATE meetings.meeting SET primary_capture_id = NULL, status = 'awaiting_notes' \
             WHERE id = $1",
        )
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    // No imported content any more: the ACL goes to the people on the invitation (plan D11).
    meeting::refresh_acl(deps, tx, id)
        .await
        .map_err(unavailable)?;
    touch(tx, cx, id).await.map_err(unavailable)?;
    let facts = meeting::facts(tx, id).await.map_err(unavailable)?;
    emit(
        deps,
        tx,
        &facts,
        MEETING_RECORDING_SKIPPED,
        &MeetingRecordingSkippedV2 {
            meeting_id: id,
            meeting: facts.key(),
            reason: why,
            capture_id: None,
            kind: facts.kind,
        },
    )
    .await
    .map_err(unavailable)?;
    if request.reason == SkipReason::Objection {
        record_objection(
            deps,
            tx,
            &system,
            row,
            request.objector_participant_id,
            p.user_id.as_uuid(),
        )
        .await?;
        emit(
            deps,
            tx,
            &facts,
            CONSENT_OBJECTED,
            &ConsentObjectedV1 {
                meeting_id: id,
                meeting: facts.key(),
                objected_by: p.user_id.as_uuid(),
                purged: content,
                kind: facts.kind,
            },
        )
        .await
        .map_err(unavailable)?;
    }
    Ok(Some(Skipped {
        meeting: id,
        content,
    }))
}

/// The consent record of an objection (CC3 D11): `objected`, about the objecting participant's
/// address (the meeting's key when no participant is named or the participant has no address),
/// with ids as evidence. Idempotent by key. Written before the commit: an objection that cannot
/// be proven is not accepted, and the person tries again.
async fn record_objection(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    system: &Ctx,
    row: &meeting::MeetingRow,
    participant: Option<Uuid>,
    recorded_by: Uuid,
) -> Result<(), MeetingsError> {
    let subject = match participant {
        Some(p) => {
            let email: Option<Option<String>> = sqlx::query_scalar(
                "SELECT email FROM meetings.participant WHERE id = $1 AND meeting_id = $2",
            )
            .bind(p)
            .bind(row.id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
            match email {
                None => {
                    return Err(crate::write::invalid(
                        "/objector_participant_id",
                        "unknown_participant",
                        "That participant is not part of the meeting.",
                    ));
                }
                Some(email) => email.unwrap_or_else(|| row.key()),
            }
        }
        None => row.key(),
    };
    let draft = ConsentDraft {
        subject_ref: subject.clone(),
        purpose: ConsentPurpose::MeetingRecording,
        state: ConsentState::Objected,
        source: "meetings_objection".to_owned(),
        evidence: serde_json::json!({
            "meeting": row.key(),
            "meeting_id": row.id,
            "recorded_by": recorded_by,
            "reason": "objection",
        }),
        recorded_by: Some(recorded_by),
        idempotency_key: Some(format!("meetings:objection:{}:{subject}", row.id)),
    };
    deps.privacy
        .record_consent(system, draft)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "an objection could not be recorded as consent");
            MeetingsError::Unavailable
        })?;
    Ok(())
}

/// Takes a person's skip back (plan D17): the person who skipped, or the meeting owner. The
/// notes that were skipped are read again.
pub(crate) async fn unskip(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    expected: Option<Version>,
) -> Result<MeetingDetail, MeetingsError> {
    let Open { mut tx, row } = open(deps, cx, key, expected, Need::Edit).await?;
    unskip_in(deps, cx, &mut tx, &row).await?;
    tx.commit().await.map_err(unavailable)?;
    read::get(deps, cx, key).await
}

/// [`unskip`] in the caller's transaction, with the locked `row`.
pub(crate) async fn unskip_in(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    row: &meeting::MeetingRow,
) -> Result<(), MeetingsError> {
    let p = cx.principal();
    let id = row.id;
    let by_person = row.record_decision == "skip"
        && matches!(
            row.decision_reason.as_deref(),
            Some("manual_skip" | "objection")
        );
    if !by_person {
        return Err(MeetingsError::Conflict(
            "The meeting was not skipped by a person.".into(),
        ));
    }
    if !(is_owner(p, row) || row.decision_by == Some(p.user_id.as_uuid())) {
        return Err(MeetingsError::Forbidden);
    }
    sqlx::query(
        "UPDATE meetings.meeting SET record_decision = 'import', decision_reason = NULL, \
         decision_by = NULL WHERE id = $1",
    )
    .bind(id)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    // Read the skipped notes again: the importer gates on the version it already imported.
    let notes: Vec<(String, i64)> = sqlx::query_as(
        "SELECT c.provider_ref, COALESCE(ns.seen_version, 0) FROM meetings.capture c \
         LEFT JOIN meetings.note_sync ns ON ns.note_id = c.provider_ref \
         WHERE c.meeting_id = $1 AND c.status = 'skipped'",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    if let Some(jobs) = deps.jobs.get() {
        for (note, version) in notes {
            sqlx::query("UPDATE meetings.note_sync SET imported_version = NULL WHERE note_id = $1")
                .bind(&note)
                .execute(&mut **tx)
                .await
                .map_err(unavailable)?;
            jobs.enqueue(
                tx,
                JobDraft::new(
                    IMPORT_KIND,
                    &serde_json::json!({"note_id": note, "version": version}),
                )
                .unique_key(&format!("unskip:{note}:{}", row.version))
                .ordering_key(&format!("note:{note}")),
            )
            .await
            .map_err(|e| unavailable(Failure::from(e)))?;
        }
    } else {
        tracing::warn!("a skip was taken back without a jobs handle; the notes wait for a sync");
    }
    touch(tx, cx, id).await.map_err(unavailable)?;
    crate::events::emit_updated(deps, tx, id, &["recording"])
        .await
        .map_err(unavailable)?;
    Ok(())
}
