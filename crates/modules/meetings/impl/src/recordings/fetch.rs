//! The `meetings.fetch_recording` job (plan D4, D4a, D4b, D5, D9): re-checks that the meeting may
//! be recorded, re-reads the provider's metadata, sets `fetching` (and the meeting's private class,
//! before any byte is read), streams the original into Files and records it as `stored`.
//!
//! No transaction is open while a provider or Files is called.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_files_api::{FilesError, IngestDraft, Purpose};
use wrapt_integrations_api::{
    ByteStream, ConnectionId, DriveFileRead, IntegrationsError, ZoomRecordingRead,
};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec};
use wrapt_meetings_api::RecordingProvider;
use wrapt_meetings_api::events::{
    CAPTURE_FAILED, CaptureFailedV1, MEETING_RECORDED, MeetingRecordedV1,
};

use super::ledger;
use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::events::emit;
use crate::failure::Failure;
use crate::meeting::{self, MeetingRow};
use crate::settings::{RECORDINGS_MAX_BYTES, ensure_enabled};

/// The job kind.
pub const FETCH_RECORDING_KIND: &str = "meetings.fetch_recording";

const MAX_ATTEMPTS: u32 = 6;
const PROCESSING_DELAY: Duration = Duration::from_secs(5 * 60);

#[derive(Deserialize)]
struct Args {
    recording_id: Uuid,
    /// The generation the job was enqueued for; a job without one (queued before the fence)
    /// takes the recording's current generation.
    #[serde(default)]
    generation: Option<i64>,
}

struct Fetch(MeetingsDeps);

impl JobHandler for Fetch {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: Args = job.args()?;
            let cx = Ctx::system(FETCH_RECORDING_KIND, self.0.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run(&self.0, job, &cx, args.recording_id, args.generation) => result,
            }
        })
    }
}

/// `meetings.fetch_recording {recording_id}`: copies one recording's original into the store.
#[must_use]
pub fn fetch_recording_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: FETCH_RECORDING_KIND,
            queue: "media",
            max_attempts: MAX_ATTEMPTS,
            timeout: Duration::from_secs(2 * 60 * 60),
            critical: false,
        },
        Arc::new(Fetch(deps)),
    )
}

// ---- errors -----------------------------------------------------------------------------

/// Why an attempt ended before the recording was stored.
enum Stop {
    /// Try again later while attempts remain; the code is the reason if none do.
    Transient(&'static str),
    /// The recording failed for good.
    Failed(&'static str),
    /// The provider no longer has the file.
    Gone,
    /// Run again later without using the attempt.
    Later(Duration),
    /// An unexpected failure of the store of Meetings itself.
    Internal(Failure),
    /// Nothing to do (the row moved on, or the work is done).
    Done,
}

impl<E: Into<Failure>> From<E> for Stop {
    fn from(e: E) -> Self {
        Self::Internal(e.into())
    }
}

// ---- rows -------------------------------------------------------------------------------

#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct Rec {
    pub(super) id: Uuid,
    pub(super) meeting_id: Option<Uuid>,
    provider: String,
    provider_ref: String,
    provider_file_id: String,
    pub(super) status: String,
    pub(super) generation: i64,
    pub(super) file_id: Option<Uuid>,
    purge_due_at: Option<Timestamp>,
    duration_ms: Option<i64>,
    pub(super) package_state: String,
    pub(super) package_file_id: Option<Uuid>,
}

const REC_COLUMNS: &str = "id, meeting_id, provider, provider_ref, \
    provider_file_id, status, generation, file_id, purge_due_at, duration_ms, package_state, \
    package_file_id";

/// What the meeting's rules and privacy say about fetching (plan D4).
pub(super) enum Eligibility {
    Go,
    /// Classification pending: try again when the sweep or the classify job moves it on.
    Wait,
    /// The meeting is skipped; the reason is the meeting's.
    Skip(String),
    /// Merged away or purged: there is nothing to record on.
    Gone,
}

pub(super) fn eligibility(row: &MeetingRow) -> Eligibility {
    if row.merged_into.is_some() || row.purged_at.is_some() {
        return Eligibility::Gone;
    }
    if row.record_decision == "skip" {
        return Eligibility::Skip(
            row.decision_reason
                .clone()
                .unwrap_or_else(|| "skipped".to_owned()),
        );
    }
    if !row.classified() {
        return Eligibility::Wait;
    }
    Eligibility::Go
}

/// The recording and its meeting, both locked (meeting first, as a merge locks them).
pub(super) struct Locked {
    pub(super) tx: Tx,
    pub(super) rec: Rec,
    pub(super) meeting: MeetingRow,
}

pub(super) async fn lock(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
) -> Result<Option<Locked>, Failure> {
    for _ in 0..5 {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        let meeting_id: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT meeting_id FROM meetings.recording WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(Some(meeting_id)) = meeting_id else {
            tx.rollback().await?;
            return Ok(None);
        };
        let meeting = meeting::load(&mut tx, meeting_id, true).await?;
        let rec: Rec = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {REC_COLUMNS} FROM meetings.recording WHERE id = $1 FOR UPDATE"
        )))
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if rec.meeting_id == Some(meeting_id) {
            return Ok(Some(Locked { tx, rec, meeting }));
        }
        // A merge moved the recording while we waited: lock the survivor instead.
        tx.rollback().await?;
    }
    Ok(None)
}

// ---- the job ----------------------------------------------------------------------------

async fn run(
    deps: &MeetingsDeps,
    job: &JobCtx,
    cx: &Ctx,
    id: Uuid,
    generation: Option<i64>,
) -> Result<(), JobError> {
    if ensure_enabled(&deps.settings, cx.principal()).is_err() {
        // Meetings are switched off: the recording waits as `discovered`.
        return Ok(());
    }
    match attempt(deps, cx, id, generation).await {
        Ok(()) | Err(Stop::Done) => Ok(()),
        Err(Stop::Later(delay)) => Err(JobError::snooze(delay)),
        Err(Stop::Internal(f)) if job.attempt() >= job.max_attempts() => {
            // The last attempt: the owner hears of it instead of the job vanishing.
            tracing::warn!(error = %f, "the recording fetch failed on its last attempt");
            finish_failed(deps, cx, id, generation, "internal_error").await
        }
        Err(Stop::Internal(f)) => Err(f.job_error()),
        Err(Stop::Failed(reason)) => finish_failed(deps, cx, id, generation, reason).await,
        Err(Stop::Gone) => finish_gone(deps, cx, id, generation).await,
        Err(Stop::Transient(reason)) => {
            if job.attempt() >= job.max_attempts() {
                finish_failed(deps, cx, id, generation, reason).await
            } else {
                Err(JobError::retryable(format!(
                    "recording fetch attempt {} failed ({reason})",
                    job.attempt()
                )))
            }
        }
    }
}

async fn finish_failed(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
    generation: Option<i64>,
    reason: &'static str,
) -> Result<(), JobError> {
    let admins = crate::process::generate::admin_ids(deps, cx)
        .await
        .map_err(|f| f.job_error())?;
    mark_failed(deps, cx, id, generation, reason, admins)
        .await
        .map_err(|f| f.job_error())
}

/// Records the failure, drops the class the video no longer earns and tells the meeting owner
/// and the admins (the Inbox item `meetings.recording_failed`).
async fn mark_failed(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
    generation: Option<i64>,
    reason: &'static str,
    admins: Vec<Uuid>,
) -> Result<(), Failure> {
    let Some(mut l) = lock(deps, cx, id).await? else {
        return Ok(());
    };
    if !matches!(l.rec.status.as_str(), "discovered" | "fetching")
        || generation.is_some_and(|g| g != l.rec.generation)
    {
        l.tx.rollback().await?;
        return Ok(());
    }
    sqlx::query(
        "UPDATE meetings.recording SET status = 'failed', failure_reason = $2, updated_at = $3 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(reason)
    .bind(cx.now())
    .execute(&mut *l.tx)
    .await?;
    meeting::refresh_acl(deps, &mut l.tx, l.meeting.id).await?;
    let facts = meeting::facts(&mut l.tx, l.meeting.id).await?;
    let mut recipients = admins;
    recipients.extend(l.meeting.owner_user_id);
    recipients.sort_unstable();
    recipients.dedup();
    emit(
        deps,
        &mut l.tx,
        &facts,
        CAPTURE_FAILED,
        &CaptureFailedV1 {
            meeting_id: l.meeting.id,
            meeting: l.meeting.key(),
            capture_id: id,
            note_id: String::new(),
            reason: reason.to_owned(),
            owner_id: facts.owner,
            visibility: facts.privacy,
            title: facts.event_title(),
            stage: None,
            recipients,
            source: Some("recording".to_owned()),
        },
    )
    .await?;
    l.tx.commit().await?;
    Ok(())
}

/// The provider no longer has the file: the recording is skipped (plan D9).
async fn finish_gone(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
    generation: Option<i64>,
) -> Result<(), JobError> {
    let result: Result<(), Failure> = async {
        let Some(mut l) = lock(deps, cx, id).await? else {
            return Ok(());
        };
        if matches!(l.rec.status.as_str(), "discovered" | "fetching")
            && generation.is_none_or(|g| g == l.rec.generation)
        {
            sqlx::query(
                "UPDATE meetings.recording SET status = 'skipped', skip_reason = 'removed_at_source', \
                   updated_at = $2 WHERE id = $1",
            )
            .bind(id)
            .bind(cx.now())
            .execute(&mut *l.tx)
            .await?;
            meeting::refresh_acl(deps, &mut l.tx, l.meeting.id).await?;
        }
        l.tx.commit().await?;
        Ok(())
    }
    .await;
    result.map_err(|f| f.job_error())
}

/// One attempt: everything up to and including the store.
async fn attempt(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
    job_generation: Option<i64>,
) -> Result<(), Stop> {
    // (a) Lock, check eligibility, collect what the provider calls need.
    let Some(mut l) = lock(deps, cx, id).await? else {
        return Err(Stop::Done);
    };
    if l.rec.status == "purged" {
        // A purge owed to Files (the meeting became ineligible while bytes streamed).
        let owed = l.rec.purge_due_at.is_some();
        let file = l.rec.file_id;
        l.tx.rollback().await?;
        if let (true, Some(file)) = (owed, file) {
            serve_purge(deps, cx, id, file).await?;
        }
        return Err(Stop::Done);
    }
    if !matches!(l.rec.status.as_str(), "discovered" | "fetching") {
        l.tx.rollback().await?;
        return Err(Stop::Done);
    }
    if job_generation.is_some_and(|g| g != l.rec.generation) {
        // The recording moved on to another generation: this job is stale and does nothing.
        l.tx.rollback().await?;
        return Err(Stop::Done);
    }
    match eligibility(&l.meeting) {
        Eligibility::Go => {}
        Eligibility::Wait => {
            l.tx.rollback().await?;
            return Err(Stop::Done);
        }
        Eligibility::Gone => {
            l.tx.rollback().await?;
            return Err(Stop::Done);
        }
        Eligibility::Skip(reason) => {
            sqlx::query(
                "UPDATE meetings.recording SET status = 'skipped', skip_reason = $2, updated_at = $3 \
                 WHERE id = $1",
            )
            .bind(id)
            .bind(&reason)
            .bind(cx.now())
            .execute(&mut *l.tx)
            .await?;
            meeting::refresh_acl(deps, &mut l.tx, l.meeting.id).await?;
            l.tx.commit().await?;
            return Err(Stop::Done);
        }
    }
    let rec = l.rec.clone();
    let generation = rec.generation;
    let sources = sources_of(&mut l.tx, &rec, l.meeting.id).await?;
    // The owner and reference of an earlier attempt of this generation win over the meeting's
    // own (a merge may have moved the recording since).
    let (owner_text, ingest_ref) = match ledger::planned(&mut l.tx, id, generation).await? {
        Some(planned) => planned,
        None => (l.meeting.key(), ingest_ref_of(&rec)),
    };
    l.tx.rollback().await?;
    let owner: Ref = owner_text
        .parse()
        .map_err(|_| Stop::Internal(Failure::Invalid("bad ingest owner")))?;

    // A previous attempt may have published the file and died before recording it.
    match deps.files.ingested(cx, &owner, &ingest_ref).await {
        Ok(Some(meta)) => {
            return store(deps, cx, id, generation, meta, rec.duration_ms).await;
        }
        Ok(None) => {}
        Err(FilesError::Unavailable | FilesError::Internal) => {
            return Err(Stop::Transient("store_unavailable"));
        }
        Err(_) => return Err(Stop::Failed("store_rejected")),
    }

    // (b) The provider's metadata, and the source that serves the bytes.
    let mut source = read_provider(deps, cx, &rec, &sources).await?;
    // (c) The size limit, before any byte moves.
    let max = u64::try_from(deps.settings.get(&RECORDINGS_MAX_BYTES)).unwrap_or(u64::MAX);
    if source.size.is_some_and(|s| s > max) {
        return Err(Stop::Failed("too_large"));
    }

    // (d) `fetching`, and the meeting's class, before the bytes are registered (plan D4a).
    let Some(mut l) = lock(deps, cx, id).await? else {
        return Err(Stop::Done);
    };
    if !matches!(l.rec.status.as_str(), "discovered" | "fetching") || l.rec.generation != generation
    {
        l.tx.rollback().await?;
        return Err(Stop::Done);
    }
    if !matches!(eligibility(&l.meeting), Eligibility::Go) {
        // It changed while we read the provider; the next run (or the sweep) decides.
        l.tx.rollback().await?;
        return Err(Stop::Later(Duration::from_secs(1)));
    }
    sqlx::query(
        "UPDATE meetings.recording SET status = 'fetching', attempts = attempts + 1, \
           declared_size = COALESCE($2, declared_size), duration_ms = COALESCE($3, duration_ms), \
           updated_at = $4 WHERE id = $1",
    )
    .bind(id)
    .bind(source.size.and_then(|s| i64::try_from(s).ok()))
    .bind(source.duration_ms)
    .bind(cx.now())
    .execute(&mut *l.tx)
    .await?;
    meeting::refresh_acl(deps, &mut l.tx, l.meeting.id).await?;
    // The ingest is written down before the first byte moves: from here on a file in Files is
    // never invisible to cleanup, and a retry keeps the owner of the first attempt.
    let (owner_text, ingest_ref) = ledger::begin(
        &mut l.tx,
        id,
        generation,
        l.meeting.id,
        &l.meeting.key(),
        &ingest_ref_of(&rec),
        cx.now(),
    )
    .await?;
    l.tx.commit().await?;
    let owner: Ref = owner_text
        .parse()
        .map_err(|_| Stop::Internal(Failure::Invalid("bad ingest owner")))?;
    debug_assert_eq!(ingest_ref, ingest_ref_of(&rec));

    // (e) Stream the original into Files.
    let body = open(deps, cx, &rec, &mut source, max).await?;
    let draft = IngestDraft {
        owner,
        purpose: Purpose::Media,
        artefact: "raw".to_owned(),
        version: format!("{}-g{}", rec.id, rec.generation),
        filename: "source.mp4".to_owned(),
        declared_size: source.size,
        max_bytes: max,
        retention_class: Some("raw".to_owned()),
    };
    let meta = match deps.files.ingest(cx, draft, body).await {
        Ok(meta) => meta,
        Err(FilesError::TooLarge) => return Err(Stop::Failed("too_large")),
        Err(FilesError::SizeMismatch) => return Err(Stop::Failed("size_mismatch")),
        Err(FilesError::UnsupportedMedia) => return Err(Stop::Failed("unsupported_media")),
        Err(FilesError::Forbidden | FilesError::Invalid(_) | FilesError::NotFound) => {
            return Err(Stop::Failed("store_rejected"));
        }
        Err(FilesError::Unavailable | FilesError::Internal | FilesError::Conflict(_)) => {
            return Err(Stop::Transient("store_unavailable"));
        }
    };

    // (f) Record it.
    store(deps, cx, id, generation, meta, source.duration_ms).await
}

/// The reference a generation's file is ingested under.
fn ingest_ref_of(rec: &Rec) -> String {
    format!("raw/{}-g{}/source.mp4", rec.id, rec.generation)
}

/// Where the bytes come from.
struct Source {
    size: Option<u64>,
    duration_ms: Option<i64>,
    /// Meet: the connection that can read the Drive file.
    connection: Option<Uuid>,
    /// Zoom: the meeting instance and file.
    zoom: Option<(String, String)>,
    /// Meet: the connections not tried yet, for when this one cannot download.
    rest: Vec<Uuid>,
    /// Meet: an earlier connection was refused.
    denied: bool,
}

/// The connections that found a Meet recording, the organiser's account first.
async fn sources_of(tx: &mut Tx, rec: &Rec, meeting: Uuid) -> Result<Vec<Uuid>, Failure> {
    if rec.provider != RecordingProvider::MeetNative.as_str() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_scalar(
        "SELECT rs.connection_id FROM meetings.recording_source rs \
         WHERE rs.recording_id = $1 \
         ORDER BY (rs.account_is_organiser OR EXISTS ( \
             SELECT 1 FROM meetings.participant p WHERE p.meeting_id = $2 AND p.role = 'organiser' \
               AND p.user_id IS NOT NULL AND p.user_id = rs.owner_user_id)) DESC, \
           rs.seen_at, rs.connection_id",
    )
    .bind(rec.id)
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await?)
}

fn transient(e: &IntegrationsError) -> bool {
    !matches!(
        e,
        IntegrationsError::NotFound
            | IntegrationsError::Forbidden
            | IntegrationsError::ProviderRejected(_)
    )
}

async fn read_provider(
    deps: &MeetingsDeps,
    cx: &Ctx,
    rec: &Rec,
    sources: &[Uuid],
) -> Result<Source, Stop> {
    if rec.provider == RecordingProvider::MeetNative.as_str() {
        let mut denied = false;
        for (index, connection) in sources.iter().enumerate() {
            match deps
                .meet
                .drive_file(
                    cx,
                    ConnectionId::from_uuid(*connection),
                    &rec.provider_file_id,
                )
                .await
            {
                Ok(DriveFileRead::Found(meta)) if !meta.trashed => {
                    return Ok(Source {
                        size: meta.size,
                        duration_ms: meta.duration_ms.and_then(|d| i64::try_from(d).ok()),
                        connection: Some(*connection),
                        zoom: None,
                        rest: sources[index + 1..].to_vec(),
                        denied,
                    });
                }
                Ok(DriveFileRead::Found(_) | DriveFileRead::NotFound) => {}
                Ok(DriveFileRead::Forbidden) => denied = true,
                Ok(DriveFileRead::NotConfigured) => return Err(Stop::Transient("not_configured")),
                Err(e) if transient(&e) => return Err(Stop::Transient("provider_unavailable")),
                Err(_) => denied = true,
            }
        }
        return Err(if denied {
            Stop::Failed("no_access")
        } else {
            Stop::Gone
        });
    }
    let (uuid, file) = rec
        .provider_ref
        .rsplit_once('/')
        .ok_or(Stop::Failed("bad_reference"))?;
    match deps.zoom.recording(cx, uuid).await {
        Ok(ZoomRecordingRead::Found(meta)) => {
            let Some(f) = meta.files.iter().find(|f| f.id == file) else {
                return Err(Stop::Gone);
            };
            if f.status != "completed" {
                return Err(Stop::Later(PROCESSING_DELAY));
            }
            let duration_ms = match (f.recording_start, f.recording_end) {
                (Some(s), Some(e)) => {
                    Some((e.as_jiff().as_millisecond() - s.as_jiff().as_millisecond()).max(0))
                }
                _ => None,
            };
            Ok(Source {
                size: Some(f.file_size),
                duration_ms,
                connection: None,
                zoom: Some((uuid.to_owned(), file.to_owned())),
                rest: Vec::new(),
                denied: false,
            })
        }
        Ok(ZoomRecordingRead::NotFound) => Err(Stop::Gone),
        Ok(ZoomRecordingRead::NotConfigured) => Err(Stop::Transient("not_configured")),
        Err(e) if transient(&e) => Err(Stop::Transient("provider_unavailable")),
        Err(_) => Err(Stop::Failed("provider_rejected")),
    }
}

/// Opens the download. For Meet the connections are tried in order until one both reads the
/// metadata and opens the stream: a 403 or 404 on the download means "next source";
/// only a failure after the bytes started is a transient error of the job. `source` is updated
/// to the connection that served.
async fn open(
    deps: &MeetingsDeps,
    cx: &Ctx,
    rec: &Rec,
    source: &mut Source,
    max: u64,
) -> Result<ByteStream, Stop> {
    if let Some(first) = source.connection {
        let mut denied = source.denied;
        let rest = std::mem::take(&mut source.rest);
        for (index, connection) in std::iter::once(first).chain(rest).enumerate() {
            if index > 0 {
                match deps
                    .meet
                    .drive_file(
                        cx,
                        ConnectionId::from_uuid(connection),
                        &rec.provider_file_id,
                    )
                    .await
                {
                    Ok(DriveFileRead::Found(meta)) if !meta.trashed => {
                        source.size = meta.size;
                        source.duration_ms = meta.duration_ms.and_then(|d| i64::try_from(d).ok());
                        if source.size.is_some_and(|s| s > max) {
                            return Err(Stop::Failed("too_large"));
                        }
                    }
                    Ok(DriveFileRead::Found(_) | DriveFileRead::NotFound) => continue,
                    Ok(DriveFileRead::Forbidden) => {
                        denied = true;
                        continue;
                    }
                    Ok(DriveFileRead::NotConfigured) => {
                        return Err(Stop::Transient("not_configured"));
                    }
                    Err(e) if transient(&e) => {
                        return Err(Stop::Transient("provider_unavailable"));
                    }
                    Err(_) => {
                        denied = true;
                        continue;
                    }
                }
            }
            match deps
                .meet
                .download(
                    cx,
                    ConnectionId::from_uuid(connection),
                    &rec.provider_file_id,
                )
                .await
            {
                Ok(stream) => {
                    source.connection = Some(connection);
                    return Ok(stream);
                }
                Err(IntegrationsError::NotFound) => {}
                Err(e) if transient(&e) => return Err(Stop::Transient("provider_unavailable")),
                Err(_) => denied = true,
            }
        }
        return Err(if denied {
            Stop::Failed("no_access")
        } else {
            Stop::Gone
        });
    }
    let Some((uuid, file)) = &source.zoom else {
        return Err(Stop::Failed("bad_reference"));
    };
    match deps.zoom.download(cx, uuid, file).await {
        Ok(stream) => Ok(stream),
        Err(IntegrationsError::NotFound) => Err(Stop::Gone),
        Err(e) if transient(&e) => Err(Stop::Transient("provider_unavailable")),
        Err(_) => Err(Stop::Failed("provider_rejected")),
    }
}

// ---- (f) ----------------------------------------------------------------------------------

fn sha_bytes(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Records the stored original, or purges it at once when the meeting stopped being eligible
/// while the bytes streamed (plan D4b). A file no row of this generation can hold (a newer
/// generation, a skip or purge that came first) is an orphan: it is written down as owed and
/// purged right after the commit.
async fn store(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
    generation: i64,
    meta: wrapt_files_api::FileMeta,
    duration_ms: Option<i64>,
) -> Result<(), Stop> {
    let Some(mut l) = lock(deps, cx, id).await? else {
        // The recording vanished: nothing may keep the file.
        let _ = deps.files.purge(cx, meta.id).await;
        return Err(Stop::Done);
    };
    let now = cx.now();
    if l.rec.generation == generation && l.rec.file_id == Some(meta.id) {
        // Another run linked this very file first.
        ledger::linked(&mut l.tx, id, generation, meta.id, now).await?;
        l.tx.commit().await?;
        return Err(Stop::Done);
    }
    if l.rec.generation != generation || !matches!(l.rec.status.as_str(), "discovered" | "fetching")
    {
        ledger::orphaned(&mut l.tx, id, generation, meta.id, now).await?;
        l.tx.commit().await?;
        ledger::purge_orphan(deps, cx, id, generation, meta.id).await?;
        return Err(Stop::Done);
    }
    match eligibility(&l.meeting) {
        Eligibility::Go | Eligibility::Wait => {
            sqlx::query(
                "UPDATE meetings.recording SET status = 'stored', file_id = $2, size_bytes = $3, \
                   sha256 = $4, stored_at = $5, duration_ms = COALESCE($6, duration_ms), \
                   failure_reason = NULL, package_state = 'pending', package_error = NULL, \
                   updated_at = $5 WHERE id = $1",
            )
            .bind(id)
            .bind(meta.id)
            .bind(i64::try_from(meta.size_bytes).unwrap_or(i64::MAX))
            .bind(meta.sha256.as_deref().and_then(sha_bytes))
            .bind(now)
            .bind(duration_ms)
            .execute(&mut *l.tx)
            .await?;
            ledger::linked(&mut l.tx, id, generation, meta.id, now).await?;
            // Packaging is queued in the transaction that stores the recording (CC3 D4).
            if let Some(jobs) = deps.jobs.get() {
                super::package::enqueue(&jobs, &mut l.tx, id, generation).await?;
            }
            meeting::refresh_acl(deps, &mut l.tx, l.meeting.id).await?;
            let parts: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM meetings.recording WHERE meeting_id = $1 AND status = 'stored'",
            )
            .bind(l.meeting.id)
            .fetch_one(&mut *l.tx)
            .await?;
            let facts = meeting::facts(&mut l.tx, l.meeting.id).await?;
            let stored_duration: Option<i64> =
                sqlx::query_scalar("SELECT duration_ms FROM meetings.recording WHERE id = $1")
                    .bind(id)
                    .fetch_one(&mut *l.tx)
                    .await?;
            emit(
                deps,
                &mut l.tx,
                &facts,
                MEETING_RECORDED,
                &MeetingRecordedV1 {
                    meeting_id: l.meeting.id,
                    meeting: l.meeting.key(),
                    recording_id: id,
                    provider: RecordingProvider::parse(&l.rec.provider)
                        .unwrap_or(RecordingProvider::MeetNative),
                    parts: u32::try_from(parts).unwrap_or(u32::MAX),
                    duration_ms: stored_duration,
                    kind: facts.kind,
                    category: facts.category.into(),
                    visibility: facts.privacy,
                },
            )
            .await?;
            l.tx.commit().await?;
            // The platform announced the recording: document it. A failure never fails the
            // stored recording; the sweep retries.
            super::consent::record_after_store(deps, id).await;
            Ok(())
        }
        Eligibility::Skip(_) | Eligibility::Gone => {
            // Keep the file id: the purge is owed to Files until it answers.
            sqlx::query(
                "UPDATE meetings.recording SET status = 'purged', file_id = $2, \
                   purge_reason = 'meeting_ineligible', purged_at = $3, purge_due_at = $3, \
                   sha256 = NULL, updated_at = $3 WHERE id = $1",
            )
            .bind(id)
            .bind(meta.id)
            .bind(now)
            .execute(&mut *l.tx)
            .await?;
            ledger::linked(&mut l.tx, id, generation, meta.id, now).await?;
            meeting::refresh_acl(deps, &mut l.tx, l.meeting.id).await?;
            l.tx.commit().await?;
            serve_purge(deps, cx, id, meta.id).await?;
            Ok(())
        }
    }
}

/// Asks Files to purge the file of a recording, then clears the obligation.
async fn serve_purge(deps: &MeetingsDeps, cx: &Ctx, id: Uuid, file: Uuid) -> Result<(), Stop> {
    match super::purge::serve_purge(deps, cx, id, file).await? {
        super::purge::Served::Done | super::purge::Served::Held => Ok(()),
        super::purge::Served::Unavailable => Err(Stop::Transient("store_unavailable")),
    }
}
