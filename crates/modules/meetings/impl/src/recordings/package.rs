//! The `meetings.package_recording` job (CC3 plan D4): turns a stored original into an
//! HLS bundle through Files, attaches it to the recording, and starts the seven days after which
//! the raw file is deleted.
//!
//! No transaction is open while Files is called. The ledger entry (`kind = package`) is written
//! before Files is asked, so a bundle Files published and Meetings never attached stays owed to
//! cleanup under the owner of the first attempt.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_files_api::{FilesError, MEDIA_PROFILE_V1, MediaPackageDraft, PackagedMedia};
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec, Jobs};

use super::fetch::{Eligibility, eligibility, lock};
use super::ledger;
use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::settings::ensure_enabled;

/// The job kind.
pub const PACKAGE_RECORDING_KIND: &str = "meetings.package_recording";

const MAX_ATTEMPTS: u32 = 4;
/// Days the raw original is kept after the package is ready (plan D4).
const RAW_KEPT_DAYS: i64 = 7;

#[derive(Deserialize)]
struct Args {
    recording_id: Uuid,
    #[serde(default)]
    generation: Option<i64>,
}

/// Enqueues the packaging of one recording generation, once while it is pending or running.
pub(crate) async fn enqueue(
    jobs: &Jobs,
    tx: &mut Tx,
    recording: Uuid,
    generation: i64,
) -> Result<(), Failure> {
    jobs.enqueue(
        tx,
        JobDraft::new(
            PACKAGE_RECORDING_KIND,
            &json!({"recording_id": recording, "generation": generation}),
        )
        .unique_key(&format!("package_recording:{recording}:g{generation}")),
    )
    .await?;
    Ok(())
}

struct Package(MeetingsDeps);

impl JobHandler for Package {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: Args = job.args()?;
            let cx = Ctx::system(PACKAGE_RECORDING_KIND, self.0.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run(&self.0, job, &cx, args.recording_id, args.generation) => result,
            }
        })
    }
}

/// `meetings.package_recording {recording_id, generation}`.
#[must_use]
pub fn package_recording_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PACKAGE_RECORDING_KIND,
            queue: "media",
            max_attempts: MAX_ATTEMPTS,
            timeout: Duration::from_secs(4 * 60 * 60),
            critical: false,
        },
        Arc::new(Package(deps)),
    )
}

/// Why an attempt ended before the bundle was attached.
enum Stop {
    /// Files is unavailable: try again while attempts remain.
    Transient,
    /// Packaging cannot work for this file.
    Failed(&'static str),
    /// No toolchain: wait for the sweep.
    Waiting,
    /// Nothing to do.
    Done,
    Internal(Failure),
}

impl<E: Into<Failure>> From<E> for Stop {
    fn from(e: E) -> Self {
        Self::Internal(e.into())
    }
}

async fn run(
    deps: &MeetingsDeps,
    job: &JobCtx,
    cx: &Ctx,
    id: Uuid,
    generation: Option<i64>,
) -> Result<(), JobError> {
    if ensure_enabled(&deps.settings, cx.principal()).is_err() {
        return Ok(());
    }
    let last = job.attempt() >= job.max_attempts();
    match attempt(deps, cx, id, generation).await {
        Ok(()) | Err(Stop::Done) => Ok(()),
        Err(Stop::Waiting) => mark(deps, cx, id, generation, "waiting_toolchain", None)
            .await
            .map_err(|f| f.job_error()),
        Err(Stop::Failed(reason)) => mark(deps, cx, id, generation, "failed", Some(reason))
            .await
            .map_err(|f| f.job_error()),
        Err(Stop::Transient) if last => mark(
            deps,
            cx,
            id,
            generation,
            "failed",
            Some("store_unavailable"),
        )
        .await
        .map_err(|f| f.job_error()),
        Err(Stop::Transient) => Err(JobError::retryable(format!(
            "recording packaging attempt {} failed",
            job.attempt()
        ))),
        Err(Stop::Internal(f)) if last => {
            tracing::warn!(error = %f, "recording packaging failed on its last attempt");
            mark(deps, cx, id, generation, "failed", Some("internal_error"))
                .await
                .map_err(|f| f.job_error())
        }
        Err(Stop::Internal(f)) => Err(f.job_error()),
    }
}

/// Records where packaging stands when it could not finish, if the row still waits for this
/// generation.
async fn mark(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
    generation: Option<i64>,
    state: &'static str,
    error: Option<&'static str>,
) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    sqlx::query(
        "UPDATE meetings.recording SET package_state = $2, package_error = $3, updated_at = $4 \
         WHERE id = $1 AND status = 'stored' AND package_state <> 'ready' \
           AND ($5::bigint IS NULL OR generation = $5)",
    )
    .bind(id)
    .bind(state)
    .bind(error)
    .bind(cx.now())
    .bind(generation)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn attempt(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
    job_generation: Option<i64>,
) -> Result<(), Stop> {
    // (a) Lock, check that the recording still wants a package, write the ledger entry.
    let Some(mut l) = lock(deps, cx, id).await? else {
        return Err(Stop::Done);
    };
    let ineligible = matches!(
        eligibility(&l.meeting),
        Eligibility::Skip(_) | Eligibility::Gone
    );
    if l.rec.status != "stored"
        || l.rec.file_id.is_none()
        || ineligible
        || job_generation.is_some_and(|g| g != l.rec.generation)
        || l.rec.package_state == "ready"
    {
        l.tx.rollback().await?;
        return Err(Stop::Done);
    }
    let generation = l.rec.generation;
    let source = l.rec.file_id.unwrap_or_default();
    let package_ref = format!("media/v1/{id}-g{generation}");
    let (owner_text, package_ref) = ledger::begin_package(
        &mut l.tx,
        id,
        generation,
        l.meeting.id,
        &l.meeting.key(),
        &package_ref,
        cx.now(),
    )
    .await?;
    sqlx::query(
        "UPDATE meetings.recording SET package_state = 'processing', \
           package_attempts = package_attempts + 1, package_error = NULL, updated_at = $2 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(cx.now())
    .execute(&mut *l.tx)
    .await?;
    l.tx.commit().await?;
    let owner: Ref = owner_text
        .parse()
        .map_err(|_| Stop::Internal(Failure::Invalid("bad package owner")))?;

    // (b) A previous attempt may have published the bundle and died before attaching it.
    let bundle = match deps.files.packaged(cx, &owner, &package_ref).await {
        Ok(Some(bundle)) => bundle,
        Ok(None) | Err(FilesError::NotFound) => {
            let draft = MediaPackageDraft {
                owner,
                source_file_id: source,
                package_ref,
                profile_version: MEDIA_PROFILE_V1,
            };
            match deps.files.package_media(cx, draft).await {
                Ok(bundle) => bundle,
                Err(e) if e.is_toolchain_unavailable() => return Err(Stop::Waiting),
                Err(FilesError::UnsupportedMedia) => return Err(Stop::Failed("unsupported_media")),
                Err(FilesError::Unavailable | FilesError::Internal | FilesError::Conflict(_)) => {
                    return Err(Stop::Transient);
                }
                Err(_) => return Err(Stop::Failed("package_rejected")),
            }
        }
        Err(_) => return Err(Stop::Transient),
    };

    // (c) Attach it, or purge it when the recording moved on while Files worked.
    attach(deps, cx, id, generation, &bundle).await?;
    Ok(())
}

/// Attaches `bundle` to the recording when it is still the stored recording of `generation` of
/// an eligible meeting; otherwise the bundle is an orphan, owed to cleanup, and is purged right
/// after the commit (the CC1b M1/M3 pattern). Returns whether it was attached.
pub(super) async fn attach(
    deps: &MeetingsDeps,
    cx: &Ctx,
    id: Uuid,
    generation: i64,
    bundle: &PackagedMedia,
) -> Result<bool, Failure> {
    let Some(mut l) = lock(deps, cx, id).await? else {
        // The recording vanished: nothing may keep the bundle.
        let _ = deps.files.purge(cx, bundle.file_id).await;
        return Ok(false);
    };
    let now = cx.now();
    if l.rec.generation == generation && l.rec.package_file_id == Some(bundle.file_id) {
        ledger::linked_kind(
            &mut l.tx,
            ledger::PACKAGE,
            id,
            generation,
            bundle.file_id,
            now,
        )
        .await?;
        l.tx.commit().await?;
        return Ok(true);
    }
    let ineligible = matches!(
        eligibility(&l.meeting),
        Eligibility::Skip(_) | Eligibility::Gone
    );
    if l.rec.generation != generation
        || l.rec.status != "stored"
        || l.rec.package_state == "ready"
        || ineligible
    {
        ledger::orphaned_kind(
            &mut l.tx,
            ledger::PACKAGE,
            id,
            generation,
            bundle.file_id,
            now,
        )
        .await?;
        l.tx.commit().await?;
        ledger::purge_orphan_kind(deps, cx, ledger::PACKAGE, id, generation, bundle.file_id)
            .await?;
        return Ok(false);
    }
    let duration = i64::try_from(bundle.probe.duration_ms).unwrap_or(i64::MAX);
    sqlx::query(
        "UPDATE meetings.recording SET package_state = 'ready', package_file_id = $2, \
           package_prefix = $3, package_version = $4, probe = $5, packaged_at = $6, \
           package_error = NULL, duration_ms = $7, raw_purge_due_at = $8, \
           raw_purge_next_at = NULL, updated_at = $6 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(bundle.file_id)
    .bind(&bundle.prefix)
    .bind(i32::try_from(MEDIA_PROFILE_V1).unwrap_or(1))
    .bind(serde_json::to_value(&bundle.probe).map_err(|_| Failure::Invalid("probe"))?)
    .bind(now)
    .bind(duration)
    .bind(after_days(now, RAW_KEPT_DAYS))
    .execute(&mut *l.tx)
    .await?;
    ledger::linked_kind(
        &mut l.tx,
        ledger::PACKAGE,
        id,
        generation,
        bundle.file_id,
        now,
    )
    .await?;
    crate::write::touch(&mut l.tx, cx, l.meeting.id).await?;
    crate::events::emit_updated(deps, &mut l.tx, l.meeting.id, &["media"]).await?;
    l.tx.commit().await?;
    Ok(true)
}

fn after_days(t: Timestamp, days: i64) -> Timestamp {
    Timestamp::from_jiff(t.as_jiff() + jiff::SignedDuration::from_hours(24 * days))
}
