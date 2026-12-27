//! `erase`: the subject's data in Meetings, in either mode (CC3 D9).
//!
//! The meetings that name the subject are found in the stores the scrub rewrites. A meeting held
//! by its own id or by one of its companies is kept and reported (both modes). For the
//! rest, in one transaction each:
//!
//! * `Pseudonymize`: participants and speakers become "External participant #n", every text and
//!   JSON store is redacted, tasks citing the subject lose their excerpt, the meeting's videos
//!   leave through Files, search is re-published and insights are regenerated.
//! * `Delete`: a meeting the subject took part in is deleted (D10); the others are scrubbed.
//!
//! Both modes lock the meeting's captures and calendar links so a later version of the same note
//! or event is withheld.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_privacy_api::{
    EraseAction, EraseMode, EraseReport, PrivacyCtx, PrivacyError, SubjectIdentifiers,
};

use super::needles::Needles;
use super::scrub::{self, Done};
use super::{MeetingsPrivacy, unavailable};
use crate::deps::MeetingsDeps;
use crate::events::emit_updated;
use crate::failure::Failure;
use crate::meeting;
use crate::recordings::{PurgeReason, purge_for_meeting};

fn retained() -> EraseAction {
    EraseAction::Retained {
        reason: "legal hold".to_owned(),
    }
}

/// The meetings that name the subject, with whether the subject took part in them. The stores
/// are the ones the scrub rewrites.
const AFFECTED: &str = "\
WITH hits AS ( \
  SELECT meeting_id AS id, true AS participant FROM meetings.participant \
    WHERE email = ANY($1) OR user_id = ANY($2) OR person_ref = ANY($3) \
  UNION ALL SELECT id, false FROM meetings.meeting \
    WHERE owner_user_id = ANY($2) OR lower(organiser_email) = ANY($1) OR title ILIKE ANY($4) \
  UNION ALL SELECT meeting_id, false FROM meetings.capture \
    WHERE lower(owner_email) = ANY($1) OR owner_user_id = ANY($2) \
       OR summary_md ILIKE ANY($4) OR summary_edited_md ILIKE ANY($4) \
  UNION ALL SELECT t.meeting_id, false FROM meetings.transcript_segment s \
    JOIN meetings.transcript t ON t.id = s.transcript_id WHERE s.text ILIKE ANY($4) \
  UNION ALL SELECT t.meeting_id, false FROM meetings.transcript_speaker sp \
    JOIN meetings.transcript t ON t.id = sp.transcript_id \
    WHERE sp.label ILIKE ANY($4) OR sp.display_override ILIKE ANY($4) \
  UNION ALL SELECT meeting_id, false FROM meetings.chapter \
    WHERE title ILIKE ANY($4) OR summary ILIKE ANY($4) \
  UNION ALL SELECT meeting_id, false FROM meetings.decision WHERE text ILIKE ANY($4) \
  UNION ALL SELECT meeting_id, false FROM meetings.action_item \
    WHERE text ILIKE ANY($4) OR due_phrase ILIKE ANY($4) \
  UNION ALL SELECT meeting_id, false FROM meetings.meeting_draft \
    WHERE title ILIKE ANY($4) OR body_md ILIKE ANY($4) \
  UNION ALL SELECT meeting_id, false FROM meetings.feedback \
    WHERE note ILIKE ANY($4) OR reason ILIKE ANY($4) \
  UNION ALL SELECT meeting_id, false FROM meetings.mention WHERE ref = ANY($3) \
  UNION ALL SELECT meeting_id, false FROM meetings.insight_run \
    WHERE output::text ILIKE ANY($4) OR stats::text ILIKE ANY($4) \
  UNION ALL SELECT l.meeting_id, false FROM meetings.calendar_event_link l \
    JOIN meetings.calendar_event e ON e.id = l.calendar_event_id \
    WHERE e.title ILIKE ANY($4) OR e.organiser_email ILIKE ANY($4) OR e.attendees::text ILIKE ANY($4) \
  UNION ALL SELECT m.id, false FROM meetings.meeting m JOIN meetings.series s ON s.id = m.series_id \
    WHERE s.title ILIKE ANY($4) OR s.organiser_email ILIKE ANY($4) \
) \
SELECT h.id, bool_or(h.participant) FROM hits h \
JOIN meetings.meeting m ON m.id = h.id WHERE m.merged_into IS NULL \
GROUP BY h.id ORDER BY h.id";

pub(super) async fn erase(
    this: &MeetingsPrivacy,
    cx: &PrivacyCtx,
    s: &SubjectIdentifiers,
    mode: EraseMode,
) -> Result<EraseReport, PrivacyError> {
    super::authorize(cx)?;
    let n = Needles::new(s)?;
    let mut report = EraseReport::new();
    if n.is_empty() {
        return Ok(report);
    }

    let mut tx = this.begin(cx).await?;
    let affected: Vec<(Uuid, bool)> = sqlx::query_as(AFFECTED)
        .bind(&n.emails)
        .bind(&n.users)
        .bind(&n.person_refs)
        .bind(&n.patterns)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
    let ids: Vec<Uuid> = affected.iter().map(|(id, _)| *id).collect();
    let companies: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT meeting_id, company_id FROM meetings.meeting_company \
         WHERE meeting_id = ANY($1) AND company_id IS NOT NULL",
    )
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;

    let (mut held, mut deleted) = (0_u64, 0_u64);
    let mut recordings = 0_u64;
    let mut total = Done::default();
    for (meeting, participant) in affected {
        let blocked = cx.holds.is_held(meeting)
            || companies
                .iter()
                .any(|(m, c)| *m == meeting && cx.holds.is_held(*c));
        if blocked {
            held += 1;
            continue;
        }
        let outcome = erase_one(&this.deps, cx, &n, meeting, participant, mode).await?;
        if outcome.deleted {
            deleted += 1;
        }
        recordings += outcome.recordings;
        total.participants += outcome.done.participants;
        total.speakers += outcome.done.speakers;
        total.mentions += outcome.done.mentions;
        total.cleared += outcome.done.cleared;
        for (store, count) in outcome.done.redacted {
            *total.redacted.entry(store).or_default() += count;
        }
    }

    report.add(
        "meetings.participant",
        EraseAction::Pseudonymized,
        total.participants,
    );
    report.add(
        "meetings.transcript_speaker",
        EraseAction::Pseudonymized,
        total.speakers,
    );
    report.add("meetings.mention", EraseAction::Deleted, total.mentions);
    report.add("meetings.meeting", EraseAction::Deleted, deleted);
    report.add("meetings.recording", EraseAction::Deleted, recordings);
    for (store, count) in &total.redacted {
        report.add(*store, EraseAction::Redacted, *count);
    }
    report.add("meetings.meeting", retained(), held);

    // The moved-row log names the subject's person key (a merge re-pointed a participant to or
    // from it): the rows go with the person, unless the meeting is held.
    if !n.person_refs.is_empty() {
        let held_ids: Vec<Uuid> = cx.holds.iter().collect();
        let mut tx = this.begin(cx).await?;
        let gone = sqlx::query(
            "DELETE FROM meetings.merge_move \
             WHERE table_name = 'participant' AND NOT (meeting_id = ANY($2)) \
               AND (before->>'person_ref' = ANY($1) OR after->>'person_ref' = ANY($1))",
        )
        .bind(&n.person_refs)
        .bind(&held_ids)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        report.add("meetings.merge_move", EraseAction::Deleted, gone);
    }

    // Consent records are proof (ADR-0019): Meetings keeps them and says so.
    let mut proofs = 0_u64;
    for email in &n.emails {
        match this.deps.privacy.consents(&cx.ctx, email).await {
            Ok(rows) => proofs += rows.len() as u64,
            Err(e) => tracing::warn!(error = %e, "consent records could not be counted"),
        }
    }
    report.add(
        "privacy.consent",
        EraseAction::Retained {
            reason: "proof of consent".to_owned(),
        },
        proofs,
    );

    // Videos and grants not gone yet.
    let mut tx = this.begin(cx).await?;
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.recording r JOIN meetings.meeting m ON m.id = r.meeting_id \
         WHERE ((r.purge_due_at IS NOT NULL AND r.file_id IS NOT NULL) \
             OR (r.package_purge_due_at IS NOT NULL AND r.package_file_id IS NOT NULL)) \
           AND (m.deletion_reason = 'privacy_request' \
             OR EXISTS (SELECT 1 FROM meetings.capture c \
                        WHERE c.meeting_id = m.id AND c.erasure_locked_at IS NOT NULL) \
             OR EXISTS (SELECT 1 FROM meetings.calendar_event_link l \
                        WHERE l.meeting_id = m.id AND l.erasure_locked_at IS NOT NULL))",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    report.add_pending(
        "meetings.recording",
        u64::try_from(pending).unwrap_or(0),
        None,
    );
    Ok(report)
}

struct Outcome {
    done: Done,
    deleted: bool,
    recordings: u64,
}

/// One meeting, in one transaction; Tasks, Files and the playback grants are told after the
/// commit and stay owed if they do not answer.
async fn erase_one(
    deps: &MeetingsDeps,
    cx: &PrivacyCtx,
    n: &Needles,
    meeting: Uuid,
    participant: bool,
    mode: EraseMode,
) -> Result<Outcome, PrivacyError> {
    let ctx = &cx.ctx;
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, ctx)
        .await
        .map_err(unavailable)?;
    // Erasure is privacy maintenance: it runs while a failed purge holds the fence.
    crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
    let row = meeting::load(&mut tx, meeting, true)
        .await
        .map_err(unavailable)?;
    let already_deleted = row.deleted_at.is_some();
    let done = scrub::scrub_meeting(deps, &mut tx, ctx, meeting, n).await?;
    // Before a delete removes the calendar links the marker is read from.
    scrub::lock(&mut tx, ctx, meeting).await?;
    let mut recordings = 0;
    let mut deleted = false;
    if mode == EraseMode::Delete && participant && !already_deleted {
        crate::delete::delete_in_tx(deps, &mut tx, ctx, &row, crate::delete::BY_PRIVACY)
            .await
            .map_err(unavailable)?;
        deleted = true;
    } else if !already_deleted {
        if participant {
            // The video shows the person: it leaves through Files in both modes.
            recordings = purge_for_meeting(deps, &mut tx, ctx, meeting, PurgeReason::Retention)
                .await
                .map_err(unavailable)? as u64;
            if done.participants > 0 {
                meeting::refresh_acl(deps, &mut tx, meeting)
                    .await
                    .map_err(unavailable)?;
            }
        }
        if done.changed() || recordings > 0 {
            publish(deps, &mut tx, ctx, meeting)
                .await
                .map_err(unavailable)?;
        }
    }
    tx.commit().await.map_err(unavailable)?;
    crate::delete::settle_after(deps, meeting).await;
    Ok(Outcome {
        done,
        deleted,
        recordings,
    })
}

/// The meeting changed: search reads it again and insights are regenerated from the scrubbed
/// transcript (when the meeting has content and the model may see it).
async fn publish(deps: &MeetingsDeps, tx: &mut Tx, cx: &Ctx, meeting: Uuid) -> Result<(), Failure> {
    crate::write::touch(tx, cx, meeting).await?;
    emit_updated(deps, tx, meeting, &["privacy"]).await?;
    let row = meeting::load(tx, meeting, true).await?;
    if row.record_decision == "skip"
        || !row.classified()
        || row.is_private()
        || row.purged_at.is_some()
    {
        return Ok(());
    }
    let Some(capture) = row.primary_capture_id else {
        return Ok(());
    };
    let transcript: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM meetings.transcript WHERE capture_id = $1 AND is_current",
    )
    .bind(capture)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(transcript) = transcript
        && deps.jobs.get().is_some()
    {
        meeting::begin_run(
            deps,
            tx,
            cx,
            &row,
            transcript,
            "privacy_erasure",
            None,
            None,
        )
        .await?;
    }
    Ok(())
}
