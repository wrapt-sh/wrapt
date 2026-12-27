//! Series (plan G6 3, ADR-0046 "Series"): a recurring master creates a `series` row and its
//! occurrences are materialised through `GoogleCalendar::instances` for now - 1 day to now + 30
//! days; a nightly schedule extends the horizon. A master is not a meeting.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use jiff::SignedDuration;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_integrations_api::events::GoogleCalendarEventSyncedV1;
use wrapt_integrations_api::{ConnectionId, IntegrationsError};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};

use super::cache::{self, CalRow, Upsert};
use super::ingest::event_job_draft;
use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::projects::MeetingProjects;
use crate::settings::{OPT_OUT_MARKERS, ensure_enabled};

/// The job kind that expands one master.
pub const EXPAND_KIND: &str = "meetings.expand_series";
/// The nightly job kind that extends every series' horizon.
pub const SERIES_HORIZON_KIND: &str = "meetings.series_horizon";

/// Days before now the expansion starts, and after now it ends.
const PAST_DAYS: i64 = 1;
const AHEAD_DAYS: i64 = 30;
/// How long a provider outage delays the expansion before the next try.
const OUTAGE_SNOOZE: Duration = Duration::from_secs(5 * 60);

/// The series of an iCalendar UID in a project, created when absent (an instance can arrive before its
/// master). The master's own event updates the title and the master event id.
pub(crate) async fn ensure_series(
    tx: &mut Tx,
    ical_uid: &str,
    master_event: Option<&str>,
    title: Option<&str>,
    organiser: Option<&str>,
    project: Option<Uuid>,
) -> Result<Uuid, Failure> {
    // A series is one row per project and iCalendar UID (ADR-0112, PJ8c drop): the arbiter is the
    // per-project unique `(project_id, ical_uid)`. The same UID in another project gets that
    // project's own series row; the global `series_ical_uid_key` is gone.
    let id = Uuid::now_v7();
    let title = title.map(|t| t.chars().take(255).collect::<String>());
    let project = project.unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID);
    let series = sqlx::query_scalar(
        "INSERT INTO meetings.series (id, ical_uid, master_event_id, title, organiser_email, project_id) \
         VALUES ($1, $2, $3, COALESCE($4, ''), $5, $6) \
         ON CONFLICT (project_id, ical_uid) DO UPDATE SET \
           master_event_id = COALESCE(EXCLUDED.master_event_id, meetings.series.master_event_id), \
           title = CASE WHEN EXCLUDED.title <> '' THEN EXCLUDED.title ELSE meetings.series.title END, \
           organiser_email = COALESCE(EXCLUDED.organiser_email, meetings.series.organiser_email), \
           updated_at = now() \
         RETURNING id",
    )
    .bind(id)
    .bind(ical_uid)
    .bind(master_event)
    .bind(title.as_deref())
    .bind(organiser)
    .bind(project)
    .fetch_one(&mut **tx)
    .await?;
    Ok(series)
}

/// Marks the cached instances of cancelled recurring masters cancelled and queues each one's
/// resolver, so their meetings follow (plan G6 3). With `master`, the instances of that master
/// (of any origin); without it, the instances Meetings expanded itself for every cancelled master
/// of the connection, as a resync needs. Shared by the incremental sync and the resync.
pub(crate) async fn cancel_instances(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    owner: Uuid,
    connection: Option<Uuid>,
    master: Option<&str>,
    discriminator: &str,
) -> Result<Vec<String>, Failure> {
    let cancelled: Vec<(String,)> = sqlx::query_as(
        "UPDATE meetings.calendar_event i SET status = 'cancelled' \
         WHERE i.owner_user_id = $1 AND i.connection_id IS NOT DISTINCT FROM $2 \
           AND NOT i.is_master AND i.status <> 'cancelled' \
           AND (($3::text IS NOT NULL AND i.recurring_event_id = $3) \
             OR ($3::text IS NULL AND i.expanded AND i.recurring_event_id IN ( \
                  SELECT m.event_id FROM meetings.calendar_event m \
                  WHERE m.owner_user_id = $1 AND m.connection_id IS NOT DISTINCT FROM $2 \
                    AND m.is_master AND m.status = 'cancelled'))) \
         RETURNING i.event_id",
    )
    .bind(owner)
    .bind(connection)
    .bind(master)
    .fetch_all(&mut **tx)
    .await?;
    let jobs = deps
        .jobs
        .get()
        .ok_or(Failure::Invalid("the jobs handle is not bound"))?;
    let mut ids = Vec::with_capacity(cancelled.len());
    for (event_id,) in cancelled {
        jobs.enqueue(tx, event_job_draft(owner, &event_id, discriminator))
            .await?;
        ids.push(event_id);
    }
    Ok(ids)
}

/// A recurring master changed: its series exists and its occurrences are (re)expanded. A master
/// without a conference makes no series (its occurrences cannot be meetings).
pub(crate) async fn on_master(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    row: &CalRow,
) -> Result<(), Failure> {
    if row.cancelled() {
        // The series is gone: so are its occurrences (the master may be a bare deletion marker).
        cancel_instances(
            deps,
            tx,
            row.owner_user_id,
            row.connection_id,
            Some(&row.event_id),
            &format!(
                "master:{}",
                row.updated.map_or(0, |t| t.as_jiff().as_millisecond())
            ),
        )
        .await?;
        return Ok(());
    }
    let (Some(ical), Some(_)) = (&row.ical_uid, &row.conference_key) else {
        return Ok(());
    };
    // The series exists before its first occurrence, so it takes the project that occurrence would
    // get (the calendar owner's, ADR-0112): left empty, a backfill that runs first would give it
    // the Default project for good. A later occurrence keeps it (plan decision 4).
    let project = MeetingProjects::new(deps)
        .for_owner_in(tx, UserId::from_uuid(row.owner_user_id))
        .await?;
    ensure_series(
        tx,
        ical,
        Some(&row.event_id),
        row.title.as_deref(),
        row.organiser_email.as_deref(),
        Some(project),
    )
    .await?;
    let jobs = deps
        .jobs
        .get()
        .ok_or(Failure::Invalid("the jobs handle is not bound"))?;
    jobs.enqueue(
        tx,
        expand_draft(
            row.owner_user_id,
            &row.event_id,
            &row.updated
                .map_or(0, |t| t.as_jiff().as_millisecond())
                .to_string(),
        ),
    )
    .await?;
    Ok(())
}

fn expand_draft(owner: Uuid, event_id: &str, discriminator: &str) -> JobDraft {
    JobDraft::new(
        EXPAND_KIND,
        &json!({"owner_user_id": owner, "event_id": event_id}),
    )
    .unique_key(&format!(
        "expand:{owner}:{}:{discriminator}",
        super::ingest::key_part(event_id)
    ))
}

#[derive(Deserialize)]
struct ExpandArgs {
    owner_user_id: Uuid,
    event_id: String,
}

struct Expand(MeetingsDeps);

impl JobHandler for Expand {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: ExpandArgs = job.args()?;
            let cx = Ctx::system(EXPAND_KIND, self.0.clock.clone());
            if ensure_enabled(&self.0.settings, cx.principal()).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = expand(&self.0, &cx, args.owner_user_id, &args.event_id) => result,
            }
        })
    }
}

async fn expand(
    deps: &MeetingsDeps,
    cx: &Ctx,
    owner: Uuid,
    event_id: &str,
) -> Result<(), JobError> {
    let internal = |e: Failure| e.job_error();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|e| internal(e.into()))?;
    let master = cache::load(&mut tx, owner, event_id)
        .await
        .map_err(internal)?;
    tx.rollback().await.map_err(|e| internal(e.into()))?;
    let Some(master) = master else { return Ok(()) };
    let Some(connection) = master.connection_id else {
        return Ok(());
    };
    if master.cancelled() || !master.is_master {
        return Ok(());
    }
    let now = cx.now().as_jiff();
    let min = Timestamp::from_jiff(now - SignedDuration::from_hours(24 * PAST_DAYS));
    let max = Timestamp::from_jiff(now + SignedDuration::from_hours(24 * AHEAD_DAYS));
    let events = match deps
        .google
        .instances(cx, ConnectionId::from_uuid(connection), event_id, min, max)
        .await
    {
        Ok(events) => events,
        Err(IntegrationsError::ProviderUnavailable | IntegrationsError::Unavailable) => {
            return Err(JobError::snooze(OUTAGE_SNOOZE));
        }
        // The connection or the series is gone: nothing to expand.
        Err(IntegrationsError::NotFound | IntegrationsError::ProviderRejected(_)) => return Ok(()),
        Err(IntegrationsError::Forbidden) => {
            return Err(JobError::permanent(
                "forbidden",
                "the calendar read was refused",
            ));
        }
        Err(_) => return Err(JobError::retryable("the calendar read failed")),
    };
    let markers = deps.settings.get(&OPT_OUT_MARKERS).0;
    let jobs = deps
        .jobs
        .get()
        .ok_or_else(|| JobError::retryable("the jobs handle is not bound"))?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|e| internal(e.into()))?;
    crate::fence::ensure_open(&mut tx).await.map_err(internal)?;
    for mut event in events {
        // An instance of the series is an occurrence of it, whatever the listing left out.
        event
            .recurring_event_id
            .get_or_insert_with(|| master.event_id.clone());
        if event.ical_uid.is_none() {
            event.ical_uid.clone_from(&master.ical_uid);
        }
        let version = cache::version_of(&event).to_string();
        let id = event.id.clone();
        let payload = GoogleCalendarEventSyncedV1 {
            connection_id: connection,
            owner_user_id: owner,
            account_email: master.account_email.clone(),
            calendar_id: "primary".to_owned(),
            listing_id: None,
            event,
        };
        let outcome = cache::upsert(
            &mut tx,
            &payload,
            &markers,
            master.conference_key.as_deref(),
            true,
        )
        .await
        .map_err(internal)?;
        if outcome == Upsert::Applied {
            jobs.enqueue(&mut tx, event_job_draft(owner, &id, &version))
                .await
                .map_err(|e| internal(e.into()))?;
        }
    }
    tx.commit().await.map_err(|e| internal(e.into()))
}

/// `meetings.expand_series {owner_user_id, event_id}`: materialises one master's occurrences.
#[must_use]
pub fn expand_series_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: EXPAND_KIND,
            queue: "default",
            max_attempts: 8,
            timeout: Duration::from_secs(2 * 60),
            critical: false,
        },
        Arc::new(Expand(deps)),
    )
}

struct Horizon(MeetingsDeps);

impl JobHandler for Horizon {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(SERIES_HORIZON_KIND, self.0.clock.clone());
            if ensure_enabled(&self.0.settings, cx.principal()).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = extend(&self.0, &cx) => result,
            }
        })
    }
}

async fn extend(deps: &MeetingsDeps, cx: &Ctx) -> Result<(), JobError> {
    let internal = |e: Failure| e.job_error();
    let jobs = deps
        .jobs
        .get()
        .ok_or_else(|| JobError::retryable("the jobs handle is not bound"))?;
    let day = cx
        .now()
        .as_jiff()
        .to_string()
        .chars()
        .take(10)
        .collect::<String>();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|e| internal(e.into()))?;
    crate::fence::ensure_open(&mut tx).await.map_err(internal)?;
    let masters: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT owner_user_id, event_id FROM meetings.calendar_event \
         WHERE is_master AND status <> 'cancelled' AND conference_key IS NOT NULL \
           AND connection_id IS NOT NULL ORDER BY owner_user_id, event_id",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| internal(e.into()))?;
    for (owner, event_id) in masters {
        jobs.enqueue(&mut tx, expand_draft(owner, &event_id, &day))
            .await
            .map_err(|e| internal(e.into()))?;
    }
    tx.commit().await.map_err(|e| internal(e.into()))
}

/// `meetings.series_horizon`: the nightly extension of every series' expansion window.
#[must_use]
pub fn series_horizon_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: SERIES_HORIZON_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Horizon(deps)),
    )
}

/// Nightly at 02:23 UTC, catching up once after a missed fire.
#[must_use]
pub fn series_horizon_schedule() -> StaticSchedule {
    StaticSchedule {
        name: SERIES_HORIZON_KIND,
        cron: "23 2 * * *",
        timezone: "UTC",
        kind: SERIES_HORIZON_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
