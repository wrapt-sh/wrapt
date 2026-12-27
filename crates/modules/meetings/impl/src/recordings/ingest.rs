//! The `meetings.recording_ingest` consumer (plan D9): turns the synced Meet and Zoom recording
//! events into `recording` rows and `recording_source` rows, places each recording on a meeting
//! (D3) and enqueues its fetch. Replays are harmless: rows are upserted by `(provider,
//! provider_ref)` and a recording that moved on is never downgraded.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_integrations_api::events::{
    GOOGLE_MEET_RECORDING_SYNCED, GoogleMeetRecordingSyncedV1, ZOOM_RECORDING_SYNCED,
    ZoomRecordingFileV1, ZoomRecordingSyncedV1,
};
use wrapt_jobs::Jobs;

use super::matching::Matched;
use super::{enqueue_fetch, find_match};
use crate::SCHEMA;
use crate::deps::LateMeetings;
use crate::failure::Failure;
use crate::fence::dedupe;

/// The consumer name.
pub const RECORDING_INGEST_CONSUMER: &str = "meetings.recording_ingest";

/// Turns the synced recording events into `recording` rows and fetch jobs.
#[must_use]
pub fn recording_ingest_consumer(late: LateMeetings) -> ConsumerSpec {
    ConsumerSpec::new(
        RECORDING_INGEST_CONSUMER,
        EventFilter::Types(vec![GOOGLE_MEET_RECORDING_SYNCED, ZOOM_RECORDING_SYNCED]),
        Arc::new(Ingest(late)),
    )
}

struct Ingest(LateMeetings);

/// One recording part to upsert.
struct Found {
    provider: &'static str,
    provider_ref: String,
    conference_key: String,
    conference_started_at: Option<Timestamp>,
    conference_ended_at: Option<Timestamp>,
    started_at: Timestamp,
    ended_at: Timestamp,
    provider_file_id: String,
    recording_type: Option<String>,
    declared_size: Option<i64>,
    /// A Zoom part already known under another file of the same instance and start.
    zoom_instance: Option<String>,
}

/// Who found it.
struct Seen {
    connection_id: Uuid,
    owner_user_id: Option<Uuid>,
}

fn retryable<T: std::fmt::Display>(error: T) -> HandlerError {
    tracing::warn!(%error, "the recording ingest consumer failed");
    HandlerError::retryable("the meetings recording store is unavailable")
}

/// The Zoom `recording_type` preference for the one MP4 stored per part (plan D2); lower wins.
fn rank(recording_type: Option<&str>) -> u8 {
    match recording_type {
        Some("shared_screen_with_speaker_view") => 0,
        Some("shared_screen_with_speaker_view(CC)") => 1,
        Some("shared_screen_with_gallery_view") => 2,
        Some("active_speaker") => 3,
        Some("gallery_view") => 4,
        Some("speaker_view") => 5,
        _ => 6,
    }
}

/// The files that can be a part's video: MP4, not the full-resolution screen share (V1 shows the
/// screen inside the composed views) and not an audio-only file.
fn is_video(file: &ZoomRecordingFileV1) -> bool {
    file.file_type.eq_ignore_ascii_case("mp4")
        && !matches!(
            file.recording_type.as_deref(),
            Some("shared_screen" | "audio_only")
        )
}

/// One row per recording part of a Zoom instance, each with its preferred MP4.
fn zoom_parts(p: &ZoomRecordingSyncedV1) -> Vec<Found> {
    let mut groups: Vec<(i64, Vec<&ZoomRecordingFileV1>)> = Vec::new();
    for file in p.files.iter().filter(|f| is_video(f)) {
        let started = file.recording_start.unwrap_or(p.start_time);
        let key = started.as_jiff().as_second();
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, files)) => files.push(file),
            None => groups.push((key, vec![file])),
        }
    }
    groups.sort_by_key(|(k, _)| *k);
    groups
        .into_iter()
        .filter_map(|(_, mut files)| {
            files.sort_by(|a, b| {
                rank(a.recording_type.as_deref())
                    .cmp(&rank(b.recording_type.as_deref()))
                    .then_with(|| a.id.cmp(&b.id))
            });
            let file = files.first()?;
            let started = file.recording_start.unwrap_or(p.start_time);
            Some(Found {
                provider: "zoom_cloud",
                provider_ref: format!("{}/{}", p.meeting_uuid, file.id),
                conference_key: format!("zoom:{}", p.meeting_id),
                conference_started_at: Some(p.start_time),
                conference_ended_at: None,
                started_at: started,
                ended_at: file.recording_end.unwrap_or(started),
                provider_file_id: file.id.clone(),
                recording_type: file.recording_type.clone(),
                declared_size: i64::try_from(file.file_size).ok(),
                zoom_instance: Some(p.meeting_uuid.clone()),
            })
        })
        .collect()
}

impl EventHandler for Ingest {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the recording event type or version is unknown",
                ));
            }
            let (parts, seen) = match event.event_type.as_str() {
                GOOGLE_MEET_RECORDING_SYNCED => {
                    let p: GoogleMeetRecordingSyncedV1 =
                        serde_json::from_value(event.payload.clone()).map_err(|_| {
                            HandlerError::permanent("the Meet recording event payload is invalid")
                        })?;
                    let r = &p.recording;
                    let seen = Seen {
                        connection_id: p.connection_id,
                        owner_user_id: Some(p.owner_user_id),
                    };
                    let Some(code) = r.meeting_code.as_deref().filter(|c| !c.is_empty()) else {
                        // Without a code there is no conference key to match on.
                        tracing::info!("a Meet recording without a meeting code is not stored");
                        return self.record_only_dedupe(cx, event).await;
                    };
                    let found = Found {
                        provider: "meet_native",
                        provider_ref: r.name.clone(),
                        conference_key: format!("meet:{}", code.to_lowercase()),
                        conference_started_at: Some(r.conference_start),
                        conference_ended_at: Some(r.conference_end),
                        started_at: r.start,
                        ended_at: r.end,
                        provider_file_id: r.drive_file_id.clone(),
                        recording_type: None,
                        declared_size: None,
                        zoom_instance: None,
                    };
                    (vec![found], seen)
                }
                ZOOM_RECORDING_SYNCED => {
                    let p: ZoomRecordingSyncedV1 = serde_json::from_value(event.payload.clone())
                        .map_err(|_| {
                            HandlerError::permanent("the Zoom recording event payload is invalid")
                        })?;
                    let seen = Seen {
                        connection_id: p.connection_id,
                        owner_user_id: None,
                    };
                    (zoom_parts(&p), seen)
                }
                _ => return Err(HandlerError::unsupported("the event type is unknown")),
            };
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("meetings are not wired yet"))?;
            let jobs = deps
                .jobs
                .get()
                .ok_or_else(|| HandlerError::retryable("the jobs handle is not bound yet"))?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if !dedupe(&mut tx, cx.consumer(), event.id).await? {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            for part in &parts {
                upsert(&jobs, &mut tx, cx.ctx().now(), part, &seen)
                    .await
                    .map_err(retryable)?;
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}

impl Ingest {
    /// Marks the event handled without storing anything.
    async fn record_only_dedupe(&self, cx: &HandlerCtx, event: &Event) -> Result<(), HandlerError> {
        let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
            .await
            .map_err(retryable)?;
        dedupe(&mut tx, cx.consumer(), event.id).await?;
        tx.commit().await.map_err(retryable)?;
        Ok(())
    }
}

/// Upserts one part and its source, places it when it is not placed, and enqueues the fetch.
async fn upsert(
    jobs: &Jobs,
    tx: &mut Tx,
    now: Timestamp,
    found: &Found,
    seen: &Seen,
) -> Result<(), Failure> {
    // A Zoom part is one row per instance and start: a better file arriving later does not add
    // a second row for the same part.
    let known: Option<String> = match &found.zoom_instance {
        Some(uuid) => {
            sqlx::query_scalar(
                "SELECT provider_ref FROM meetings.recording \
                 WHERE provider = 'zoom_cloud' AND starts_with(provider_ref, $1 || '/') \
                   AND started_at = $2 ORDER BY first_seen_at, provider_ref LIMIT 1",
            )
            .bind(uuid)
            .bind(found.started_at)
            .fetch_optional(&mut **tx)
            .await?
        }
        None => None,
    };
    let provider_ref = known.as_deref().unwrap_or(&found.provider_ref);
    let (id, status, meeting_id): (Uuid, String, Option<Uuid>) = sqlx::query_as(
        "INSERT INTO meetings.recording (id, provider, provider_ref, conference_key, \
           conference_started_at, conference_ended_at, started_at, ended_at, provider_file_id, \
           recording_type, declared_size, status, first_seen_at, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'unmatched', $12, $12, $12) \
         ON CONFLICT (provider, provider_ref) DO UPDATE SET \
           conference_started_at = COALESCE(meetings.recording.conference_started_at, \
                                            EXCLUDED.conference_started_at), \
           conference_ended_at = COALESCE(meetings.recording.conference_ended_at, \
                                          EXCLUDED.conference_ended_at), \
           updated_at = EXCLUDED.updated_at \
         RETURNING id, status, meeting_id",
    )
    .bind(Uuid::now_v7())
    .bind(found.provider)
    .bind(provider_ref)
    .bind(&found.conference_key)
    .bind(found.conference_started_at)
    .bind(found.conference_ended_at)
    .bind(found.started_at)
    .bind(found.ended_at)
    .bind(&found.provider_file_id)
    .bind(&found.recording_type)
    .bind(found.declared_size)
    .bind(now)
    .fetch_one(&mut **tx)
    .await?;

    let new_source: bool = sqlx::query_scalar(
        "INSERT INTO meetings.recording_source (recording_id, connection_id, owner_user_id, seen_at) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (recording_id, connection_id) DO UPDATE SET \
           seen_at = EXCLUDED.seen_at, \
           owner_user_id = COALESCE(EXCLUDED.owner_user_id, meetings.recording_source.owner_user_id) \
         RETURNING (xmax = 0)",
    )
    .bind(id)
    .bind(seen.connection_id)
    .bind(seen.owner_user_id)
    .bind(now)
    .fetch_one(&mut **tx)
    .await?;

    // Place a recording that has no meeting yet; one that is placed stays where it is.
    let mut meeting = meeting_id;
    if meeting.is_none() && status == "unmatched" {
        match find_match(tx, &found.conference_key, found.started_at, found.ended_at).await? {
            Matched::One(m) => {
                sqlx::query(
                    "UPDATE meetings.recording SET meeting_id = $2, status = 'discovered', \
                       updated_at = $3 WHERE id = $1",
                )
                .bind(id)
                .bind(m)
                .bind(now)
                .execute(&mut **tx)
                .await?;
                meeting = Some(m);
            }
            Matched::Ambiguous | Matched::None => {}
        }
    }
    let Some(meeting) = meeting else {
        return Ok(());
    };
    mark_organiser_sources(tx, id, meeting).await?;
    // A connection that cannot see a file reads it as gone or forbidden. A connection seen for
    // the first time may see it: such a recording gets a new generation and a new fetch (review
    // M5). A retention purge is final and never matches.
    let reset: Option<i64> = if new_source {
        sqlx::query_scalar(
            "UPDATE meetings.recording SET status = 'discovered', generation = generation + 1, \
               skip_reason = NULL, failure_reason = NULL, attempts = 0, updated_at = $2 \
             WHERE id = $1 AND purge_reason IS NULL \
               AND ((status = 'skipped' AND skip_reason = 'removed_at_source') \
                 OR (status = 'failed' AND failure_reason = 'no_access')) \
             RETURNING generation",
        )
        .bind(id)
        .bind(now)
        .fetch_optional(&mut **tx)
        .await?
    } else {
        None
    };
    // Only a recording that waits for its fetch is enqueued: stored, failed, skipped and
    // purged ones keep their state.
    let waiting: Option<(String, i64)> =
        sqlx::query_as("SELECT status, generation FROM meetings.recording WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some((status, current)) = waiting
        && status == "discovered"
    {
        enqueue_fetch(jobs, tx, id, reset.unwrap_or(current)).await?;
    }
    Ok(())
}

/// Marks the sources whose Google account organises the meeting: the fetch tries them first.
pub(crate) async fn mark_organiser_sources(
    tx: &mut Tx,
    recording: Uuid,
    meeting: Uuid,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE meetings.recording_source rs SET account_is_organiser = EXISTS ( \
           SELECT 1 FROM meetings.participant p WHERE p.meeting_id = $2 AND p.role = 'organiser' \
             AND p.user_id IS NOT NULL AND p.user_id = rs.owner_user_id) \
         WHERE rs.recording_id = $1",
    )
    .bind(recording)
    .bind(meeting)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
