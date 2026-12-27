//! Job registrations: `meetings.import_note` and `meetings.classify` (plan D3, D3a).

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec};

use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::import::{CLASSIFY_EVERY, run_import_job};
use crate::settings::ensure_enabled;
use crate::subscriptions::IMPORT_KIND;
use crate::{SCHEMA, meeting};

/// The classify job kind.
pub const CLASSIFY_KIND: &str = "meetings.classify";

#[derive(Deserialize)]
struct ImportArgs {
    note_id: String,
    version: i64,
}

struct ImportJob(MeetingsDeps);

impl JobHandler for ImportJob {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: ImportArgs = job.args()?;
            let cx = Ctx::system(IMPORT_KIND, self.0.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run_import_job(&self.0, &cx, &args.note_id, args.version) => result,
            }
        })
    }
}

/// `meetings.import_note {note_id, version}`: reads the note from Granola and imports it.
#[must_use]
pub fn import_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: IMPORT_KIND,
            queue: "default",
            max_attempts: 5,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(ImportJob(deps)),
    )
}

#[derive(Deserialize)]
struct ClassifyArgs {
    meeting_id: Uuid,
}

struct ClassifyJob(MeetingsDeps);

impl JobHandler for ClassifyJob {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: ClassifyArgs = job.args()?;
            let cx = Ctx::system(CLASSIFY_KIND, self.0.clock.clone());
            if ensure_enabled(&self.0.settings, cx.principal()).is_err() {
                return Ok(());
            }
            classify(&self.0, &cx, args.meeting_id)
                .await
                .map_err(|e| match e {
                    ClassifyError::Later => JobError::snooze(CLASSIFY_EVERY),
                    ClassifyError::Failed(f) => f.job_error(),
                })
        })
    }
}

enum ClassifyError {
    Later,
    Failed(Failure),
}

impl<E: Into<Failure>> From<E> for ClassifyError {
    fn from(e: E) -> Self {
        Self::Failed(e.into())
    }
}

/// `meetings.classify {meeting_id}`: looks again whether the calendar can still say more about a
/// pending meeting; snoozes every ten minutes until classified or the hour is over.
#[must_use]
pub fn classify_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: CLASSIFY_KIND,
            queue: "default",
            max_attempts: 5,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(ClassifyJob(deps)),
    )
}

async fn classify(deps: &MeetingsDeps, cx: &Ctx, id: Uuid) -> Result<(), ClassifyError> {
    // The presence lookup takes its own connection: read it before this transaction holds one.
    let connected = deps.presence.connected_users().await?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    // The resolver takes the event's key before any meeting row: so does this job, or the two
    // could wait for each other.
    let source: Option<String> =
        sqlx::query_scalar("SELECT source_event_id FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if let Some(e) = &source {
        meeting::lock_keys(&mut tx, vec![format!("event:{e}")]).await?;
    }
    let row = meeting::load(&mut tx, id, true).await?;
    if row.classified() {
        tx.rollback().await?;
        return Ok(());
    }
    let event = row.source_event_id.clone();
    let users = meeting::internal_users(&mut tx, id).await?;
    let first: Option<Timestamp> =
        sqlx::query_scalar("SELECT min(created_at) FROM meetings.capture WHERE meeting_id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    let waited = first.map_or(0, |t| {
        cx.now().as_jiff().as_second() - t.as_jiff().as_second()
    });
    let classified = match &event {
        None => true,
        Some(e) => {
            deps.presence.event_cached(&mut tx, e).await?
                || !users.iter().any(|u| connected.contains(u))
                || waited >= 60 * 60
        }
    };
    if !classified {
        tx.rollback().await?;
        return Err(ClassifyError::Later);
    }
    // A cached event has not necessarily been resolved yet: ingestion commits the cache before
    // the resolver job runs. Apply what the calendar says before the meeting is released;
    // the resolver finds the work done.
    if let Some(e) = &event
        && deps.presence.event_cached(&mut tx, e).await?
        && let Some(after) =
            crate::calendar::resolve::apply_cached(deps, &mut tx, cx, id, e, &connected).await?
    {
        tx.commit().await?;
        if after.purged {
            crate::purge::settle_tasks(deps, id).await;
        }
        return Ok(());
    }
    // Classified: standard meetings are ready for processing, private ones wait for the EU route.
    let next = if row.is_private() {
        "waiting_eu_route"
    } else {
        "none"
    };
    sqlx::query("UPDATE meetings.meeting SET insights_state = $2, version = version + 1, updated_at = $3 WHERE id = $1")
        .bind(id)
        .bind(next)
        .bind(cx.now())
        .execute(&mut *tx)
        .await?;
    meeting::refresh_acl(deps, &mut tx, id).await?;
    meeting::start_process(deps, &mut tx, cx, id, "transcript").await?;
    tx.commit().await?;
    Ok(())
}
