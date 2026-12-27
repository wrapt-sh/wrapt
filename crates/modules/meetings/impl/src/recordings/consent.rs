//! Consent evidence for stored recordings (plan D10, ADR-0045, ADR-0019 D14).
//!
//! A native recording was announced by the platform itself (Zoom's recording prompt, Meet's
//! recording notice), so once it is stored one `privacy.consent` row per known participant
//! documents the notice. Every row has the idempotency key `meetings:recording:<recording
//! id>:<email>`, so a retry after a partial failure or a crash adds no duplicate;
//! `recording.consent_recorded_at` is set only when every participant succeeded.

use serde_json::json;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_privacy_api::{ConsentDraft, ConsentPurpose, ConsentState};

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;

type Row = (String, Timestamp, Timestamp, i64, Option<Uuid>);

/// Writes the consent rows of one stored recording whose rows are not all written yet. Returns
/// whether the recording is now complete; `false` means a participant's write failed and the
/// sweep tries again. Never fails the recording itself.
///
/// # Errors
/// A store failure of Meetings.
pub(crate) async fn record(
    deps: &MeetingsDeps,
    cx: &Ctx,
    recording: Uuid,
) -> Result<bool, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let row: Option<Row> = sqlx::query_as(
        "SELECT r.provider, r.started_at, r.ended_at, m.number, m.id \
         FROM meetings.recording r JOIN meetings.meeting m ON m.id = r.meeting_id \
         WHERE r.id = $1 AND r.status = 'stored' AND r.consent_recorded_at IS NULL",
    )
    .bind(recording)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((provider, started, ended, number, Some(meeting))) = row else {
        tx.rollback().await?;
        return Ok(true);
    };
    let emails: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT lower(btrim(email)) FROM meetings.participant \
         WHERE meeting_id = $1 AND email IS NOT NULL AND btrim(email) <> '' AND NOT is_room \
         ORDER BY 1",
    )
    .bind(meeting)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;

    let source = if provider == "zoom_cloud" {
        "zoom_cloud"
    } else {
        "meet_native"
    };
    for email in emails {
        let draft = ConsentDraft {
            idempotency_key: Some(format!("meetings:recording:{recording}:{email}")),
            subject_ref: email,
            purpose: ConsentPurpose::MeetingRecording,
            state: ConsentState::NoticeGiven,
            source: source.to_owned(),
            evidence: json!({
                "meeting": format!("M-{number}"),
                "recording_id": recording,
                "notice": "platform_recording_indicator",
                "started_at": started,
                "ended_at": ended,
            }),
            recorded_by: None,
        };
        if let Err(e) = deps.privacy.record_consent(cx, draft).await {
            tracing::warn!(error = %e, "a consent row was not written; the sweep retries");
            return Ok(false);
        }
    }
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    sqlx::query(
        "UPDATE meetings.recording SET consent_recorded_at = $2, updated_at = $2 \
         WHERE id = $1 AND consent_recorded_at IS NULL",
    )
    .bind(recording)
    .bind(cx.now())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// As [`record`], after the commit that stored the recording: a failure is only logged.
pub(crate) async fn record_after_store(deps: &MeetingsDeps, recording: Uuid) {
    let system = Ctx::system("meetings.recordings", deps.clock.clone());
    if let Err(e) = record(deps, &system, recording).await {
        tracing::warn!(error = %e, "consent evidence was not written; the sweep retries");
    }
}

/// The sweep's pass: stored recordings that still owe consent rows, at most `batch`.
pub(crate) async fn retry_pending(
    deps: &MeetingsDeps,
    cx: &Ctx,
    batch: i64,
) -> Result<usize, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let pending: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM meetings.recording \
         WHERE status = 'stored' AND consent_recorded_at IS NULL AND meeting_id IS NOT NULL \
         ORDER BY stored_at, id LIMIT $1",
    )
    .bind(batch)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let mut done = 0;
    for id in pending {
        if record(deps, cx, id).await? {
            done += 1;
        }
    }
    Ok(done)
}
