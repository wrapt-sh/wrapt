//! The schedule (plan D8, D9): the static hourly job `campaigns.spend_import_tick` creates the
//! requested runs that `AdImportDirectory::plan` hands to the connector. The import itself runs in
//! the connector's stream and the consumer, not here. Per `active` account: a daily run (the last 30
//! days ending yesterday) once the account's own local time is 06:00 or later and no daily run exists
//! for that local date; a 90-day re-read on the first tick of a month; backfill steps of 30 days
//! behind `backfill_cursor`, never older than 12 months. A request nobody picked up for 36 hours
//! makes the account `needs_setup: connector not running`; staged rows older than 48 hours go;
//! token expiry warnings come at 14 and 3 days.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_campaigns_api::CampaignsError;
use wrapt_core::{Ctx, Date, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use super::repo::{self, AccountRow, RunRow};
use super::status::{self, Notice, change_status};
use crate::CampaignsDeps;
use crate::service::{Failure, Service};

/// The hourly job that creates the requested import runs.
pub const SPEND_IMPORT_TICK: &str = "campaigns.spend_import_tick";

/// The days a daily run re-reads, ending yesterday.
const DAILY_DAYS: i64 = 30;
/// The days the monthly run re-reads.
const MONTHLY_DAYS: i64 = 90;
/// The days of one backfill step.
const STEP_DAYS: i64 = 30;
/// Hours before an unpicked request makes the account `needs_setup`.
const NOT_PICKED_UP_HOURS: i64 = 36;
/// Hours before staged rows and unfinished runs are dropped.
const STAGE_HOURS: i64 = 48;
/// The detail the discovery clears when the connector is back.
pub(crate) const CONNECTOR_NOT_RUNNING: &str = "connector not running";

pub(crate) fn add_days(d: Date, n: i64) -> Date {
    d.as_jiff()
        .checked_add(jiff::Span::new().days(n))
        .ok()
        .and_then(|j| Date::from_jiff(j).ok())
        .unwrap_or(d)
}

/// `d` minus twelve months, the furthest back the importer reads.
pub(crate) fn twelve_months_back(d: Date) -> Date {
    d.as_jiff()
        .checked_sub(jiff::Span::new().months(12))
        .ok()
        .and_then(|j| Date::from_jiff(j).ok())
        .unwrap_or(d)
}

/// The first day of the quarter `d` is in.
fn quarter_start(d: Date) -> Date {
    let j = d.as_jiff();
    let month = ((j.month() - 1) / 3) * 3 + 1;
    Date::from_jiff(jiff::civil::date(j.year(), month, 1)).unwrap_or(d)
}

/// The account's local date and hour at `now`; an unknown zone name reads as UTC.
pub(crate) fn local(now: Timestamp, tz: &str) -> (Date, i8) {
    let zone = jiff::tz::TimeZone::get(tz).unwrap_or(jiff::tz::TimeZone::UTC);
    let z = now.as_jiff().to_zoned(zone);
    (Date::from_jiff(z.date()).unwrap_or(Date::MIN), z.hour())
}

/// The furthest back a backfill goes: the admin's start (or the first day of the quarter minus 90
/// days), never older than 12 months.
pub(crate) fn backfill_floor(account: &AccountRow, today: Date) -> Date {
    let default = add_days(quarter_start(today), -90);
    account
        .backfill_from
        .unwrap_or(default)
        .max(twelve_months_back(today))
}

/// Creates the next backfill step behind the cursor, if the floor is not reached and no step is open.
pub(crate) async fn backfill_next(
    tx: &mut Tx,
    account: &AccountRow,
    today: Date,
    now: Timestamp,
) -> Result<(), Failure> {
    let Some(cursor) = account.backfill_cursor else {
        return Ok(());
    };
    let floor = backfill_floor(account, today);
    if cursor <= floor {
        return Ok(());
    }
    let to = add_days(cursor, -1);
    let from = add_days(cursor, -STEP_DAYS).max(floor);
    repo::insert_run(tx, account.id, "backfill", from, to, None, None, now).await?;
    Ok(())
}

/// A backfill step completed: the cursor moves back to its start and the next step is requested.
pub(crate) async fn backfill_done(
    tx: &mut Tx,
    account: &AccountRow,
    run: &RunRow,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.ad_account SET backfill_cursor = LEAST(coalesce(backfill_cursor, $2), $2), \
         updated_at = $3 WHERE id = $1",
    )
    .bind(account.id)
    .bind(run.window_from)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    if let Some(fresh) = repo::account_by_id(tx, account.id, false).await? {
        let (today, _) = local(now, &fresh.timezone);
        backfill_next(tx, &fresh, today, now).await?;
    }
    Ok(())
}

/// Requests a re-read after a mapping change or a switch-on: from the earliest of the mapped
/// campaign's start, the first day of the quarter minus 90 days and the admin's start, never older
/// than 12 months, up to yesterday. An open `remap` request is widened instead of duplicated.
pub(crate) async fn request_mapping_window(
    tx: &mut Tx,
    account: &AccountRow,
    campaign_start: Option<Date>,
    now: Timestamp,
) -> Result<(), Failure> {
    let (today, _) = local(now, &account.timezone);
    let mut from = add_days(quarter_start(today), -90);
    for earlier in [campaign_start, account.backfill_from]
        .into_iter()
        .flatten()
    {
        from = from.min(earlier);
    }
    let from = from.max(twelve_months_back(today));
    let to = add_days(today, -1);
    if from > to {
        return Ok(());
    }
    if repo::insert_run(tx, account.id, "remap", from, to, None, None, now)
        .await?
        .is_some()
    {
        return Ok(());
    }
    // A remap is already open. One that has not been handed out is widened; one that is being
    // read cannot change its window, so the older days it does not cover get a resync of their own.
    let open: Option<(String, Date)> = sqlx::query_as(
        "SELECT status, window_from FROM campaigns.import_run \
         WHERE ad_account_id = $1 AND kind = 'remap' AND status IN ('requested', 'running')",
    )
    .bind(account.id)
    .fetch_optional(&mut **tx)
    .await?;
    match open {
        Some((status, _)) if status == "requested" => {
            sqlx::query(
                "UPDATE campaigns.import_run SET window_from = LEAST(window_from, $2) \
                 WHERE ad_account_id = $1 AND kind = 'remap' AND status = 'requested'",
            )
            .bind(account.id)
            .bind(from)
            .execute(&mut **tx)
            .await?;
        }
        Some((_, covered_from)) if from < covered_from => {
            let gap_to = add_days(covered_from, -1);
            if repo::insert_run(tx, account.id, "resync", from, gap_to, None, None, now)
                .await?
                .is_none()
            {
                sqlx::query(
                    "UPDATE campaigns.import_run SET window_from = LEAST(window_from, $2) \
                     WHERE ad_account_id = $1 AND kind = 'resync' AND status = 'requested'",
                )
                .bind(account.id)
                .bind(from)
                .execute(&mut **tx)
                .await?;
            }
        }
        _ => {}
    }
    Ok(())
}

impl Service {
    /// Switches an account on: `active`, with the backfill cursor at the start of the daily window
    /// and the admin's optional start. Switching on an account whose currency differs from its
    /// project's makes it `blocked_currency` instead. Returns the status it ended in.
    pub(crate) async fn switch_account_on(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        account_id: Uuid,
        backfill_from: Option<Date>,
        notices: &mut Vec<Notice>,
    ) -> Result<String, Failure> {
        let now = cx.now();
        let account = repo::account_by_id(tx, account_id, true)
            .await?
            .ok_or(CampaignsError::NotFound)?;
        let project = crate::repo::project_of(account.project_id);
        let company = self.company_currency(Some(project)).await?;
        if account.currency != company {
            change_status(
                &self.deps.events,
                tx,
                &account,
                "blocked_currency",
                "The account currency differs from the project's",
                now,
                notices,
            )
            .await?;
            return Ok("blocked_currency".to_owned());
        }
        let (today, _) = local(now, &account.timezone);
        sqlx::query(
            "UPDATE campaigns.ad_account SET backfill_from = $2, backfill_cursor = $3, updated_at = $4 WHERE id = $1",
        )
        .bind(account.id)
        .bind(backfill_from)
        .bind(add_days(today, -DAILY_DAYS))
        .bind(now)
        .execute(&mut **tx)
        .await?;
        change_status(&self.deps.events, tx, &account, "active", "", now, notices).await?;
        let fresh = repo::account_by_id(tx, account.id, false)
            .await?
            .ok_or(CampaignsError::NotFound)?;
        backfill_next(tx, &fresh, today, now).await?;
        Ok("active".to_owned())
    }

    /// One tick: stage cleanup, then every account in its own transaction.
    pub(crate) async fn run_spend_import_tick(&self, cx: &Ctx) -> Result<(), Failure> {
        if !self.deps.settings.is_on(&crate::ENABLED, cx.principal()) {
            return Ok(());
        }
        let now = cx.now();
        self.clean_stage(cx, now).await?;
        let mut tx = self.begin_read(cx).await?;
        let ids: Vec<Uuid> = repo::all_accounts(&mut tx)
            .await?
            .into_iter()
            .map(|a| a.id)
            .collect();
        tx.rollback().await.map_err(Failure::from)?;
        for id in ids {
            let mut notices = Vec::new();
            let mut tx = self.begin(cx).await?;
            let Some(account) = repo::account_by_id(&mut tx, id, true).await? else {
                tx.rollback().await.map_err(Failure::from)?;
                continue;
            };
            let expiring = self
                .tick_account(&mut tx, &account, now, &mut notices)
                .await?;
            tx.commit().await.map_err(Failure::from)?;
            status::deliver(&self.deps, cx, &notices).await;
            if let Some(days) = expiring {
                status::raise_expiring(&self.deps, cx, &account, days).await;
            }
        }
        Ok(())
    }

    /// Drops staged rows older than 48 hours and fails the runs that stayed `running` that long.
    async fn clean_stage(&self, cx: &Ctx, now: Timestamp) -> Result<(), Failure> {
        let cutoff = Timestamp::from_jiff(
            now.as_jiff()
                .checked_sub(jiff::SignedDuration::from_hours(STAGE_HOURS))
                .map_err(crate::service::unavailable)?,
        );
        let mut tx = self.begin(cx).await?;
        sqlx::query("DELETE FROM campaigns.ad_stage_day WHERE staged_at < $1")
            .bind(cutoff)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE campaigns.import_run SET status = 'failed', error_code = 'timeout', finished_at = $2 \
             WHERE status = 'running' AND started_at < $1",
        )
        .bind(cutoff)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await.map_err(Failure::from)?;
        Ok(())
    }

    /// The work of one account; returns the expiry warning (14 or 3) that is due, if any.
    async fn tick_account(
        &self,
        tx: &mut Tx,
        account: &AccountRow,
        now: Timestamp,
        notices: &mut Vec<Notice>,
    ) -> Result<Option<i64>, Failure> {
        let mut account = account.clone();
        if account.status == "active" {
            let stale: Option<i32> = sqlx::query_scalar(
                "SELECT 1 FROM campaigns.import_run WHERE ad_account_id = $1 AND status = 'requested' \
                 AND requested_at < $2 LIMIT 1",
            )
            .bind(account.id)
            .bind(Timestamp::from_jiff(
                now.as_jiff()
                    .checked_sub(jiff::SignedDuration::from_hours(NOT_PICKED_UP_HOURS))
                    .map_err(crate::service::unavailable)?,
            ))
            .fetch_optional(&mut **tx)
            .await?;
            if stale.is_some() {
                change_status(
                    &self.deps.events,
                    tx,
                    &account,
                    "needs_setup",
                    CONNECTOR_NOT_RUNNING,
                    now,
                    notices,
                )
                .await?;
                account.status = "needs_setup".to_owned();
            }
        }
        if account.status == "active" {
            let (today, hour) = local(now, &account.timezone);
            if hour >= 6 {
                self.create_scheduled(tx, &account, today, now).await?;
            }
            backfill_next(tx, &account, today, now).await?;
        }
        if status::PROBLEM.contains(&account.status.as_str()) {
            notices.push(Notice::Attention {
                account: account.id,
                project: account.project_id,
                platform: account.platform.clone(),
                status: account.status.clone(),
                detail: account.status_detail.clone(),
            });
        }
        Ok(account
            .token_expires_at
            .filter(|_| account.status != "off")
            .and_then(|exp| {
                let left = exp.as_jiff().duration_since(now.as_jiff()).as_secs();
                let days = (left + 86_399).div_euclid(86_400);
                match days {
                    ..=3 => Some(3),
                    4..=14 => Some(14),
                    _ => None,
                }
            }))
    }

    async fn create_scheduled(
        &self,
        tx: &mut Tx,
        account: &AccountRow,
        today: Date,
        now: Timestamp,
    ) -> Result<(), Failure> {
        let have_daily: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM campaigns.import_run WHERE ad_account_id = $1 AND kind = 'daily' AND local_date = $2 LIMIT 1",
        )
        .bind(account.id)
        .bind(today)
        .fetch_optional(&mut **tx)
        .await?;
        if have_daily.is_none() {
            repo::insert_run(
                tx,
                account.id,
                "daily",
                add_days(today, -DAILY_DAYS),
                add_days(today, -1),
                Some(today),
                None,
                now,
            )
            .await?;
        }
        // The 90-day re-read: on the first day of a month, or when a month was missed and the
        // account already has history (a new account waits for the first).
        let month_start = Date::from_jiff(today.as_jiff().first_of_month()).unwrap_or(today);
        let have_monthly: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM campaigns.import_run WHERE ad_account_id = $1 AND kind = 'monthly' AND local_date >= $2 LIMIT 1",
        )
        .bind(account.id)
        .bind(month_start)
        .fetch_optional(&mut **tx)
        .await?;
        if have_monthly.is_none() {
            let history: Option<i32> = sqlx::query_scalar(
                "SELECT 1 FROM campaigns.import_run WHERE ad_account_id = $1 AND status = 'completed' \
                 AND local_date < $2 LIMIT 1",
            )
            .bind(account.id)
            .bind(month_start)
            .fetch_optional(&mut **tx)
            .await?;
            if today == month_start || history.is_some() {
                repo::insert_run(
                    tx,
                    account.id,
                    "monthly",
                    add_days(today, -MONTHLY_DAYS),
                    add_days(today, -1),
                    Some(today),
                    None,
                    now,
                )
                .await?;
            }
        }
        Ok(())
    }
}

struct Tick {
    service: Service,
}

impl JobHandler for Tick {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(SPEND_IMPORT_TICK, self.service.deps.clock.clone());
            crate::fence::snooze_if_set(&self.service.deps.db, &cx).await?;
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.service.run_spend_import_tick(&cx) => result
                    .map_err(|_| JobError::retryable("the spend import tick could not run")),
            }
        })
    }
}

/// `campaigns.spend_import_tick`.
#[must_use]
pub fn spend_import_tick_job(deps: CampaignsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: SPEND_IMPORT_TICK,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Tick {
            service: Service::new(deps),
        }),
    )
}

/// The hourly schedule of the tick: `5 * * * *` UTC (each account's own 06:00 falls on an hour).
#[must_use]
pub fn spend_import_tick_schedule() -> StaticSchedule {
    StaticSchedule {
        name: SPEND_IMPORT_TICK,
        cron: "5 * * * *",
        timezone: "UTC",
        kind: SPEND_IMPORT_TICK,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
