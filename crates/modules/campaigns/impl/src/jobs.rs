//! Registered jobs (plan amendments A3 and A6). Both are enqueued in the transaction that changes
//! the campaign, run as the platform even while the module is switched off (the change is
//! committed and its tasks are owed), and are safe to repeat: they compare before they write.
//!
//! - `campaigns.propagate_acl` copies a campaign's access onto every task that names it as its
//!   source (archived ones too: Tasks enumerates them, the index holds only live tasks), through
//!   `TasksService::set_source_acl`, until the campaign's access no longer changes under it.
//!   The `campaigns.tasks` consumer queues it when a task enters or re-enters the index under a
//!   restricted campaign.
//! - `campaigns.annotate_launch` is enqueued in the launch transaction (unique per campaign). It
//!   inserts the launch annotation if absent (the port returns the same id on a repeat), then
//!   stores the id on the campaign, so a crash between the two steps recovers on retry without a
//!   second annotation. `campaigns.propagate_acl` also retitles the campaign's annotations.
//! - `campaigns.date_reminders` runs daily and raises `campaigns.date_passed` for the owner of a
//!   planned campaign past its start date and of a live one past its end date. It reads, raises
//!   an Inbox item and changes no campaign.
//! - `campaigns.cancel_tasks` cancels the open tasks of a stopped campaign through
//!   `TasksService::cancel_by_source` and clears `stop_cancel_pending` only when none is open.

use std::{sync::Arc, time::Duration};

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;
use wrapt_campaigns_api::CampaignsError;
use wrapt_core::Date;
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, id::UserId, principal::Principal};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_shell_api::{InboxDraft, PrimaryAction};
use wrapt_tasks_api::{SourceAcl, TaskVisibility, TasksError};

use crate::CampaignsDeps;
use crate::inbox::{Passed, date_passed_key};
use crate::repo::{self, CampaignRow};
use crate::service::{Failure, Service, in_tx};

/// Copies a campaign's access onto its tasks.
pub const PROPAGATE_ACL: &str = "campaigns.propagate_acl";
/// Cancels the open tasks of a stopped campaign.
pub const CANCEL_TASKS: &str = "campaigns.cancel_tasks";

/// Creates the launch annotation and stores its id.
pub const ANNOTATE_LAUNCH: &str = "campaigns.annotate_launch";

/// Raises date reminders for planned and live campaigns whose dates have passed.
pub const DATE_REMINDERS: &str = "campaigns.date_reminders";

/// Today's date in UTC on `clock`.
pub(crate) fn today(clock: &dyn Clock) -> Option<Date> {
    Date::from_jiff(
        clock
            .now()
            .as_jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date(),
    )
    .ok()
}

/// The first instant after `day`, UTC: a campaign's end date includes that day.
fn end_of_day(day: Date) -> Option<wrapt_core::Timestamp> {
    let next = day.as_jiff().tomorrow().ok()?;
    let zoned = next.to_zoned(jiff::tz::TimeZone::UTC).ok()?;
    Some(wrapt_core::Timestamp::from_jiff(zoned.timestamp()))
}

/// Arguments of the per-campaign jobs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CampaignJobArgs {
    pub(crate) key: String,
}

/// How many times the access is re-read while tasks are being narrowed.
const ACL_ROUNDS: usize = 3;

/// How long a job that needs Tasks waits while Tasks is not enabled.
const TASKS_OFF_DELAY: Duration = Duration::from_secs(60);

pub(crate) fn spec(kind: &'static str) -> JobSpec {
    JobSpec {
        kind,
        queue: "default",
        // Tasks may be down for a while: more attempts than most jobs.
        max_attempts: 10,
        timeout: Duration::from_secs(5 * 60),
        critical: false,
    }
}

/// Whether Tasks refused because the task no longer points at the campaign.
fn detached(problems: &[wrapt_core::FieldError]) -> bool {
    !problems.is_empty() && problems.iter().all(|p| p.pointer == "/source")
}

/// The access of a campaign as the tasks should have it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Access {
    visibility: TaskVisibility,
    principals: Vec<Uuid>,
}

impl Access {
    /// Whether `task` already has this access.
    pub(crate) fn holds(&self, task: &wrapt_tasks_api::Task) -> bool {
        let mut have = task.principals.clone();
        have.sort_unstable();
        have.dedup();
        task.visibility == self.visibility && have == self.principals
    }

    pub(crate) fn of(row: &CampaignRow) -> Self {
        let restricted = row.visibility == "restricted";
        let mut principals = if restricted {
            row.acl_principals.clone()
        } else {
            Vec::new()
        };
        principals.sort_unstable();
        principals.dedup();
        Self {
            visibility: if restricted {
                TaskVisibility::Restricted
            } else {
                TaskVisibility::Org
            },
            principals,
        }
    }
}

impl Service {
    /// The campaign as the platform sees it, with its access generation; `None` when it is gone.
    async fn job_snapshot(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<(CampaignRow, i64)>, Failure> {
        let Some(which) = repo::parse_key(key) else {
            return Ok(None);
        };
        let mut tx = self.begin(cx).await?;
        let row = match repo::read_campaign(&mut tx, &Principal::system(), which, false).await {
            Ok(row) => row,
            Err(Failure::Error(CampaignsError::NotFound)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let (generation, _) = repo::acl_generations(&mut tx, row.id).await?;
        tx.rollback().await.map_err(Failure::from)?;
        Ok(Some((row, generation)))
    }

    /// Queues the propagation job when `task`, newly indexed under the campaign, does not have
    /// the access of a restricted campaign. An org campaign leaves its tasks as they are.
    pub(crate) async fn enforce_acl_on_entry(
        &self,
        tx: &mut wrapt_db::Tx,
        campaign: Uuid,
        task: &wrapt_tasks_api::Task,
    ) -> Result<(), Failure> {
        let row =
            match repo::read_campaign(tx, &Principal::system(), repo::Which::Id(campaign), false)
                .await
            {
                Ok(row) => row,
                Err(Failure::Error(CampaignsError::NotFound)) => return Ok(()),
                Err(e) => return Err(e),
            };
        if row.visibility == "restricted" && !Access::of(&row).holds(task) {
            let (generation, _) = repo::acl_generations(tx, row.id).await?;
            self.enqueue_acl_job(tx, &row, generation, Some(&task.key))
                .await?;
        }
        Ok(())
    }

    /// Narrows every task of the campaign to its access; repeated until the access is stable.
    /// The tasks come from Tasks itself, not from the index: the index drops archived tasks, and
    /// an archived task is still readable and restorable.
    pub(crate) async fn run_propagate_acl(&self, cx: &Ctx, key: &str) -> Result<(), Failure> {
        for _ in 0..ACL_ROUNDS {
            let Some((row, generation)) = self.job_snapshot(cx, key).await? else {
                return Ok(());
            };
            let tasks = self.tasks_handle()?;
            // The writes into Tasks run inside a fence hold: a purge waits for them to end.
            let hold = self.hold(cx).await?;
            let keys = tasks
                .source_task_keys(cx, key)
                .await
                .map_err(|_| CampaignsError::Unavailable)?;
            let access = Access::of(&row);
            let mut failed = false;
            for task in &keys {
                let acl = SourceAcl {
                    visibility: access.visibility,
                    principals: access.principals.clone(),
                };
                match tasks.set_source_acl(cx, task, key, acl).await {
                    Ok(_) => {}
                    // Gone, or moved to another source: nothing of this campaign's to narrow.
                    Err(TasksError::NotFound) => {}
                    Err(TasksError::Invalid(problems)) if detached(&problems) => {}
                    // Any other refusal leaves the task as it was: the job must not succeed.
                    Err(_) => failed = true,
                }
            }
            hold.release().await?;
            if failed {
                return Err(CampaignsError::Unavailable.into());
            }
            // Record what the tasks now hold, then look again: a change made meanwhile has a
            // newer generation (and a job of its own), and this run takes it too.
            let id = row.id;
            let current = in_tx(&self.deps.db, cx, move |tx| {
                Box::pin(async move {
                    repo::mark_acl_propagated(tx, id, generation).await?;
                    Ok(repo::acl_generations(tx, id).await?.0)
                })
            })
            .await?;
            if current == generation {
                // The annotations carry the campaign's visibility in their graph title.
                self.deps
                    .annotations
                    .retitle(cx, row.id)
                    .await
                    .map_err(|_| CampaignsError::Unavailable)?;
                return Ok(());
            }
        }
        Err(CampaignsError::Conflict.into())
    }

    /// Creates the launch annotation and stores its id. Ports never run inside a transaction:
    /// the campaign is read, the annotation is inserted if absent, and the id is stored after.
    pub(crate) async fn run_annotate_launch(&self, cx: &Ctx, key: &str) -> Result<(), Failure> {
        let Some((row, _)) = self.job_snapshot(cx, key).await? else {
            return Ok(());
        };
        let Some(launched) = row.launched_at else {
            return Ok(());
        };
        let id = row.id;
        let stored = in_tx(&self.deps.db, cx, move |tx| {
            Box::pin(async move { crate::lead_repo::annotation_id(tx, id).await })
        })
        .await?;
        if stored.is_some() {
            return Ok(());
        }
        let ends_at = row
            .end_date
            .and_then(end_of_day)
            .filter(|end| *end > launched);
        let hold = self.hold(cx).await?;
        let annotation = self
            .deps
            .annotations
            .launch_annotation(cx, &row.key(), &row.name, launched, ends_at, row.id)
            .await
            .map_err(|_| CampaignsError::Unavailable)?;
        hold.release().await?;
        in_tx(&self.deps.db, cx, move |tx| {
            Box::pin(async move { crate::lead_repo::set_annotation_id(tx, id, annotation).await })
        })
        .await
    }

    /// Cancels the open tasks of a stopped campaign and clears the flag when none is left.
    pub(crate) async fn run_cancel_tasks(&self, cx: &Ctx, key: &str) -> Result<(), Failure> {
        let Some((row, _)) = self.job_snapshot(cx, key).await? else {
            return Ok(());
        };
        let Some(by) = row.stop_by.filter(|_| row.stop_cancel_pending) else {
            return Ok(());
        };
        let tasks = self.tasks_handle()?;
        let hold = self.hold(cx).await?;
        let outcome = tasks
            .cancel_by_source(cx, key, UserId::from_uuid(by))
            .await
            .map_err(|_| CampaignsError::Unavailable)?;
        hold.release().await?;
        if outcome.open > 0 {
            return Err(CampaignsError::Unavailable.into());
        }
        let id = row.id;
        in_tx(&self.deps.db, cx, move |tx| {
            Box::pin(async move { repo::clear_cancel_pending(tx, id).await })
        })
        .await
    }
}

struct Handler {
    service: Service,
    kind: &'static str,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: CampaignJobArgs = job.args()?;
            let cx = Ctx::system(self.kind, self.service.deps.clock.clone());
            crate::fence::snooze_if_set(&self.service.deps.db, &cx).await?;
            // Durable work that needs Tasks: with Tasks off the job waits and keeps its attempts
            // (ADR-0115, PL7). The launch annotation does not touch Tasks.
            if self.kind != ANNOTATE_LAUNCH && !self.service.deps.tasks.is_available() {
                return Err(JobError::snooze(TASKS_OFF_DELAY));
            }
            // The launch annotation is Analytics' (PL7): it waits while Analytics is not enabled.
            if self.kind == ANNOTATE_LAUNCH && !self.service.deps.annotations.available() {
                return Err(JobError::snooze(TASKS_OFF_DELAY));
            }
            let work = async {
                match self.kind {
                    PROPAGATE_ACL => self.service.run_propagate_acl(&cx, &args.key).await,
                    ANNOTATE_LAUNCH => self.service.run_annotate_launch(&cx, &args.key).await,
                    _ => self.service.run_cancel_tasks(&cx, &args.key).await,
                }
            };
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = work => result.map_err(|_| {
                    // The access job's last step retitles the launch annotation (Analytics').
                    // While Analytics is off it waits and keeps its attempts.
                    if self.kind == PROPAGATE_ACL && !self.service.deps.annotations.available() {
                        JobError::snooze(TASKS_OFF_DELAY)
                    } else {
                        JobError::retryable("the campaign's tasks could not be updated")
                    }
                }),
            }
        })
    }
}

fn job(deps: CampaignsDeps, kind: &'static str) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        spec(kind),
        Arc::new(Handler {
            service: Service::new(deps),
            kind,
        }),
    )
}

/// `campaigns.propagate_acl`.
#[must_use]
pub fn propagate_acl_job(deps: CampaignsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, PROPAGATE_ACL)
}

/// `campaigns.cancel_tasks`.
#[must_use]
pub fn cancel_tasks_job(deps: CampaignsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, CANCEL_TASKS)
}

/// `campaigns.annotate_launch`.
#[must_use]
pub fn annotate_launch_job(deps: CampaignsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, ANNOTATE_LAUNCH)
}

/// A campaign whose date has passed, as the reminder job reads it.
struct Overdue {
    id: Uuid,
    key: String,
    owner: Uuid,
    passed: Passed,
}

impl Service {
    /// The planned campaigns past their start date and the live ones past their end date.
    async fn overdue(&self, cx: &Ctx, today: Date) -> Result<Vec<Overdue>, Failure> {
        let mut tx = self.begin(cx).await?;
        let rows = sqlx::query(
            "SELECT id, number, owner_id, status FROM campaigns.campaign \
             WHERE deleted_at IS NULL AND archived_at IS NULL AND \
             ((status = 'planned' AND start_date < $1) OR (status = 'live' AND end_date < $1)) \
             ORDER BY number",
        )
        .bind(today)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await.map_err(Failure::from)?;
        rows.iter()
            .map(|r| {
                let status: String = r.try_get("status")?;
                let number: i64 = r.try_get("number")?;
                Ok(Overdue {
                    id: r.try_get("id")?,
                    key: format!("{}-{number}", wrapt_campaigns_api::PREFIX.as_str()),
                    owner: r.try_get("owner_id")?,
                    passed: if status == "planned" {
                        Passed::Start
                    } else {
                        Passed::End
                    },
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(Into::into)
    }

    /// Raises one reminder per overdue campaign and date; returns how many were raised. An open
    /// item with the same dedupe key is updated, so a daily run does not pile them up.
    pub(crate) async fn run_date_reminders(&self, cx: &Ctx) -> Result<usize, Failure> {
        if !self.deps.settings.is_on(&crate::ENABLED, cx.principal()) {
            return Ok(0);
        }
        let today = today(self.deps.clock.as_ref()).ok_or(CampaignsError::Unavailable)?;
        let Some(inbox) = self.deps.inbox.get() else {
            return Err(CampaignsError::Unavailable.into());
        };
        let overdue = self.overdue(cx, today).await?;
        let mut raised = 0;
        for o in overdue {
            let subject = o.key.parse().map_err(|_| CampaignsError::Unavailable)?;
            let draft = InboxDraft {
                project_id: None,
                type_id: crate::inbox::DATE_PASSED.to_owned(),
                recipients: vec![UserId::from_uuid(o.owner)],
                subject_ref: Some(subject),
                source_ref: Some(DATE_REMINDERS.to_owned()),
                title: format!("The {} date of {} has passed", o.passed.word(), o.key),
                body_md: String::new(),
                due_at: None,
                group_vars: Default::default(),
                primary_action: PrimaryAction::Open,
                dedupe_key: Some(date_passed_key(o.id, o.passed)),
                test: false,
            };
            inbox
                .raise(cx, draft)
                .await
                .map_err(|_| CampaignsError::Unavailable)?;
            raised += 1;
        }
        Ok(raised)
    }
}

struct Reminders {
    service: Service,
}

impl JobHandler for Reminders {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(DATE_REMINDERS, self.service.deps.clock.clone());
            crate::fence::snooze_if_set(&self.service.deps.db, &cx).await?;
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.service.run_date_reminders(&cx) => result
                    .map(|_| ())
                    .map_err(|_| JobError::retryable("the date reminders could not be raised")),
            }
        })
    }
}

/// `campaigns.date_reminders`.
#[must_use]
pub fn date_reminders_job(deps: CampaignsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DATE_REMINDERS,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Reminders {
            service: Service::new(deps),
        }),
    )
}

/// The daily schedule of the reminders: `0 7 * * *` UTC.
#[must_use]
pub fn date_reminders_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DATE_REMINDERS,
        cron: "0 7 * * *",
        timezone: "UTC",
        kind: DATE_REMINDERS,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
