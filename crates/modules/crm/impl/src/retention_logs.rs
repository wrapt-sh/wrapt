//! Retention of the CRM bookkeeping tables (retention plan D1): the job kind
//! `crm.retention_logs`.
//!
//! | table | key | horizon | counted from | what stays |
//! |---|---|---|---|---|
//! | `feed_event` | `crm_feed_event_days` | 90 | `applied_at` | rows whose event can still replay, and every row while a delivery job is outstanding |
//! | `web_day_asof` | `crm_web_day_asof_days` | 90 | `as_of` | the same |
//! | `match_decision` | `crm_match_decision_days` | 365 | `at` | rows an erasure is rewriting this minute (skipped, not waited for) |
//!
//! `feed_event` and `web_day_asof` are guard rows: they are what stops a redelivered event from
//! being applied twice and an older, delayed fact from restoring a retracted web day. A row is
//! therefore deleted only when **all** of these hold:
//!
//! * it is older than the horizon;
//! * it is below the replay bound ([`wrapt_events::retention::purgeable_before`], read on every
//!   run): its event is no longer in the outbox, so it cannot be delivered again. A
//!   `web_day_asof` row is dated by `as_of`: a fact that can still arrive has an `as_of` at or
//!   after the bound, which the row would not have rejected anyway;
//! * no job of the delivery kinds the composition root names is outstanding: available, running,
//!   retryable, **cancelled or discarded** (an administrator can retry the last two). Web copies
//!   the payload of a company event, and of an identified visitor, into a durable job when it
//!   consumes it. Such a job can wait for as long as Web is switched off, long after the outbox
//!   row is gone, and then applies an old fact. This is asked in one statement through the jobs
//!   API ([`wrapt_jobs::Jobs::any_outstanding`]), never from the jobs table, so a job that
//!   changes state during the check cannot slip past. While one is outstanding, both tables are
//!   left alone for the run. A cancelled or discarded job holds them only until the jobs purge
//!   deletes it (30 days after it finished), after which it can no longer be retried.
//!
//! When the bound is unknown, when no jobs handle is bound yet, or when no delivery kind is named,
//! the guard rows are left alone ([`Report::guard_held`]). The guard is never weakened.
//!
//! `match_decision` rows carry a subject key of class Contact. The CRM erase pseudonymises the key
//! of a row (its `crm.match_decision` registry store), and the CRM registry knows no legal hold
//! over these rows: they are keyed by an email address, a domain or a meeting, not by an entity
//! that a hold can name, and the interim handler does not consult holds (see the privacy entry).
//! A row an erasure has locked is skipped by the batch (`SKIP LOCKED`).
//!
//! The job reads no purge fence and no plugin gate: a disabled or purging plugin still sheds its
//! bookkeeping.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_db::Db;
use wrapt_db::retention::{Bound, Purged, RetentionError, Rule};
use wrapt_events::EventsError;
use wrapt_jobs::{
    JobCtx, JobError, JobHandler, JobSpec, JobState, Jobs, JobsError, LateJobs, Misfire, Overlap,
    StaticSchedule,
};

use crate::SCHEMA;

/// The job kind and the schedule's name.
pub const KIND: &str = "crm.retention_logs";
const QUEUE: &str = "maintenance";

/// `$3` is the replay bound: a row dated at or after it can still meet a replay.
const FEED_EVENT: Rule =
    Rule::new(SCHEMA, "feed_event", "applied_at").only_where("applied_at < $3");
const WEB_DAY_ASOF: Rule = Rule::new(SCHEMA, "web_day_asof", "as_of").only_where("as_of < $3");
const MATCH_DECISION: Rule = Rule::new(SCHEMA, "match_decision", "at");

/// The states in which a job can still apply its payload: it is queued or running, or an
/// administrator can requeue it (`Jobs::retry` takes a cancelled or discarded job back).
const OUTSTANDING: [JobState; 5] = [
    JobState::Available,
    JobState::Running,
    JobState::Retryable,
    JobState::Cancelled,
    JobState::Discarded,
];

/// Why a retention run failed.
#[derive(Debug, thiserror::Error)]
pub enum LogsError {
    /// A retention rule or its database call failed.
    #[error(transparent)]
    Retention(#[from] RetentionError),
    /// Finding the replay bound failed.
    #[error(transparent)]
    Events(#[from] EventsError),
    /// Asking the jobs registry failed.
    #[error(transparent)]
    Jobs(#[from] JobsError),
}

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// `crm.feed_event` rows.
    pub feed_event: Purged,
    /// `crm.web_day_asof` rows.
    pub web_day_asof: Purged,
    /// `crm.match_decision` rows.
    pub match_decision: Purged,
    /// The two guard tables were left alone this run: the replay bound is unknown, a delivery job
    /// is outstanding, or the guard cannot be checked.
    pub guard_held: bool,
}

/// Deletes the bookkeeping rows past their horizons. A horizon of 0 keeps a table. `jobs` is the
/// jobs handle (`None` before it is bound) and `delivery_kinds` the job kinds that carry events
/// into the CRM and may still be outstanding.
///
/// # Errors
/// A database error. Batches already committed stay deleted.
pub async fn purge_logs(
    db: &Db,
    cx: &Ctx,
    config: &RetentionConfig,
    jobs: Option<&Jobs>,
    delivery_kinds: &[&str],
) -> Result<Report, LogsError> {
    let mut report = Report {
        match_decision: MATCH_DECISION
            .purge(db, cx, config.crm_match_decision_days, None)
            .await?,
        ..Report::default()
    };
    let kept = Purged {
        kept: true,
        ..Purged::default()
    };
    report.feed_event = kept;
    report.web_day_asof = kept;
    if config.crm_feed_event_days == 0 && config.crm_web_day_asof_days == 0 {
        return Ok(report);
    }
    let Some(bound) = replay_bound(db, cx, jobs, delivery_kinds).await? else {
        report.guard_held = true;
        report.feed_event = Purged::default();
        report.web_day_asof = Purged::default();
        return Ok(report);
    };
    let bound = Some(Bound::Timestamp(bound));
    report.feed_event = FEED_EVENT
        .purge(db, cx, config.crm_feed_event_days, bound)
        .await?;
    report.web_day_asof = WEB_DAY_ASOF
        .purge(db, cx, config.crm_web_day_asof_days, bound)
        .await?;
    Ok(report)
}

/// The bound below which a guard row may go, or `None` when it cannot be shown safe.
async fn replay_bound(
    db: &Db,
    cx: &Ctx,
    jobs: Option<&Jobs>,
    delivery_kinds: &[&str],
) -> Result<Option<wrapt_core::time::Timestamp>, LogsError> {
    let Some(jobs) = jobs.filter(|_| !delivery_kinds.is_empty()) else {
        tracing::warn!("crm guard rows kept: the delivery jobs cannot be checked");
        return Ok(None);
    };
    // One statement, one snapshot: a job that moves between states during the check is seen in
    // exactly one of them.
    if jobs
        .any_outstanding(db, cx, delivery_kinds, &OUTSTANDING)
        .await?
    {
        tracing::info!("crm guard rows kept: a delivery job is outstanding");
        return Ok(None);
    }
    let bound = wrapt_events::retention::purgeable_before(db, cx).await?;
    if bound.is_none() {
        tracing::warn!("crm guard rows kept: the retained outbox range is unknown");
    }
    Ok(bound)
}

struct RetentionLogs {
    config: RetentionConfig,
    jobs: LateJobs,
    delivery_kinds: &'static [&'static str],
}

impl JobHandler for RetentionLogs {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let jobs = self.jobs.get();
            let report = purge_logs(
                cx.db(),
                cx.cx(),
                &self.config,
                jobs.as_ref(),
                self.delivery_kinds,
            )
            .await
            .map_err(|_| JobError::retryable("could not delete old bookkeeping rows of the CRM"))?;
            tracing::info!(
                feed_event = report.feed_event.deleted,
                web_day_asof = report.web_day_asof.deleted,
                match_decision = report.match_decision.deleted,
                guard_held = report.guard_held,
                "deleted old bookkeeping rows of the CRM"
            );
            Ok(())
        })
    }
}

/// The `crm.retention_logs` kind and its handler. `delivery_kinds` are the job kinds of other
/// modules that carry events into the CRM (the composition root names Web's).
#[must_use]
pub fn retention_job(
    config: RetentionConfig,
    jobs: LateJobs,
    delivery_kinds: &'static [&'static str],
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(RetentionLogs {
            config,
            jobs,
            delivery_kinds,
        }),
    )
}

/// Daily at 03:17 UTC, once after a missed fire, never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "17 3 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
