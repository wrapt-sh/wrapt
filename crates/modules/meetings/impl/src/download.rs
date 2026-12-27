//! Transcript download (CC3 plan D14, MTG-FR-28): the current transcript of the primary note as
//! TXT, Markdown or WebVTT, with the speakers' names and the transcript clock. The meeting ACL
//! applies as for the transcript read, agents are refused as for the captions, and every download
//! is audited (MTG-FR-77).

use std::collections::HashMap;

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};
use wrapt_meetings_api::dto::TranscriptFile;
use wrapt_meetings_api::{MeetingsError, TranscriptFormat};

use crate::SCHEMA;
use crate::access::{is_agent, load_visible, unavailable};
use crate::deps::MeetingsDeps;
use crate::media::clock::PartClock;
use crate::media::tracks::{self, Line};
use crate::read::speakers_of;
use crate::settings::ensure_enabled;

fn hms(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

pub(crate) async fn transcript_download(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    format: TranscriptFormat,
) -> Result<TranscriptFile, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    if is_agent(cx.principal()) {
        return Err(MeetingsError::Forbidden);
    }
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let row = match load_visible(&mut tx, cx.principal(), key, false).await {
        Ok(row) => row,
        Err(e) => {
            tx.rollback().await.map_err(unavailable)?;
            return Err(e);
        }
    };
    let transcript: Option<Uuid> = match row.primary_capture_id {
        Some(capture) => sqlx::query_scalar(
            "SELECT t.id FROM meetings.transcript t \
             JOIN meetings.capture c ON c.id = t.capture_id \
             WHERE t.capture_id = $1 AND t.meeting_id = $2 AND t.is_current \
               AND (c.status = 'imported' OR c.content_kept)",
        )
        .bind(capture)
        .bind(row.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?,
        None => None,
    };
    let Some(transcript) = transcript else {
        tx.rollback().await.map_err(unavailable)?;
        return Err(MeetingsError::NotFound);
    };
    let names: HashMap<Uuid, String> = speakers_of(&mut tx, transcript)
        .await?
        .into_iter()
        .map(|s| (s.id, s.display_name))
        .collect();
    let rows: Vec<(Option<Uuid>, i64, i64, String)> = sqlx::query_as(
        "SELECT speaker_id, start_ms, end_ms, text FROM meetings.transcript_segment \
         WHERE transcript_id = $1 ORDER BY seq",
    )
    .bind(transcript)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let lines: Vec<Line> = rows
        .into_iter()
        .map(|(speaker, start_ms, end_ms, text)| Line {
            start_ms,
            end_ms,
            speaker: speaker
                .and_then(|s| names.get(&s).cloned())
                .unwrap_or_else(|| "Other participant".to_owned()),
            text,
        })
        .collect();

    let (extension, content_type, body) = match format {
        TranscriptFormat::Txt => (
            "txt",
            "text/plain; charset=utf-8",
            lines
                .iter()
                .map(|l| format!("[{}] {}: {}\n", hms(l.start_ms), l.speaker, l.text))
                .collect::<String>(),
        ),
        TranscriptFormat::Md => (
            "md",
            "text/markdown; charset=utf-8",
            format!(
                "# {}\n\n{}",
                row.title,
                lines
                    .iter()
                    .map(|l| format!("**[{}] {}:** {}\n\n", hms(l.start_ms), l.speaker, l.text))
                    .collect::<String>()
            ),
        ),
        TranscriptFormat::Vtt => {
            let whole = PartClock {
                id: Uuid::nil(),
                started_ms: 0,
                duration_ms: i64::MAX / 4,
                offset_ms: 0,
            };
            (
                "vtt",
                "text/vtt; charset=utf-8",
                tracks::webvtt(&tracks::cues(&lines, &whole)),
            )
        }
    };

    audit::record(
        &mut tx,
        AuditDraft::new(
            AuditCategory::SensitiveRead,
            "meetings.transcript.downloaded",
            AuditOutcome::Success,
        )
        .subject(
            row.key()
                .parse::<wrapt_core::refs::Ref>()
                .map_err(|_| MeetingsError::Unavailable)?,
            row.id,
        )
        .details(json!({"format": format.as_str(), "segments": lines.len()})),
    )
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(TranscriptFile {
        filename: format!("{}-transcript.{extension}", row.key()),
        content_type,
        body,
    })
}
