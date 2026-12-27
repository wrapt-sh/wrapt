//! The nightly drift sweep (plan DT7c D7, ADR-0074 section 6): webhooks and the gap-fill read
//! can both miss a change, so every night each active source re-reads its subscriptions in
//! non-terminal states and its invoices of the last 45 days, compares the payload with the newest
//! raw row (`cityHash64`), writes only what differs (`_fetch_reason = drift`) and counts. Drift
//! above `revenue.drift_alert_bp` of the swept objects raises `revenue.sync.failed` of kind
//! `drift`. Balance transactions have no events: the last three days are listed every night and
//! the ones not yet stored are written (they are not counted as drift).
//!
//! `revenue.drift_sweep` without a source fans out one job per active source; with one it sweeps
//! it. A sweep is idempotent (it writes the current state), so a snooze or a retry starts over.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_integrations_api::StripeRaw;
use wrapt_integrations_api::stripe::{RateProfile, StripeListParams, StripeObjectKind};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};
use wrapt_revenue_api::SyncFailedV1;

use crate::RevenueDeps;
use crate::backfill::PageError;
use crate::events::emit;
use crate::raw::objects::{provenance, rows_for, table_of};
use crate::raw::writer::SourceRef;
use crate::raw::{FetchReason, RawRow};
use crate::service::{Service, unavailable};
use crate::settings::DRIFT_ALERT_BP;
use crate::sources::SourceFull;

/// The job kind.
pub const DRIFT_SWEEP: &str = "revenue.drift_sweep";
/// Invoices created within this many days are swept.
const INVOICE_DAYS: i64 = 45;
/// Balance transactions created within this many days are listed.
const BALANCE_TRANSACTION_DAYS: i64 = 3;
const DAY: i64 = 86_400;
const GATE_RECHECK: Duration = Duration::from_secs(10 * 60);

/// The arguments of `revenue.drift_sweep`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SweepArgs {
    /// The source to sweep; absent on the schedule's job, which fans out.
    #[serde(default)]
    pub source_id: Option<Uuid>,
}

/// The nightly schedule (01:30 UTC), one job that fans out per active source.
#[must_use]
pub fn drift_sweep_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DRIFT_SWEEP,
        cron: "30 1 * * *",
        timezone: "UTC",
        kind: DRIFT_SWEEP,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// The job spec and handler of `revenue.drift_sweep`.
#[must_use]
pub fn drift_job(deps: RevenueDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DRIFT_SWEEP,
            queue: "sync",
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Sweep {
            service: crate::service(deps),
        }),
    )
}

struct Sweep {
    service: Service,
}

impl JobHandler for Sweep {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: SweepArgs = job.args()?;
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.service.run_drift(args) => result,
            }
        })
    }
}

fn store(e: &wrapt_revenue_api::RevenueError) -> JobError {
    // The purge fence is set (PL7 Revenue): the job ends, it does not retry.
    if matches!(e, wrapt_revenue_api::RevenueError::Disabled) {
        return JobError::Cancelled;
    }
    JobError::retryable(format!("the revenue store is unavailable ({})", e.reason()))
}

/// Subscriptions that ended are not swept.
fn terminal(raw: &StripeRaw) -> bool {
    #[derive(Deserialize)]
    struct Status {
        #[serde(default)]
        status: String,
    }
    serde_json::from_slice::<Status>(&raw.bytes)
        .is_ok_and(|s| matches!(s.status.as_str(), "canceled" | "incomplete_expired"))
}

impl Service {
    fn drift_cx(&self) -> Ctx {
        Ctx::system("revenue.drift", self.deps.clock.clone())
    }

    pub(crate) async fn run_drift(&self, args: SweepArgs) -> Result<(), JobError> {
        let cx = self.drift_cx();
        if !self.enabled(&cx) {
            return Err(JobError::Snooze(GATE_RECHECK));
        }
        match args.source_id {
            None => self.fan_out_drift(&cx).await,
            Some(id) => {
                let mut tx = self.begin_w(&cx).await.map_err(|e| store(&e))?;
                let source = Self::source_by_id(&mut tx, id, false)
                    .await
                    .map_err(|e| store(&e))?;
                tx.rollback().await.map_err(|e| store(&unavailable(e)))?;
                match source.filter(SourceFull::is_active) {
                    Some(source) => self.sweep_source(&cx, &source).await,
                    None => Ok(()),
                }
            }
        }
    }

    async fn fan_out_drift(&self, cx: &Ctx) -> Result<(), JobError> {
        let jobs = self
            .deps
            .jobs
            .get()
            .ok_or_else(|| JobError::retryable("the jobs registry is not bound yet"))?;
        let mut tx = self.begin_w(cx).await.map_err(|e| store(&e))?;
        let sources: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, warehouse_id FROM revenue.source WHERE status = 'active' ORDER BY warehouse_id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| store(&unavailable(e)))?;
        for (id, warehouse_id) in sources {
            jobs.enqueue(
                &mut tx,
                JobDraft::new(
                    DRIFT_SWEEP,
                    &SweepArgs {
                        source_id: Some(id),
                    },
                )
                .unique_key(&format!("drift:{warehouse_id}")),
            )
            .await
            .map_err(|e| store(&unavailable(e)))?;
        }
        tx.commit().await.map_err(|e| store(&unavailable(e)))
    }

    async fn sweep_source(&self, cx: &Ctx, source: &SourceFull) -> Result<(), JobError> {
        let now = self.deps.clock.now().as_jiff().as_second();
        let mut swept = 0_i64;
        let mut drifted = 0_i64;
        let phases = [
            (StripeObjectKind::Subscription, None, true),
            (
                StripeObjectKind::Invoice,
                Some(now - INVOICE_DAYS * DAY),
                true,
            ),
            (
                StripeObjectKind::BalanceTransaction,
                Some(now - BALANCE_TRANSACTION_DAYS * DAY),
                false,
            ),
        ];
        for (kind, since, counted) in phases {
            match self.sweep_kind(cx, source, kind, since, counted).await {
                Ok((seen, different)) => {
                    swept += seen;
                    drifted += different;
                }
                Err(failure) => return self.page_failure(cx, source, failure).await,
            }
        }
        self.record_success(cx, source.id)
            .await
            .map_err(|e| store(&e))?;
        let threshold = i64::from(self.deps.settings.get(&DRIFT_ALERT_BP));
        if swept > 0 && drifted * 10_000 > threshold * swept {
            let mut tx = self.begin_w(cx).await.map_err(|e| store(&e))?;
            #[allow(clippy::cast_precision_loss)]
            let ratio = drifted as f64 / swept as f64;
            emit(
                &self.deps.events,
                &mut tx,
                "revenue.sync.failed",
                "source",
                &source.warehouse_id,
                source.id,
                &SyncFailedV1 {
                    source_id: source.id,
                    key: source.key.clone(),
                    kind: "drift".to_owned(),
                    consecutive_failures: 0,
                    drift_ratio: Some(ratio),
                    since: self.deps.clock.now(),
                },
            )
            .await
            .map_err(|e| store(&e))?;
            tx.commit().await.map_err(|e| store(&unavailable(e)))?;
        }
        tracing::info!(source = %source.key, swept, drifted, "revenue drift sweep done");
        Ok(())
    }

    /// Lists one kind page by page, writes what differs from the newest raw row. Returns how
    /// many objects were swept and how many of them differed (both 0 when not `counted`).
    async fn sweep_kind(
        &self,
        cx: &Ctx,
        source: &SourceFull,
        kind: StripeObjectKind,
        created_gte: Option<i64>,
        counted: bool,
    ) -> Result<(i64, i64), PageError> {
        let table = table_of(kind).ok_or(PageError::Shape)?;
        let source_ref = SourceRef {
            id: source.id,
            key: source.warehouse_id.clone(),
        };
        let mut after: Option<String> = None;
        let (mut swept, mut drifted) = (0_i64, 0_i64);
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
                        created_gte,
                        ..StripeListParams::default()
                    },
                    RateProfile::Steady,
                )
                .await?;
            let mut rows: Vec<RawRow> = Vec::new();
            for item in &page.items {
                if kind == StripeObjectKind::Subscription && terminal(item) {
                    continue;
                }
                let text = std::str::from_utf8(&item.bytes).map_err(|_| PageError::Shape)?;
                let same = self
                    .deps
                    .writer()
                    .matches_latest(table, &source.warehouse_id, &item.id, text)
                    .await?;
                if counted {
                    swept += 1;
                }
                if same == Some(true) {
                    continue;
                }
                if counted {
                    drifted += 1;
                }
                let prov = provenance(item, FetchReason::Drift, "");
                let mut expanded = rows_for(kind, &source.warehouse_id, item, &prov)
                    .map_err(|_| PageError::Shape)?;
                rows.append(&mut expanded.rows);
                let mut more = expanded.more;
                while let Some(next) = more.take() {
                    more = self
                        .continue_list(cx, source, next, &prov, &mut rows)
                        .await?;
                }
            }
            self.deps.writer().write(cx, &source_ref, rows).await?;
            match (page.has_more, page.items.last()) {
                (true, Some(last)) => after = Some(last.id.clone()),
                _ => break,
            }
        }
        Ok((swept, drifted))
    }
}
