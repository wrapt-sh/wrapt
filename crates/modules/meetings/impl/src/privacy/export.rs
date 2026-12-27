//! `export`: what Meetings holds about a subject, for an access request (CC3 D9).
//!
//! Per meeting the subject took part in: the metadata (key, title, times, platform and the
//! subject's own participant row), the subject's own transcript lines, and a link to each packaged
//! recording valid for seven days. Every row carries the meeting's access rules, so the download
//! withholds what the downloading admin may not read.

use std::time::Duration;

use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::Ref;
use wrapt_privacy_api::{
    ExportBundle, ExportRow, ExportSection, PrivacyCtx, PrivacyError, RowAcl, RowVisibility,
    SubjectIdentifiers,
};

use super::needles::Needles;
use super::{MeetingsPrivacy, unavailable};

/// How long an exported recording link works.
const LINK_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

type Meta = (
    Uuid,
    i64,
    String,
    Option<String>,
    Option<String>,
    String,
    String,
    Vec<Uuid>,
    Option<String>,
    Uuid,
    String,
    String,
    String,
    bool,
);

fn acl_of(visibility: &str, principals: &[Uuid], class: Option<&str>, id: Uuid) -> RowAcl {
    RowAcl {
        visibility: if visibility == "org" {
            RowVisibility::Org
        } else {
            RowVisibility::Restricted
        },
        principals: principals.to_vec(),
        data_classes: class
            .and_then(|c| c.parse::<DataClass>().ok())
            .into_iter()
            .collect(),
        entity_id: Some(id),
    }
}

pub(super) async fn export(
    this: &MeetingsPrivacy,
    cx: &PrivacyCtx,
    s: &SubjectIdentifiers,
) -> Result<ExportBundle, PrivacyError> {
    let n = Needles::new(s)?;
    let mut tx = this.begin(cx).await?;
    let metas: Vec<Meta> = sqlx::query_as(
        "SELECT m.id, m.number, m.title, m.scheduled_start::text, m.scheduled_end::text, \
           m.platform, m.visibility, m.acl_principals, m.data_class, p.id, p.display_name, \
           p.role, p.response, p.attended \
         FROM meetings.participant p JOIN meetings.meeting m ON m.id = p.meeting_id \
         WHERE (p.email = ANY($1) OR p.user_id = ANY($2) OR p.person_ref = ANY($3)) \
           AND m.merged_into IS NULL AND m.deleted_at IS NULL \
         ORDER BY m.scheduled_start NULLS LAST, m.id",
    )
    .bind(&n.emails)
    .bind(&n.users)
    .bind(&n.person_refs)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let participants: Vec<Uuid> = metas.iter().map(|m| m.9).collect();
    let meeting_ids: Vec<Uuid> = metas.iter().map(|m| m.0).collect();

    let lines: Vec<(Uuid, i64, i64, i64, String)> = sqlx::query_as(
        "SELECT m.id, m.number, s.start_ms, s.end_ms, s.text FROM meetings.transcript_segment s \
         JOIN meetings.transcript_speaker sp ON sp.id = s.speaker_id \
         JOIN meetings.transcript t ON t.id = s.transcript_id AND t.is_current \
         JOIN meetings.meeting m ON m.id = t.meeting_id \
         WHERE sp.participant_id = ANY($1) ORDER BY m.id, s.start_ms, s.seq",
    )
    .bind(&participants)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;

    type Rec = (Uuid, i64, Uuid, String, Option<String>, String);
    let recordings: Vec<Rec> = sqlx::query_as(
        "SELECT m.id, m.number, r.id, r.started_at::text, \
           (SELECT i.owner_ref FROM meetings.recording_ingest i WHERE i.recording_id = r.id \
              AND i.generation = r.generation AND i.kind = 'package'), \
           r.package_prefix \
         FROM meetings.recording r JOIN meetings.meeting m ON m.id = r.meeting_id \
         WHERE m.id = ANY($1) AND r.status = 'stored' AND r.package_state = 'ready' \
           AND r.package_prefix IS NOT NULL ORDER BY m.id, r.started_at, r.id",
    )
    .bind(&meeting_ids)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;

    let acl_for = |id: Uuid| {
        metas
            .iter()
            .find(|m| m.0 == id)
            .map(|m| acl_of(&m.6, &m.7, m.8.as_deref(), id))
    };
    let meeting_rows: Vec<ExportRow> = metas
        .iter()
        .map(|m| ExportRow {
            acl: Some(acl_of(&m.6, &m.7, m.8.as_deref(), m.0)),
            data: json!({
                "ref": format!("M-{}", m.1),
                "title": m.2,
                "scheduled_start": m.3,
                "scheduled_end": m.4,
                "platform": m.5,
                "participant": {
                    "display_name": m.10, "role": m.11, "response": m.12, "attended": m.13,
                },
            }),
        })
        .collect();
    let line_rows: Vec<ExportRow> = lines
        .iter()
        .map(|(id, number, start, end, text)| ExportRow {
            acl: acl_for(*id),
            data: json!({"ref": format!("M-{number}"), "start_ms": start, "end_ms": end, "text": text}),
        })
        .collect();

    // One link per packaged part, with no transaction open while Files answers.
    let mut recording_rows = Vec::with_capacity(recordings.len());
    for (meeting, number, recording, started, owner, prefix) in recordings {
        let key = format!("M-{number}");
        let owner: Ref =
            owner.as_deref().unwrap_or(&key).parse().map_err(|_| {
                PrivacyError::Unavailable("a recording owner is unreadable".to_owned())
            })?;
        let grant = this
            .deps
            .files
            .media_grant(&cx.ctx, &owner, &prefix, LINK_TTL)
            .await
            .map_err(unavailable)?;
        recording_rows.push(ExportRow {
            acl: acl_for(meeting),
            data: json!({
                "ref": key,
                "recording_id": recording,
                "started_at": started,
                "link": format!("{}master.m3u8", grant.base_url),
                "expires_at": grant.expires_at,
            }),
        });
    }

    let mut bundle = ExportBundle::new(wrapt_meetings_api::MODULE);
    for (store, rows) in [
        ("meetings.meeting", meeting_rows),
        ("meetings.transcript_segment", line_rows),
        ("meetings.recording", recording_rows),
    ] {
        if !rows.is_empty() {
            bundle.sections.push(ExportSection {
                store: store.to_owned(),
                rows,
            });
        }
    }
    Ok(bundle)
}
