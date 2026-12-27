//! `campaigns.access_reminders` (plan 3.5 with amendment A3): a daily job that, for every
//! partner of an open campaign whose access ends within two weeks, makes a Tasks task for the
//! campaign owner and then raises the Inbox item. The two steps are a durable state on the
//! partner row (`reminder_task_key`, `reminder_notified_at`), not one transaction: each run
//! finishes what an earlier run left half done. The task has a deterministic idempotency key and
//! the item a dedupe key, so a repeat of either step creates nothing new. Titles name the outlet
//! or the person's key, never the person.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_campaigns_api::CampaignsError;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, StaticSchedule};
use wrapt_shell_api::{InboxDraft, InboxService, PrimaryAction};

use crate::CampaignsDeps;
use crate::inbox::{ACCESS_EXPIRING, access_expiring_key};
use crate::jobs::today;
use crate::partner_repo::{self as prepo, DueReminder};
use crate::repo;
use crate::service::{Failure, Service, in_tx, unavailable};
use crate::windows::plus_days;

/// Raises the reminders for partner access that ends soon.
pub const ACCESS_REMINDERS: &str = "campaigns.access_reminders";

/// How many days ahead of the expiry the reminder is made.
const LEAD_DAYS: i32 = 14;

fn task_key_of(partner: uuid::Uuid, expires_at: &str) -> String {
    format!("campaigns.access_reminder:{partner}:{expires_at}")
}

impl Service {
    /// Finishes one partner's reminder; returns whether the Inbox item was raised now.
    async fn remind_one(
        &self,
        cx: &Ctx,
        inbox: &Arc<dyn InboxService>,
        d: &DueReminder,
    ) -> Result<bool, Failure> {
        let task_key = match &d.task_key {
            Some(k) => k.clone(),
            None => {
                // A reminder is a task: without Tasks nothing is written, and the daily run
                // takes it up after Tasks is enabled.
                let Some(tasks) = self.deps.tasks.get() else {
                    tracing::info!("access reminder skipped: the tasks module is not enabled");
                    return Ok(false);
                };
                let who = if d.outlet.trim().is_empty() {
                    d.person_key
                        .clone()
                        .unwrap_or_else(|| "a partner".to_owned())
                } else {
                    d.outlet.trim().chars().take(60).collect()
                };
                let body = json!({
                    "title": format!("Trial access ends for {who}: extend or close"),
                    "type": "mkt",
                    "due_date": d.expires_at,
                    "assignee_id": d.owner,
                    "source": {"ref": d.campaign_key},
                    "custom": {"campaign": d.slug},
                    "idempotency_key": task_key_of(d.partner, &d.expires_at),
                });
                let create = serde_json::from_value(body).map_err(unavailable)?;
                let task = tasks
                    .create(cx, create)
                    .await
                    .map_err(|_| CampaignsError::Unavailable)?;
                let key = task.key.clone();
                {
                    let mut tx = self.begin(cx).await?;
                    // Indexing is a convenience; the consumer keeps the index current.
                    let _ = repo::upsert_task_index(&mut tx, d.campaign, &task).await;
                    let _ = tx.commit().await;
                }
                let (partner, expires, stored) = (d.partner, d.expires_at.clone(), key.clone());
                let still = in_tx(&self.deps.db, cx, move |tx| {
                    let (expires, stored) = (expires.clone(), stored.clone());
                    Box::pin(async move {
                        prepo::set_reminder_task(tx, partner, &expires, &stored).await
                    })
                })
                .await?;
                if !still {
                    // The access was recorded again meanwhile: the next run starts over.
                    return Ok(false);
                }
                key
            }
        };
        let subject = d
            .campaign_key
            .parse()
            .map_err(|_| CampaignsError::Unavailable)?;
        inbox
            .raise(
                cx,
                InboxDraft {
                    project_id: None,
                    type_id: ACCESS_EXPIRING.to_owned(),
                    recipients: vec![UserId::from_uuid(d.owner)],
                    subject_ref: Some(subject),
                    source_ref: Some(ACCESS_REMINDERS.to_owned()),
                    title: format!(
                        "Partner access on {} ends on {}",
                        d.campaign_key, d.expires_at
                    ),
                    body_md: format!("Extend or close it; {task_key} tracks the follow-up."),
                    due_at: None,
                    group_vars: Default::default(),
                    primary_action: PrimaryAction::Open,
                    dedupe_key: Some(access_expiring_key(d.partner, &d.expires_at)),
                    test: false,
                },
            )
            .await
            .map_err(|_| CampaignsError::Unavailable)?;
        let (partner, expires, at) = (d.partner, d.expires_at.clone(), cx.now());
        in_tx(&self.deps.db, cx, move |tx| {
            let expires = expires.clone();
            Box::pin(async move { prepo::set_reminder_notified(tx, partner, &expires, at).await })
        })
        .await?;
        Ok(true)
    }

    /// One run: every partner is tried, and the run fails (to be retried) when any step did.
    pub(crate) async fn run_access_reminders(&self, cx: &Ctx) -> Result<usize, Failure> {
        if !self.deps.settings.is_on(&crate::ENABLED, cx.principal()) {
            return Ok(0);
        }
        let today = today(self.deps.clock.as_ref()).ok_or(CampaignsError::Unavailable)?;
        let horizon = plus_days(today, LEAD_DAYS).ok_or(CampaignsError::Unavailable)?;
        let Some(inbox) = self.deps.inbox.get() else {
            return Err(CampaignsError::Unavailable.into());
        };
        let mut tx = self.begin(cx).await?;
        let due = prepo::due_reminders(&mut tx, &horizon.to_string()).await?;
        tx.rollback().await.map_err(Failure::from)?;
        let (mut raised, mut failed) = (0, false);
        for d in &due {
            match self.remind_one(cx, inbox, d).await {
                Ok(true) => raised += 1,
                Ok(false) => {}
                Err(_) => failed = true,
            }
        }
        if failed {
            return Err(CampaignsError::Unavailable.into());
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
            let cx = Ctx::system(ACCESS_REMINDERS, self.service.deps.clock.clone());
            crate::fence::snooze_if_set(&self.service.deps.db, &cx).await?;
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.service.run_access_reminders(&cx) => result
                    .map(|_| ())
                    .map_err(|_| JobError::retryable("the access reminders could not be finished")),
            }
        })
    }
}

/// `campaigns.access_reminders`.
#[must_use]
pub fn access_reminders_job(deps: CampaignsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: ACCESS_REMINDERS,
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

/// The daily schedule of the access reminders: `15 7 * * *` UTC, after the date reminders.
#[must_use]
pub fn access_reminders_schedule() -> StaticSchedule {
    StaticSchedule {
        name: ACCESS_REMINDERS,
        cron: "15 7 * * *",
        timezone: "UTC",
        kind: ACCESS_REMINDERS,
        args: json!({}),
        queue: None,
        misfire: wrapt_jobs::Misfire::RunOnce,
        overlap: wrapt_jobs::Overlap::Skip,
    }
}
