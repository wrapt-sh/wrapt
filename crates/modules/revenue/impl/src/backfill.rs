//! The backfill (plan DT7c D6): `revenue.ingestion_job` windows per object kind, one job per
//! source that runs them. The state lives in Postgres, never in the job: a run is
//! `source.backfill_started_at` with the kinds still to plan in `backfill_replan`, and the windows
//! in `revenue.ingestion_job`. Each page is written to ClickHouse and its cursor saved before the
//! next page is read, so the job is resumable at the page after a snooze, a failure or a restart.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use futures_util::future::join_all;
use jiff::ToSpan;
use jiff::tz::TimeZone;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_integrations_api::stripe::{
    RateProfile, StripeApiError, StripeListParams, StripeObjectKind,
};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec};
use wrapt_revenue_api::RevenueError;

use crate::RevenueDeps;
use crate::raw::FetchReason;
use crate::raw::columns::RawRow;
use crate::raw::objects::{More, invoice_line_rows, provenance, rows_for, subscription_item_rows};
use crate::raw::writer::{SourceRef, WriteError};
use crate::service::{Service, unavailable};
use crate::sources::{BACKFILL, BACKFILL_KINDS, BackfillArgs, SourceFull};

/// Windows read in parallel inside one run (DT7a's limiter is shared per connection).
const WINDOWS_IN_FLIGHT: usize = 4;
/// The longest a job waits for the night window before it looks at the source again.
const NIGHT_RECHECK: Duration = Duration::from_secs(10 * 60);
/// A write that was refused as stale is retried this many times in a row before the job fails.
const STALE_RETRIES: u32 = 3;
/// Stripe was founded in 2010; no object is older.
const EARLIEST_POSSIBLE: i64 = 1_262_304_000;
const DAY: i64 = 86_400;

/// The job spec and handler of `revenue.backfill`.
#[must_use]
pub fn backfill_job(deps: RevenueDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: BACKFILL,
            queue: "sync",
            max_attempts: 5,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Backfill {
            service: crate::service(deps),
        }),
    )
}

struct Backfill {
    service: Service,
}

impl JobHandler for Backfill {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: BackfillArgs = job.args()?;
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = async {
                    if args.timer {
                        self.service.backfill_due(args.source_id).await
                    } else {
                        self.service.run_backfill(args.source_id).await
                    }
                } => result,
            }
        })
    }
}

#[derive(Debug, Clone, FromRow)]
struct Window {
    id: Uuid,
    object_kind: String,
    window_from: Timestamp,
    window_to: Timestamp,
    cursor: Option<String>,
}

/// Why one page did not complete.
pub(crate) enum PageError {
    Api(StripeApiError),
    Write(WriteError),
    Store(RevenueError),
    Shape,
}

impl From<StripeApiError> for PageError {
    fn from(e: StripeApiError) -> Self {
        Self::Api(e)
    }
}
impl From<WriteError> for PageError {
    fn from(e: WriteError) -> Self {
        Self::Write(e)
    }
}
impl From<RevenueError> for PageError {
    fn from(e: RevenueError) -> Self {
        Self::Store(e)
    }
}

fn store(e: &RevenueError) -> JobError {
    // The purge fence is set (PL7 Revenue): the job ends, it does not retry.
    if matches!(e, wrapt_revenue_api::RevenueError::Disabled) {
        return JobError::Cancelled;
    }
    JobError::retryable(format!("the revenue store is unavailable ({})", e.reason()))
}

/// Calendar months (UTC) from the month of `from` to the month after `to`, as epoch seconds.
fn month_windows(from: i64, to: i64) -> Vec<(i64, i64)> {
    let zone = TimeZone::UTC;
    let Ok(start) = jiff::Timestamp::from_second(from) else {
        return Vec::new();
    };
    let mut month = start.to_zoned(zone.clone()).date().first_of_month();
    let mut windows = Vec::new();
    loop {
        let Ok(next) = month.checked_add(1.month()) else {
            break;
        };
        let (Ok(a), Ok(b)) = (month.to_zoned(zone.clone()), next.to_zoned(zone.clone())) else {
            break;
        };
        windows.push((a.timestamp().as_second(), b.timestamp().as_second()));
        if b.timestamp().as_second() > to {
            break;
        }
        month = next;
    }
    windows
}

impl Service {
    fn job_cx(&self) -> Ctx {
        Ctx::system("revenue.backfill", self.deps.clock.clone())
    }

    /// The timer of a run that waited for its start: hands over to the job that reads, unless a
    /// request started it earlier (that job runs already) or it is over.
    async fn backfill_due(&self, source_id: Uuid) -> Result<(), JobError> {
        let cx = self.job_cx();
        let mut tx = self.begin_w(&cx).await.map_err(|e| store(&e))?;
        let source = Self::source_by_id(&mut tx, source_id, false)
            .await
            .map_err(|e| store(&e))?;
        if let Some(source) = source
            && source.is_active()
            && source.backfill_started_at.is_some()
        {
            self.enqueue_backfill(
                &mut tx,
                source_id,
                &source.warehouse_id,
                self.deps.clock.now(),
            )
            .await
            .map_err(|e| store(&e))?;
        }
        tx.commit().await.map_err(|e| store(&unavailable(e)))
    }

    /// One invocation of the backfill job. Returns `Ok` when there is nothing (more) to do,
    /// `Snooze` to continue later.
    pub(crate) async fn run_backfill(&self, source_id: Uuid) -> Result<(), JobError> {
        let cx = self.job_cx();
        if !self.enabled(&cx) {
            // The gate off: do nothing, but keep the run alive for when it is on again.
            return Err(JobError::Snooze(NIGHT_RECHECK));
        }
        let started = tokio::time::Instant::now();
        loop {
            let mut tx = self.begin_w(&cx).await.map_err(|e| store(&e))?;
            let source = Self::source_by_id(&mut tx, source_id, false)
                .await
                .map_err(|e| store(&e))?;
            tx.rollback().await.map_err(|e| store(&unavailable(e)))?;
            let Some(source) = source else {
                return Ok(());
            };
            if !source.is_active() || source.backfill_started_at.is_none() {
                return Ok(());
            }
            let now = self.deps.clock.now();
            if let Some(not_before) = source.backfill_not_before
                && now < not_before
            {
                let wait = not_before.as_jiff().duration_since(now.as_jiff());
                let wait = Duration::try_from(wait).unwrap_or(NIGHT_RECHECK);
                return Err(JobError::Snooze(wait.min(NIGHT_RECHECK)));
            }
            if !source.backfill_replan.is_empty() {
                self.plan(&cx, &source).await?;
                continue;
            }
            let windows = self.next_windows(&source).await.map_err(|e| store(&e))?;
            if windows.is_empty() {
                if self
                    .complete_backfill(&cx, &source)
                    .await
                    .map_err(|e| store(&e))?
                {
                    return Ok(());
                }
                // Another run closed it, or more kinds arrived meanwhile.
                let mut tx = self.begin_w(&cx).await.map_err(|e| store(&e))?;
                let again = Self::source_by_id(&mut tx, source_id, false)
                    .await
                    .map_err(|e| store(&e))?;
                tx.rollback().await.map_err(|e| store(&unavailable(e)))?;
                return match again {
                    Some(s) if s.backfill_started_at.is_some() => {
                        Err(JobError::Snooze(Duration::from_secs(2)))
                    }
                    _ => Ok(()),
                };
            }
            let results = join_all(windows.iter().map(|w| self.page(&cx, &source, w))).await;
            let mut stale = false;
            let mut failed = None;
            for result in results {
                match result {
                    Ok(()) => {}
                    Err(PageError::Write(WriteError::Stale)) => stale = true,
                    Err(e) => failed = failed.or(Some(e)),
                }
            }
            if let Some(failure) = failed {
                return self.page_failure(&cx, &source, failure).await;
            }
            self.record_success(&cx, source_id)
                .await
                .map_err(|e| store(&e))?;
            if stale && started.elapsed() >= self.deps.backfill_budget {
                return Err(JobError::retryable("responses were too old to write"));
            }
            if started.elapsed() >= self.deps.backfill_budget {
                return Err(JobError::Snooze(Duration::from_secs(1)));
            }
        }
    }

    pub(crate) async fn page_failure(
        &self,
        cx: &Ctx,
        source: &SourceFull,
        failure: PageError,
    ) -> Result<(), JobError> {
        match failure {
            PageError::Api(StripeApiError::RateLimited { retry_after }) => {
                Err(JobError::Snooze(retry_after.max(Duration::from_secs(1))))
            }
            PageError::Api(error) => {
                self.record_failure(cx, source.id, &error)
                    .await
                    .map_err(|e| store(&e))?;
                if matches!(
                    error,
                    StripeApiError::InvalidGrant | StripeApiError::Forbidden
                ) {
                    // Paused: the job ends; resuming the source continues the run.
                    return Ok(());
                }
                Err(JobError::retryable(format!("stripe: {error}")))
            }
            PageError::Write(error) => Err(JobError::retryable(format!("raw write: {error}"))),
            PageError::Store(error) => Err(store(&error)),
            PageError::Shape => Err(JobError::permanent(
                "unexpected_object",
                "a Stripe object could not be read",
            )),
        }
    }

    /// The next windows to read, in dependency order of the kinds.
    async fn next_windows(&self, source: &SourceFull) -> Result<Vec<Window>, RevenueError> {
        let cx = self.job_cx();
        let mut tx = self.begin_w(&cx).await?;
        let kinds: Vec<String> = BACKFILL_KINDS.iter().map(|k| (*k).to_owned()).collect();
        let windows: Vec<Window> = sqlx::query_as(
            "SELECT id, object_kind, window_from, window_to, cursor FROM revenue.ingestion_job
             WHERE source_id = $1 AND status IN ('planned', 'running')
             ORDER BY array_position($2::text[], object_kind), window_from
             LIMIT $3",
        )
        .bind(source.id)
        .bind(&kinds)
        .bind(i64::try_from(WINDOWS_IN_FLIGHT).unwrap_or(4))
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(windows)
    }

    /// Whether any object of `kind` was created before `before` (epoch seconds).
    async fn any_before(
        &self,
        cx: &Ctx,
        source: &SourceFull,
        kind: StripeObjectKind,
        before: i64,
    ) -> Result<bool, StripeApiError> {
        let page = self
            .deps
            .stripe
            .list_page(
                cx,
                source.connection(),
                kind,
                StripeListParams {
                    limit: Some(1),
                    created_lt: Some(before),
                    ..StripeListParams::default()
                },
                RateProfile::Backfill,
            )
            .await?;
        Ok(!page.items.is_empty())
    }

    /// The earliest second at which an object of `kind` may have been created, found by bisecting
    /// on whole days; `None` when the account has none.
    async fn earliest(
        &self,
        cx: &Ctx,
        source: &SourceFull,
        kind: StripeObjectKind,
        now: i64,
    ) -> Result<Option<i64>, StripeApiError> {
        let mut hi = now / DAY + 2;
        let mut lo = EARLIEST_POSSIBLE / DAY;
        if !self.any_before(cx, source, kind, hi * DAY).await? {
            return Ok(None);
        }
        // Invariant: nothing exists before `lo` days is not known; `hi` days has an object before.
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.any_before(cx, source, kind, mid * DAY).await? {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        Ok(Some((hi - 1) * DAY))
    }

    /// Plans the windows of the kinds in `backfill_replan`: monthly, from the account's first
    /// object to now.
    async fn plan(&self, cx: &Ctx, source: &SourceFull) -> Result<(), JobError> {
        let now = self.deps.clock.now().as_jiff().as_second();
        let mut first: Option<i64> = source.backfill_since.map(|s| s.as_jiff().as_second());
        // A partial run (an event gap) starts at its `since`; a full one at the account's first
        // object.
        if first.is_none() {
            for kind in [StripeObjectKind::Customer, StripeObjectKind::Product] {
                match self.earliest(cx, source, kind, now).await {
                    Ok(found) => first = [first, found].into_iter().flatten().min(),
                    Err(error) => {
                        return self.page_failure(cx, source, PageError::Api(error)).await;
                    }
                }
            }
        }
        let windows = first.map(|f| month_windows(f, now)).unwrap_or_default();
        let mut tx = self.begin_w(cx).await.map_err(|e| store(&e))?;
        for kind in &source.backfill_replan {
            sqlx::query(
                "DELETE FROM revenue.ingestion_job WHERE source_id = $1 AND object_kind = $2",
            )
            .bind(source.id)
            .bind(kind)
            .execute(&mut *tx)
            .await
            .map_err(|e| store(&unavailable(e)))?;
            for (from, to) in &windows {
                let (Ok(from), Ok(to)) = (
                    jiff::Timestamp::from_second(*from),
                    jiff::Timestamp::from_second(*to),
                ) else {
                    continue;
                };
                sqlx::query(
                    "INSERT INTO revenue.ingestion_job (id, source_id, object_kind, window_from, window_to)
                     VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(Uuid::now_v7())
                .bind(source.id)
                .bind(kind)
                .bind(Timestamp::from_jiff(from))
                .bind(Timestamp::from_jiff(to))
                .execute(&mut *tx)
                .await
                .map_err(|e| store(&unavailable(e)))?;
            }
        }
        sqlx::query(
            "UPDATE revenue.source SET backfill_replan = ARRAY(SELECT k FROM unnest(backfill_replan) AS k WHERE k <> ALL($2::text[]))
             WHERE id = $1",
        )
        .bind(source.id)
        .bind(&source.backfill_replan)
        .execute(&mut *tx)
        .await
        .map_err(|e| store(&unavailable(e)))?;
        tx.commit().await.map_err(|e| store(&unavailable(e)))?;
        Ok(())
    }

    /// Reads, writes and commits one page of one window.
    async fn page(&self, cx: &Ctx, source: &SourceFull, window: &Window) -> Result<(), PageError> {
        let kind = StripeObjectKind::parse(&window.object_kind).ok_or(PageError::Shape)?;
        let mut extra = Vec::new();
        // A price window is read twice, active prices first and then archived ones (`active` is a
        // list filter, so one list cannot return both). The cursor of the second pass is
        // `i:<last id>` (`i:` before its first page); the first pass keeps the plain last id.
        let mut inactive = false;
        let mut after = window.cursor.clone();
        match kind {
            StripeObjectKind::Price => {
                for name in crate::fetch::PRICE_EXPANSIONS {
                    extra.push(("expand[]".to_owned(), format!("data.{name}")));
                }
                if let Some(rest) = window.cursor.as_deref().and_then(|c| c.strip_prefix("i:")) {
                    inactive = true;
                    after = (!rest.is_empty()).then(|| rest.to_owned());
                }
                extra.push(("active".to_owned(), (!inactive).to_string()));
            }
            StripeObjectKind::Subscription => extra.push(("status".to_owned(), "all".to_owned())),
            StripeObjectKind::Charge => {
                extra.push(("expand[]".to_owned(), "data.balance_transaction".to_owned()));
            }
            _ => {}
        }
        let mut attempts = 0;
        loop {
            let page = self
                .deps
                .stripe
                .list_page(
                    cx,
                    source.connection(),
                    kind,
                    StripeListParams {
                        limit: Some(100),
                        starting_after: after.clone(),
                        created_gte: Some(window.window_from.as_jiff().as_second()),
                        created_lt: Some(window.window_to.as_jiff().as_second()),
                        extra: extra.clone(),
                    },
                    RateProfile::Backfill,
                )
                .await?;
            let source_ref = SourceRef {
                id: source.id,
                key: source.warehouse_id.clone(),
            };
            let mut rows: Vec<RawRow> = Vec::new();
            let mut written = 0;
            let mut stale = false;
            for item in &page.items {
                // A tiered price is completed by its own retrieve, which may be slow. What is
                // collected so far is written first, so no batch waits for it past the raw
                // writer's bound, and the completed price carries its own response time.
                let needs_retrieve = kind == StripeObjectKind::Price
                    && !crate::fetch::codes_lacking_tiers(item).is_empty();
                if needs_retrieve && !rows.is_empty() {
                    written += rows.len();
                    if let Err(e) = self
                        .deps
                        .writer()
                        .write(cx, &source_ref, std::mem::take(&mut rows))
                        .await
                    {
                        if matches!(e, WriteError::Stale) {
                            stale = true;
                            break;
                        }
                        return Err(e.into());
                    }
                }
                let completed;
                let item = if needs_retrieve {
                    completed = self.complete_price(cx, source, item).await?;
                    &completed
                } else {
                    item
                };
                let prov = provenance(item, FetchReason::Backfill, "");
                let mut expanded = rows_for(kind, &source.warehouse_id, item, &prov)
                    .map_err(|_| PageError::Shape)?;
                rows.append(&mut expanded.rows);
                let mut more = expanded.more;
                while let Some(next) = more.take() {
                    more = self
                        .continue_list(cx, source, next, &prov, &mut rows)
                        .await?;
                }
                if needs_retrieve {
                    written += rows.len();
                    if let Err(e) = self
                        .deps
                        .writer()
                        .write(cx, &source_ref, std::mem::take(&mut rows))
                        .await
                    {
                        if matches!(e, WriteError::Stale) {
                            stale = true;
                            break;
                        }
                        return Err(e.into());
                    }
                }
            }
            if !stale {
                written += rows.len();
                match self.deps.writer().write(cx, &source_ref, rows).await {
                    Ok(_) => {}
                    Err(WriteError::Stale) => stale = true,
                    Err(e) => return Err(e.into()),
                }
            }
            if stale {
                if attempts < STALE_RETRIES {
                    attempts += 1;
                    continue;
                }
                return Err(WriteError::Stale.into());
            }
            tracing::debug!(rows = written, kind = %window.object_kind, "revenue backfill page written");
            let last = page.items.last().map(|i| i.id.clone());
            let (cursor, done) = match (kind, inactive) {
                (StripeObjectKind::Price, false) if !page.has_more || last.is_none() => {
                    (Some("i:".to_owned()), false)
                }
                (StripeObjectKind::Price, true) => (
                    last.map(|l| format!("i:{l}")),
                    !page.has_more || page.items.is_empty(),
                ),
                _ => (last, !page.has_more || page.items.is_empty()),
            };
            self.commit_page(cx, source, window, page.items.len(), cursor, done)
                .await?;
            return Ok(());
        }
    }

    /// Reads the rest of an embedded list into `rows`; returns the next continuation, if any.
    pub(crate) async fn continue_list(
        &self,
        cx: &Ctx,
        source: &SourceFull,
        more: More,
        prov: &crate::raw::Provenance,
        rows: &mut Vec<RawRow>,
    ) -> Result<Option<More>, PageError> {
        match more {
            More::InvoiceLines {
                invoice_id,
                customer_id,
                after,
                next_order,
            } => {
                let page = self
                    .deps
                    .stripe
                    .invoice_lines_page(cx, source.connection(), &invoice_id, Some(&after))
                    .await?;
                let texts: Vec<&str> = page
                    .items
                    .iter()
                    .map(|i| std::str::from_utf8(&i.bytes))
                    .collect::<Result<_, _>>()
                    .map_err(|_| PageError::Shape)?;
                let (mut added, last) = invoice_line_rows(
                    &source.warehouse_id,
                    &invoice_id,
                    &customer_id,
                    next_order,
                    &texts,
                    prov,
                )
                .map_err(|_| PageError::Shape)?;
                let count = u32::try_from(added.len()).unwrap_or(u32::MAX);
                rows.append(&mut added);
                Ok(match (page.has_more, last) {
                    (true, Some(after)) => Some(More::InvoiceLines {
                        invoice_id,
                        customer_id,
                        after,
                        next_order: next_order + count,
                    }),
                    _ => None,
                })
            }
            More::SubscriptionItems {
                subscription_id,
                after,
            } => {
                let page = self
                    .deps
                    .stripe
                    .subscription_items_page(
                        cx,
                        source.connection(),
                        &subscription_id,
                        Some(&after),
                    )
                    .await?;
                let texts: Vec<&str> = page
                    .items
                    .iter()
                    .map(|i| std::str::from_utf8(&i.bytes))
                    .collect::<Result<_, _>>()
                    .map_err(|_| PageError::Shape)?;
                let (mut added, last) = subscription_item_rows(&source.warehouse_id, &texts, prov)
                    .map_err(|_| PageError::Shape)?;
                rows.append(&mut added);
                Ok(match (page.has_more, last) {
                    (true, Some(after)) => Some(More::SubscriptionItems {
                        subscription_id,
                        after,
                    }),
                    _ => None,
                })
            }
        }
    }

    /// Saves the cursor of a window after its page was written.
    async fn commit_page(
        &self,
        cx: &Ctx,
        source: &SourceFull,
        window: &Window,
        objects: usize,
        cursor: Option<String>,
        done: bool,
    ) -> Result<(), PageError> {
        let now = self.deps.clock.now();
        let mut tx = self.begin_w(cx).await?;
        sqlx::query(
            "UPDATE revenue.ingestion_job SET cursor = COALESCE($2, cursor), objects = objects + $3,
                status = CASE WHEN $4 THEN 'done' ELSE 'running' END,
                started_at = COALESCE(started_at, $5), finished_at = CASE WHEN $4 THEN $5 END
             WHERE id = $1 AND source_id = $6",
        )
        .bind(window.id)
        .bind(cursor)
        .bind(i64::try_from(objects).unwrap_or(0))
        .bind(done)
        .bind(now)
        .bind(source.id)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(date: &str) -> i64 {
        format!("{date}T00:00:00Z")
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second()
    }

    #[test]
    fn months_run_from_the_first_month_to_the_month_after_now() {
        let windows = month_windows(at("2026-08-17"), at("2026-10-28"));
        assert_eq!(
            windows,
            [
                (at("2026-08-01"), at("2026-09-01")),
                (at("2026-09-01"), at("2026-10-01")),
                (at("2026-10-01"), at("2026-11-01")),
            ]
        );
    }

    #[test]
    fn a_single_month_is_one_window() {
        let windows = month_windows(at("2026-10-02"), at("2026-10-28"));
        assert_eq!(windows, [(at("2026-10-01"), at("2026-11-01"))]);
    }

    #[test]
    fn a_window_that_ends_exactly_at_now_is_followed_by_the_next_month() {
        let windows = month_windows(at("2026-09-10"), at("2026-10-01"));
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[1], (at("2026-10-01"), at("2026-11-01")));
    }
}
