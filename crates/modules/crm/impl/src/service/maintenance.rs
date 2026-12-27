//! The CRM's scheduled work (CC4 D8, D15, D19): `crm.hygiene` raises `next_action_missing`,
//! `crm.reconcile` repairs the next-action mirror and the company summaries, and
//! `crm.housekeeping` purges old tool requests, merge records and signals (the trash goes through
//! the privacy sweeper). Every run checks `crm.enabled`
//! first and does nothing while it is off; the schedules catch up once afterwards.

use jiff::{SignedDuration, Zoned, civil::Weekday};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::DealNextActionMissingV1;
use wrapt_tasks_api::TasksError;

use super::{Failure, Service, acl_snapshot, deals, in_tx, unavailable};
use crate::repo;

/// Business days (Monday to Friday, UTC) before a deal without an accepted next action is
/// reported.
const HYGIENE_BUSINESS_DAYS: i64 = 2;
/// Days between two reports about one deal.
const HYGIENE_REPEAT_DAYS: i64 = 7;
/// Days a deleted entity or a tool request is kept.
const KEEP_DAYS: i64 = 30;
/// Days a merge record (the snapshot an admin can rebuild from) is kept (CC6 D8).
pub(crate) const MERGE_RECORD_DAYS: i64 = 90;
const PAGE: i64 = 200;

fn zoned(at: Timestamp) -> Zoned {
    at.as_jiff().to_zoned(jiff::tz::TimeZone::UTC)
}

fn is_business_day(day: Weekday) -> bool {
    !matches!(day, Weekday::Saturday | Weekday::Sunday)
}

/// Whole business days elapsed from `since` to `now`: the Monday-to-Friday dates after
/// `since`'s date up to `now`'s, less the last one while `now`'s time of day has not yet
/// reached `since`'s.
pub(crate) fn business_days_between(since: Timestamp, now: Timestamp) -> i64 {
    let (from, to) = (zoned(since), zoned(now));
    if to <= from {
        return 0;
    }
    let (mut day, end) = (from.date(), to.date());
    let mut n = 0;
    while day < end {
        match day.tomorrow() {
            Ok(next) => day = next,
            Err(_) => break,
        }
        if is_business_day(day.weekday()) {
            n += 1;
        }
    }
    if n > 0 && is_business_day(end.weekday()) && to.time() < from.time() {
        n -= 1;
    }
    n
}

impl Service {
    /// Reports open deals of active companies that have had no accepted next action for two
    /// business days, at most once per seven days. The marker and the event share a transaction.
    /// Returns how many deals were reported.
    pub(crate) async fn run_hygiene(&self, cx: &Ctx) -> Result<usize, Failure> {
        self.enabled(cx)?;
        let candidates: Vec<Uuid> = {
            let mut tx = self.begin(cx).await?;
            let ids = sqlx::query_scalar(
                "SELECT d.id FROM crm.deal d JOIN crm.company c ON c.id = d.company_id \
                 WHERE d.status = 'open' AND d.deleted_at IS NULL AND c.deleted_at IS NULL \
                 AND c.status = 'active' AND d.no_next_action_since IS NOT NULL \
                 AND (d.no_next_action_notified_at IS NULL \
                      OR d.no_next_action_notified_at <= $1::timestamptz - make_interval(days => $2::int)) \
                 ORDER BY d.id",
            )
            .bind(cx.now())
            .bind(i32::try_from(HYGIENE_REPEAT_DAYS).map_err(unavailable)?)
            .fetch_all(&mut *tx)
            .await?;
            tx.rollback().await?;
            ids
        };
        let mut raised = 0;
        for id in candidates {
            self.enabled(cx)?;
            let (s, caller) = (self.clone(), cx.clone());
            let did = in_tx(&self.deps.db, cx, move |tx| {
                let (s, cx) = (s.clone(), caller.clone());
                Box::pin(async move {
                    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                        "{} WHERE d.id = $1 AND d.status = 'open' AND d.deleted_at IS NULL \
                         AND c.deleted_at IS NULL AND c.status = 'active' FOR UPDATE OF d",
                        repo::DEAL_SELECT
                    )))
                    .bind(id)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some(row) = row else { return Ok(false) };
                    let deal = repo::deal_of(&row)?;
                    let marks = sqlx::query(
                        "SELECT no_next_action_since, no_next_action_notified_at FROM crm.deal WHERE id = $1",
                    )
                    .bind(id)
                    .fetch_one(&mut **tx)
                    .await?;
                    let since: Option<Timestamp> = marks.try_get("no_next_action_since")?;
                    let notified: Option<Timestamp> = marks.try_get("no_next_action_notified_at")?;
                    let Some(since) = since else { return Ok(false) };
                    let recent = notified.is_some_and(|at| {
                        at.as_jiff()
                            .checked_add(SignedDuration::from_hours(24 * HYGIENE_REPEAT_DAYS))
                            .is_ok_and(|due| due > cx.now().as_jiff())
                    });
                    if recent || business_days_between(since, cx.now()) < HYGIENE_BUSINESS_DAYS {
                        return Ok(false);
                    }
                    sqlx::query("UPDATE crm.deal SET no_next_action_notified_at = $2 WHERE id = $1")
                        .bind(id)
                        .bind(cx.now())
                        .execute(&mut **tx)
                        .await?;
                    let recipient = match deal.owner_id {
                        Some(owner) => Some(owner),
                        None => sqlx::query_scalar::<_, Option<Uuid>>(
                            "SELECT lead_user_id FROM crm.pipeline WHERE id = $1",
                        )
                        .bind(deal.pipeline_id)
                        .fetch_optional(&mut **tx)
                        .await?
                        .flatten(),
                    };
                    s.emit(
                        tx,
                        "crm.deal.next_action_missing",
                        &deal.key(),
                        deal.id,
                        deal.version,
                        &DealNextActionMissingV1 {
                            deal: deal.key(),
                            company: deal.company_key(),
                            since,
                            recipient,
                        },
                        acl_snapshot(&deal.guard())?,
                        deals::facets(&deal),
                    )
                    .await?;
                    Ok(true)
                })
            })
            .await?;
            raised += usize::from(did);
        }
        Ok(raised)
    }

    /// Re-reads each open projected task through Tasks (a missing or unreadable one closes its row).
    async fn reread_open_tasks(
        &self,
        cx: &Ctx,
        tasks: &dyn wrapt_tasks_api::TasksService,
    ) -> Result<(), Failure> {
        let mut after: Option<Uuid> = None;
        loop {
            let page: Vec<(Uuid, String)> = {
                let mut tx = self.begin(cx).await?;
                let rows = sqlx::query(
                    "SELECT task_id, task_key FROM crm.linked_task \
                     WHERE status NOT IN ('done', 'canceled') AND ($1::uuid IS NULL OR task_id > $1) \
                     ORDER BY task_id LIMIT $2",
                )
                .bind(after)
                .bind(PAGE)
                .fetch_all(&mut *tx)
                .await?;
                tx.rollback().await?;
                rows.iter()
                    .map(|r| Ok((r.try_get("task_id")?, r.try_get("task_key")?)))
                    .collect::<Result<_, sqlx::Error>>()?
            };
            let Some((last, _)) = page.last() else { break };
            after = Some(*last);
            for (task_id, key) in page {
                let snapshot = match tasks.get(cx, &key).await {
                    Ok(task) => Some(task),
                    Err(TasksError::NotFound) => None,
                    Err(e) => return Err(super::next_action::from_tasks(e).into()),
                };
                let (s, caller) = (self.clone(), cx.clone());
                in_tx(&self.deps.db, cx, move |tx| {
                    let (s, cx, snapshot) = (s.clone(), caller.clone(), snapshot.clone());
                    Box::pin(async move { s.apply_task(tx, &cx, task_id, snapshot.as_ref()).await })
                })
                .await?;
            }
        }
        Ok(())
    }

    /// Repairs what the consumer may have missed: re-reads each open projected task through
    /// Tasks (a missing or unreadable one closes its row), recomputes every open deal's mirror
    /// and every company summary from the timeline.
    pub(crate) async fn run_reconcile(&self, cx: &Ctx) -> Result<(), Failure> {
        self.enabled(cx)?;
        // Without Tasks the open projected tasks cannot be re-read: that pass is skipped (the
        // consumer is held and catches up on enable); the mirrors below need no Tasks.
        if let Some(tasks) = self.deps.tasks.get() {
            self.reread_open_tasks(cx, tasks.as_ref()).await?;
        } else {
            tracing::info!(
                "crm reconcile: re-reading tasks skipped, the tasks module is not enabled"
            );
        }
        let mut after: Option<Uuid> = None;
        loop {
            let ids: Vec<Uuid> = {
                let mut tx = self.begin(cx).await?;
                let ids = sqlx::query_scalar(
                    "SELECT id FROM crm.deal WHERE (status = 'open' AND deleted_at IS NULL \
                     OR next_action_task_id IS NOT NULL OR no_next_action_since IS NOT NULL) \
                     AND ($1::uuid IS NULL OR id > $1) ORDER BY id LIMIT $2",
                )
                .bind(after)
                .bind(PAGE)
                .fetch_all(&mut *tx)
                .await?;
                tx.rollback().await?;
                ids
            };
            let Some(last) = ids.last() else { break };
            after = Some(*last);
            for id in ids {
                let (s, caller) = (self.clone(), cx.clone());
                in_tx(&self.deps.db, cx, move |tx| {
                    let (s, cx) = (s.clone(), caller.clone());
                    Box::pin(async move { s.recompute_mirror(tx, &cx, id).await.map(|_| ()) })
                })
                .await?;
            }
        }
        let mut tx = self.begin_write(cx).await?;
        sqlx::query(
            "INSERT INTO crm.company_summary (company_id, last_activity_at, last_meeting_at, \
                 next_meeting_at, refreshed_at) \
             SELECT c.id, \
                 max(t.occurred_at) FILTER (WHERE t.occurred_at <= $1), \
                 max(t.occurred_at) FILTER (WHERE t.kind = 'meeting.held'), \
                 min(t.occurred_at) FILTER (WHERE t.kind = 'meeting.scheduled' AND t.occurred_at >= $1), \
                 $1 \
             FROM crm.company c LEFT JOIN crm.timeline_item t ON t.company_id = c.id \
                 AND (t.payload->>'private') IS DISTINCT FROM 'true' \
             WHERE c.deleted_at IS NULL AND c.status <> 'merged' \
             GROUP BY c.id \
             ON CONFLICT (company_id) DO UPDATE SET last_activity_at = EXCLUDED.last_activity_at, \
                 last_meeting_at = EXCLUDED.last_meeting_at, next_meeting_at = EXCLUDED.next_meeting_at, \
                 refreshed_at = EXCLUDED.refreshed_at",
        )
        .bind(cx.now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        // The web, product and revenue columns (CC5 D5): the seven-day windows move every day.
        let mut after: Option<Uuid> = None;
        loop {
            let ids: Vec<Uuid> = {
                let mut tx = self.begin(cx).await?;
                let ids = sqlx::query_scalar(
                    "SELECT company_id FROM crm.company_summary \
                     WHERE $1::uuid IS NULL OR company_id > $1 ORDER BY company_id LIMIT $2",
                )
                .bind(after)
                .bind(PAGE)
                .fetch_all(&mut *tx)
                .await?;
                tx.rollback().await?;
                ids
            };
            let Some(last) = ids.last() else { break };
            after = Some(*last);
            let (s, caller) = (self.clone(), cx.clone());
            in_tx(&self.deps.db, cx, move |tx| {
                let (s, ids) = (s.clone(), ids.clone());
                let _ = &caller;
                Box::pin(async move { s.refresh_signal_columns_many(tx, &ids).await })
            })
            .await?;
        }
        Ok(())
    }

    /// Purges tool requests older than 30 days, merge records older than 90 days and the signal
    /// stores. Deals and companies in the trash are purged by the privacy sweeper's `crm.trash`
    /// rule (`purge_trash`), so legal holds apply.
    pub(crate) async fn run_housekeeping(&self, cx: &Ctx) -> Result<(), Failure> {
        self.enabled(cx)?;
        let before = Timestamp::from_jiff(
            cx.now()
                .as_jiff()
                .checked_sub(SignedDuration::from_hours(24 * KEEP_DAYS))
                .map_err(unavailable)?,
        );
        let mut tx = self.begin(cx).await?;
        sqlx::query("DELETE FROM crm.tool_request WHERE created_at < $1")
            .bind(before)
            .execute(&mut *tx)
            .await?;
        // Person snapshots hold personal data, so they must not outlive the rebuild window.
        let records_before = Timestamp::from_jiff(
            cx.now()
                .as_jiff()
                .checked_sub(SignedDuration::from_hours(24 * MERGE_RECORD_DAYS))
                .map_err(unavailable)?,
        );
        sqlx::query("DELETE FROM crm.merge_record WHERE at < $1")
            .bind(records_before)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.purge_signals(cx).await
    }

    /// Retention of the signal stores (CC5 D13): rollups and signals after 25 months, usage after
    /// 15 days, and the folded Inbox items of past days resolved.
    async fn purge_signals(&self, cx: &Ctx) -> Result<(), Failure> {
        let now = zoned(cx.now());
        let rollups = Timestamp::from_jiff(
            now.checked_sub(jiff::Span::new().months(25))
                .map_err(unavailable)?
                .timestamp(),
        );
        let today = wrapt_core::Date::from_jiff(now.date()).map_err(unavailable)?;
        let mut tx = self.begin(cx).await?;
        sqlx::query(
            "DELETE FROM crm.timeline_item \
             WHERE kind IN ('web.day', 'product.week', 'signal') AND occurred_at < $1",
        )
        .bind(rollups)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM crm.account_usage WHERE date < $1::date - 15")
            .bind(today)
            .execute(&mut *tx)
            .await?;
        let days: Vec<wrapt_core::Date> = sqlx::query_scalar(
            "SELECT DISTINCT day FROM crm.signal_delivery WHERE day < $1 AND folded > 0 \
             ORDER BY day",
        )
        .bind(today)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        if days.is_empty() {
            return self.drop_past_deliveries(cx, today).await;
        }
        let shell = self
            .deps
            .inbox
            .get()
            .ok_or_else(|| Failure::Error(unavailable("inbox")))?;
        for day in days {
            shell
                .resolve(cx, crate::inbox::SIGNAL_FOLDED, &format!("folded:{day}"))
                .await
                .map_err(unavailable)?;
        }
        self.drop_past_deliveries(cx, today).await
    }

    /// The cap counts only the current day, so past days' rows can go once they are resolved.
    async fn drop_past_deliveries(&self, cx: &Ctx, today: wrapt_core::Date) -> Result<(), Failure> {
        let mut tx = self.begin(cx).await?;
        sqlx::query("DELETE FROM crm.signal_delivery WHERE day < $1")
            .bind(today)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::business_days_between;

    fn at(s: &str) -> super::Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn a_friday_morning_gap_counts_the_weekdays_after_it_only() {
        // Friday 2026-10-23 09:00 UTC.
        let since = at("2026-10-23T09:00:00Z");
        assert_eq!(business_days_between(since, at("2026-10-24T09:00:00Z")), 0);
        assert_eq!(business_days_between(since, at("2026-10-26T09:00:00Z")), 1);
        assert_eq!(business_days_between(since, at("2026-10-27T07:00:00Z")), 1);
        assert_eq!(business_days_between(since, at("2026-10-27T09:00:00Z")), 2);
        assert_eq!(business_days_between(since, at("2026-10-22T09:00:00Z")), 0);
    }
}
