//! The playback manifest, captions and speaker timeline (CC3 plan D5). All three apply the
//! meeting ACL, refuse agents, and read the current transcript on every request, so a speaker
//! rename, a purge or an erasure takes effect at once.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::json;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};
use wrapt_meetings_api::MeetingsError;
use wrapt_meetings_api::dto::{
    CaptionTrack, ClockPart, MediaChapter, MediaClock, MediaGap, MediaManifest, MediaPart,
    MediaSource, MediaStatus, MediaTimeline, SpeakingInterval,
};

use super::clock::{self, PartClock};
use super::tracks::{self, Line};
use crate::SCHEMA;
use crate::access::{is_agent, load_visible, unavailable};
use crate::deps::MeetingsDeps;
use crate::meeting::MeetingRow;
use crate::read::speakers_of;
use crate::settings::ensure_enabled;

/// How long a playback grant lasts (ADR-0041 line 153).
const PLAYBACK_TTL: Duration = Duration::from_secs(4 * 60 * 60);
/// The language label of the generated captions (M1 labels the track `en`).
const CAPTION_LANG: &str = "en";

/// A stored recording of the meeting, with what the manifest needs of its package.
#[derive(Debug, Clone, FromRow)]
struct Part {
    id: Uuid,
    started_at: Timestamp,
    ended_at: Timestamp,
    duration_ms: Option<i64>,
    package_state: String,
    package_prefix: Option<String>,
    probe: Option<serde_json::Value>,
    bundle_owner: Option<String>,
}

impl Part {
    fn ready(&self) -> bool {
        self.package_state == "ready" && self.package_prefix.is_some()
    }

    fn duration(&self) -> i64 {
        self.duration_ms
            .unwrap_or_else(|| (ms(self.ended_at) - ms(self.started_at)).max(0))
    }

    fn probe_flag(&self, key: &str) -> bool {
        self.probe
            .as_ref()
            .and_then(|p| p.get(key))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }
}

fn ms(t: Timestamp) -> i64 {
    i64::try_from(t.as_nanosecond().div_euclid(1_000_000)).unwrap_or(i64::MAX)
}

/// The current transcript of the meeting's primary capture: its id and absolute anchor.
async fn transcript_of(
    tx: &mut Tx,
    row: &MeetingRow,
) -> Result<Option<(Uuid, Option<Timestamp>)>, MeetingsError> {
    let Some(primary) = row.primary_capture_id else {
        return Ok(None);
    };
    sqlx::query_as(
        "SELECT t.id, t.started_at FROM meetings.transcript t \
         JOIN meetings.capture c ON c.id = t.capture_id \
         WHERE t.capture_id = $1 AND t.meeting_id = $2 AND t.is_current \
           AND (c.status = 'imported' OR c.content_kept) \
           AND EXISTS (SELECT 1 FROM meetings.transcript_segment s WHERE s.transcript_id = t.id)",
    )
    .bind(primary)
    .bind(row.id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)
}

/// The stored recordings of the meeting by start.
async fn parts_of(tx: &mut Tx, meeting: Uuid) -> Result<Vec<Part>, MeetingsError> {
    sqlx::query_as(
        "SELECT r.id, r.started_at, r.ended_at, r.duration_ms, r.package_state, r.package_prefix, \
           r.probe, \
           (SELECT i.owner_ref FROM meetings.recording_ingest i WHERE i.recording_id = r.id \
              AND i.generation = r.generation AND i.kind = 'package') AS bundle_owner \
         FROM meetings.recording r WHERE r.meeting_id = $1 AND r.status = 'stored' \
         ORDER BY r.started_at, r.id",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)
}

/// The transcript lines on the absolute clock, with the speakers' display names.
async fn lines_of(tx: &mut Tx, transcript: Uuid, anchor: i64) -> Result<Vec<Line>, MeetingsError> {
    let names: HashMap<Uuid, String> = speakers_of(tx, transcript)
        .await?
        .into_iter()
        .map(|s| (s.id, s.display_name))
        .collect();
    let rows: Vec<(Option<Uuid>, i64, i64, String)> = sqlx::query_as(
        "SELECT speaker_id, start_ms, end_ms, text FROM meetings.transcript_segment \
         WHERE transcript_id = $1 ORDER BY seq",
    )
    .bind(transcript)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(rows
        .into_iter()
        .map(|(speaker, start, end, text)| Line {
            start_ms: anchor + start,
            end_ms: anchor + end,
            speaker: speaker
                .and_then(|s| names.get(&s).cloned())
                .unwrap_or_else(|| "Other participant".to_owned()),
            text,
        })
        .collect())
}

fn clocks(parts: &[Part]) -> Vec<PartClock> {
    clock::layout(
        &parts
            .iter()
            .filter(|p| p.ready())
            .map(|p| (p.id, ms(p.started_at), p.duration()))
            .collect::<Vec<_>>(),
    )
}

fn subject(row: &MeetingRow) -> Result<Ref, MeetingsError> {
    row.key().parse().map_err(|_| MeetingsError::Unavailable)
}

/// Common start: the kill switch, agents refused, the meeting readable, a stored recording.
async fn open(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
) -> Result<(Tx, MeetingRow, Vec<Part>), MeetingsError> {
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
    let parts = parts_of(&mut tx, row.id).await?;
    if parts.is_empty() {
        tx.rollback().await.map_err(unavailable)?;
        return Err(MeetingsError::NotFound);
    }
    Ok((tx, row, parts))
}

/// A hook run once between the manifest's authorization and its grant calls (test builds with the
/// `test-hooks` feature only): it changes the meeting's access in that gap.
#[cfg(feature = "test-hooks")]
pub mod hooks {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    use futures_core::future::BoxFuture;
    use uuid::Uuid;

    type Hook = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

    static AFTER_AUTHORIZATION: LazyLock<Mutex<HashMap<Uuid, Hook>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    /// Runs `hook` once after the next manifest for `meeting` was authorized.
    #[allow(clippy::unwrap_used)]
    pub fn after_authorization(
        meeting: Uuid,
        hook: impl FnOnce() -> BoxFuture<'static, ()> + Send + 'static,
    ) {
        AFTER_AUTHORIZATION
            .lock()
            .unwrap()
            .insert(meeting, Box::new(hook));
    }

    #[allow(clippy::unwrap_used)]
    pub(super) async fn run_after_authorization(meeting: Uuid) {
        let hook = AFTER_AUTHORIZATION.lock().unwrap().remove(&meeting);
        if let Some(hook) = hook {
            hook().await;
        }
    }
}

pub(crate) async fn manifest(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
) -> Result<MediaManifest, MeetingsError> {
    // The grants are issued as of this moment, taken before the authorization reads: an access
    // change that the reads below did not see commits after it, and so does the revocation it
    // causes, which then refuses these grants however late they are minted.
    let authorized_at = deps.clock.now();
    let (mut tx, row, parts) = open(deps, cx, key).await?;
    let transcript = transcript_of(&mut tx, &row).await?;
    let anchor = transcript.and_then(|(_, at)| at);
    let chapters: Vec<(String, i64)> = match transcript {
        Some((id, _)) => sqlx::query_as(
            "SELECT title, start_ms FROM meetings.chapter WHERE transcript_id = $1 ORDER BY seq",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?,
        None => Vec::new(),
    };
    tx.rollback().await.map_err(unavailable)?;
    #[cfg(feature = "test-hooks")]
    hooks::run_after_authorization(row.id).await;

    // One grant per packaged part, with no transaction open while Files answers.
    let system = Ctx::system("meetings.media", deps.clock.clone());
    let ready: Vec<&Part> = parts.iter().filter(|p| p.ready()).collect();
    let mut grants = Vec::with_capacity(ready.len());
    for part in &ready {
        let owner: Ref = match part.bundle_owner.as_deref() {
            Some(owner) => owner.parse().map_err(|_| MeetingsError::Unavailable)?,
            None => subject(&row)?,
        };
        let prefix = part.package_prefix.as_deref().unwrap_or_default();
        let grant = deps
            .files
            .media_grant_authorized(&system, &owner, prefix, PLAYBACK_TTL, authorized_at)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "a playback grant could not be issued");
                MeetingsError::Unavailable
            })?;
        grants.push(grant);
    }

    // Every grant is audited (ADR-0041 line 153): the recording and the lifetime, never the URL.
    if !grants.is_empty() {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
        for (part, grant) in ready.iter().zip(&grants) {
            audit::record(
                &mut tx,
                AuditDraft::new(
                    AuditCategory::SensitiveRead,
                    "meetings.media_accessed",
                    AuditOutcome::Success,
                )
                .subject(subject(&row)?, row.id)
                .details(json!({
                    "kind": "grant",
                    "recording_id": part.id,
                    "ttl_secs": PLAYBACK_TTL.as_secs(),
                    "expires_at": grant.expires_at,
                })),
            )
            .await
            .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)?;
    }

    let layout = clocks(&parts);
    let meeting_key = row.key();
    let caption_url =
        |id: Uuid| format!("/api/v1/meetings/{meeting_key}/media/captions.vtt?part={id}");
    let mut media_parts = Vec::with_capacity(ready.len());
    for ((part, grant), at) in ready.iter().zip(&grants).zip(&layout) {
        media_parts.push(MediaPart {
            recording_id: part.id,
            started_at: part.started_at,
            ended_at: part.ended_at,
            offset_ms: at.offset_ms,
            duration_ms: at.duration_ms,
            hls: format!("{}master.m3u8", grant.base_url),
            thumbnails: part
                .probe_flag("has_video")
                .then(|| format!("{}thumbs.vtt", grant.base_url)),
            waveform: Some(format!("{}peaks.json", grant.base_url)),
            has_video: part.probe_flag("has_video"),
            has_audio: part.probe_flag("has_audio"),
            captions: vec![CaptionTrack {
                lang: CAPTION_LANG.to_owned(),
                url: caption_url(part.id),
            }],
        });
    }
    let gaps: Vec<MediaGap> = ready
        .windows(2)
        .filter(|w| w[1].started_at > w[0].ended_at)
        .map(|w| MediaGap {
            after_part: w[0].id,
            from: w[0].ended_at,
            to: w[1].started_at,
        })
        .collect();
    let sources: Vec<MediaSource> = media_parts
        .iter()
        .enumerate()
        .map(|(i, p)| MediaSource {
            id: if i == 0 {
                "primary".to_owned()
            } else {
                p.recording_id.to_string()
            },
            role: if i == 0 { "primary" } else { "part" }.to_owned(),
            recording_id: p.recording_id,
            hls: p.hls.clone(),
            audio: p.has_audio,
        })
        .collect();

    let anchor_ms = anchor.map(ms);
    let chapters = chapters
        .into_iter()
        .map(|(title, start_ms)| MediaChapter {
            playback_ms: anchor_ms
                .and_then(|a| clock::transcript_to_playback(&layout, a, start_ms).ms()),
            title,
            start_ms,
        })
        .collect();

    let stream = |flag: &str| {
        if ready.iter().any(|p| p.probe_flag(flag)) {
            "ready"
        } else if parts.iter().any(|p| {
            matches!(
                p.package_state.as_str(),
                "none" | "pending" | "processing" | "waiting_toolchain"
            )
        }) {
            "processing"
        } else {
            "none"
        }
    };
    let status = MediaStatus {
        video: stream("has_video").to_owned(),
        audio: stream("has_audio").to_owned(),
        captions: if transcript.is_some() {
            "ready"
        } else {
            "none"
        }
        .to_owned(),
    };
    let first = media_parts.first();
    Ok(MediaManifest {
        meeting: meeting_key.clone(),
        duration_ms: clock::total_ms(&layout),
        status,
        sources,
        gaps,
        captions: first.map(|p| p.captions.clone()).unwrap_or_default(),
        timeline: (!media_parts.is_empty())
            .then(|| format!("/api/v1/meetings/{meeting_key}/media/timeline.json")),
        waveform: first.and_then(|p| p.waveform.clone()),
        thumbnails: first.and_then(|p| p.thumbnails.clone()),
        chapters,
        clock: MediaClock {
            transcript_started_at: anchor,
            parts: media_parts
                .iter()
                .map(|p| ClockPart {
                    recording_id: p.recording_id,
                    started_at: p.started_at,
                    ended_at: p.ended_at,
                    offset_ms: p.offset_ms,
                    duration_ms: p.duration_ms,
                })
                .collect(),
        },
        expires_at: grants.iter().map(|g| g.expires_at).min(),
        parts: media_parts,
    })
}

/// Private meetings audit the generated tracks (MTG-FR-77); the entry names the kind and the
/// counts, never the words.
async fn audit_read(
    tx: &mut Tx,
    row: &MeetingRow,
    kind: &str,
    count: usize,
) -> Result<(), MeetingsError> {
    audit::record(
        tx,
        AuditDraft::new(
            AuditCategory::SensitiveRead,
            "meetings.media_accessed",
            AuditOutcome::Success,
        )
        .subject(subject(row)?, row.id)
        .details(json!({"kind": kind, "items": count})),
    )
    .await
    .map_err(unavailable)?;
    Ok(())
}

pub(crate) async fn captions(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    part: Option<Uuid>,
) -> Result<String, MeetingsError> {
    let (mut tx, row, parts) = open(deps, cx, key).await?;
    let chosen = match part {
        Some(id) => parts.iter().find(|p| p.id == id),
        None => parts.iter().find(|p| p.ready()).or_else(|| parts.first()),
    };
    let Some(chosen) = chosen else {
        tx.rollback().await.map_err(unavailable)?;
        return Err(MeetingsError::NotFound);
    };
    let at = PartClock {
        id: chosen.id,
        started_ms: ms(chosen.started_at),
        duration_ms: chosen.duration(),
        offset_ms: 0,
    };
    let vtt = match transcript_of(&mut tx, &row).await? {
        Some((id, Some(anchor))) => {
            let lines = lines_of(&mut tx, id, ms(anchor)).await?;
            tracks::webvtt(&tracks::cues(&lines, &at))
        }
        _ => tracks::webvtt(&[]),
    };
    if row.is_private() {
        audit_read(&mut tx, &row, "captions", vtt.matches("-->").count()).await?;
        tx.commit().await.map_err(unavailable)?;
    } else {
        tx.rollback().await.map_err(unavailable)?;
    }
    Ok(vtt)
}

pub(crate) async fn timeline(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
) -> Result<MediaTimeline, MeetingsError> {
    let (mut tx, row, parts) = open(deps, cx, key).await?;
    let layout = clocks(&parts);
    let speaking = match transcript_of(&mut tx, &row).await? {
        Some((id, Some(anchor))) => {
            let lines = lines_of(&mut tx, id, ms(anchor)).await?;
            tracks::speaking(&lines, &layout)
        }
        _ => Vec::new(),
    };
    if row.is_private() {
        audit_read(&mut tx, &row, "timeline", speaking.len()).await?;
        tx.commit().await.map_err(unavailable)?;
    } else {
        tx.rollback().await.map_err(unavailable)?;
    }
    Ok(MediaTimeline {
        speaking: speaking
            .into_iter()
            .map(|s| SpeakingInterval {
                start_ms: s.start_ms,
                end_ms: s.end_ms,
                speaker: s.speaker,
            })
            .collect(),
        screen: Vec::new(),
        presence: Vec::new(),
    })
}
