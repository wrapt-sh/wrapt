//! Who hosts a Zoom meeting (CC3 plan D7, ADR-0046 "Hosting and participants"). A Zoom meeting
//! is ours when its numeric id exists in our Zoom account (`GET /meetings/{id}`); the answer
//! decides `hosted_by_us`, which decides whether the bot needs an OBF token and whether the
//! "hosted by others" rule applies.
//!
//! The cache keeps the answer per event copy (`zoom_host`: `unknown`, `ours`, `foreign`). The job
//! `meetings.zoom_host_check` asks Zoom once per conference id and writes the answer to every
//! cached copy of it. A changed answer queues each copy's resolver again through the calendar
//! path. Without an active Zoom connection no job is queued; an answer Zoom cannot give stays
//! `unknown` and is retried with backoff. The resolver and the Granola import use the answer when
//! it is known, else the domain rule.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_integrations_api::Status;
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec};

use super::ingest::event_job_draft;
use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::settings::ensure_enabled;

/// The job kind.
pub const ZOOM_HOST_KIND: &str = "meetings.zoom_host_check";

const PROVIDER: &str = "zoom";

/// The numeric Zoom meeting id behind a conference key (`zoom:<id>`).
fn meeting_id(conference_key: &str) -> Option<i64> {
    conference_key.strip_prefix("zoom:")?.parse().ok()
}

/// Whether the company has an active Zoom connection: without one there is nothing to ask.
pub(crate) async fn configured(deps: &MeetingsDeps) -> bool {
    let cx = Ctx::system("meetings.zoom_host", deps.clock.clone());
    match deps.integrations.list_connections(&cx).await {
        Ok(all) => all
            .iter()
            .any(|c| c.provider == PROVIDER && c.status == Status::Active),
        Err(_) => false,
    }
}

/// Whether the cached copy needs its host checked: a Zoom conference whose host is not known.
pub(crate) async fn wants_check(
    deps: &MeetingsDeps,
    cx: &Ctx,
    owner: Uuid,
    event_id: &str,
) -> Result<bool, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let wanted: Option<bool> = sqlx::query_scalar(
        "SELECT conference_key LIKE 'zoom:%' AND zoom_host = 'unknown' \
         FROM meetings.calendar_event WHERE owner_user_id = $1 AND event_id = $2",
    )
    .bind(owner)
    .bind(event_id)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    tx.rollback().await?;
    Ok(wanted.unwrap_or(false))
}

/// Enqueues the check of one conference, once while it is pending or running. In the caller's
/// transaction, so the job exists exactly when the cached copy does.
pub(crate) async fn enqueue(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    conference_key: &str,
) -> Result<(), Failure> {
    if let Some(jobs) = deps.jobs.get() {
        jobs.enqueue(
            tx,
            JobDraft::new(ZOOM_HOST_KIND, &json!({"conference_key": conference_key}))
                .unique_key(&format!("zoom_host:{conference_key}")),
        )
        .await?;
    }
    Ok(())
}

/// What the cache knows about the host of a conference: `Some(true)` ours, `Some(false)` foreign,
/// `None` unknown (or not Zoom). Looks at the conference key, then at the cached copy of
/// `event_id` for a meeting that does not carry the key yet.
pub(crate) async fn known(
    tx: &mut Tx,
    conference_key: Option<&str>,
    event_id: Option<&str>,
) -> Result<Option<bool>, Failure> {
    let answer: Option<String> = sqlx::query_scalar(
        "SELECT zoom_host FROM meetings.calendar_event \
         WHERE zoom_host <> 'unknown' AND conference_key LIKE 'zoom:%' \
           AND (conference_key = $1 OR event_id = $2) \
         ORDER BY zoom_host_checked_at DESC NULLS LAST LIMIT 1",
    )
    .bind(conference_key)
    .bind(event_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(answer.map(|a| a == "ours"))
}

#[derive(Deserialize)]
struct Args {
    conference_key: String,
}

struct Check(MeetingsDeps);

impl JobHandler for Check {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: Args = job.args()?;
            let cx = Ctx::system(ZOOM_HOST_KIND, self.0.clock.clone());
            if ensure_enabled(&self.0.settings, cx.principal()).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run(&self.0, &cx, &args.conference_key) => result,
            }
        })
    }
}

/// `meetings.zoom_host_check {conference_key}`.
#[must_use]
pub fn zoom_host_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: ZOOM_HOST_KIND,
            queue: "default",
            max_attempts: 6,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(Check(deps)),
    )
}

async fn run(deps: &MeetingsDeps, cx: &Ctx, key: &str) -> Result<(), JobError> {
    let Some(id) = meeting_id(key) else {
        return Ok(());
    };
    if !configured(deps).await {
        return Ok(());
    }
    let answer = match deps.zoom.meeting_in_account(cx, id).await {
        Ok(Some(true)) => "ours",
        Ok(Some(false)) => "foreign",
        // Zoom cannot tell, or could not be asked: stay unknown and try again later.
        Ok(None) | Err(_) => {
            return Err(JobError::retryable(
                "Zoom could not say who hosts the meeting",
            ));
        }
    };
    apply(deps, cx, key, answer)
        .await
        .map_err(|f| f.job_error())
}

/// Writes the answer to every cached copy of the conference and queues the resolver of each copy
/// whose answer changed.
async fn apply(deps: &MeetingsDeps, cx: &Ctx, key: &str, answer: &str) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    crate::fence::ensure_open(&mut tx).await?;
    let changed: Vec<(Uuid, String)> = sqlx::query_as(
        "WITH before AS ( \
           SELECT id, zoom_host FROM meetings.calendar_event WHERE conference_key = $1 FOR UPDATE), \
         done AS ( \
           UPDATE meetings.calendar_event e SET zoom_host = $2, zoom_host_checked_at = $3 \
           FROM before b WHERE e.id = b.id \
           RETURNING e.id, e.owner_user_id, e.event_id, b.zoom_host AS was) \
         SELECT owner_user_id, event_id FROM done WHERE was <> $2 ORDER BY event_id",
    )
    .bind(key)
    .bind(answer)
    .bind(cx.now())
    .fetch_all(&mut *tx)
    .await?;
    if let Some(jobs) = deps.jobs.get() {
        for (owner, event_id) in changed {
            jobs.enqueue(
                &mut tx,
                event_job_draft(owner, &event_id, &format!("zoom:{answer}")),
            )
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::meeting_id;

    #[test]
    fn only_zoom_keys_with_a_numeric_id_are_checked() {
        assert_eq!(meeting_id("zoom:81000000001"), Some(81_000_000_001));
        assert_eq!(meeting_id("meet:abc-defg-hij"), None);
        assert_eq!(meeting_id("zoom:not-a-number"), None);
    }
}
