//! The Revenue service: status and the published build's watermark (group A). Later groups add
//! the reads of D17 and the admin operations over the same `Service`.

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_events::Events;
use wrapt_integrations_api::{IntegrationsService, StripeApi};
use wrapt_jobs::LateJobs;
use wrapt_revenue_api::{
    BuildFailure, BuildKind, BuildStatus, BuildSummary, ImportPart, ImportProgress, RevenueBuilds,
    RevenueError, RevenueService, RevenueStatus, SourceState, SourceSummary,
};
use wrapt_settings::Settings;

use crate::SCHEMA;
use crate::access::{Need, authorize};
use crate::archive::{ArchiveHooks, KeyWrapper, RawArchive};
use crate::builds::BuildStarter;
use crate::directory::CompanyDirectory;
use crate::raw::{NoHooks, RawWriter, WriteHooks};
use crate::runner::DbtRunner;
use crate::settings::ENABLED;

/// The platform handles the Revenue service needs; no composition-root dependency.
#[derive(Clone)]
pub struct RevenueDeps {
    /// The application pool.
    pub db: Db,
    /// The runtime settings (`revenue.enabled` and the rest).
    pub settings: Settings,
    /// The clock every time comes from.
    pub clock: Arc<dyn Clock>,
    /// Starts, watches and collects dbt (`[revenue.dbt] runner`); [`NoRunner`](crate::NoRunner)
    /// when none is configured (D12).
    pub runner: Arc<dyn DbtRunner>,
    /// Starts the `revenue.build` workflow of a queued build (D11, D12).
    pub starter: Arc<dyn BuildStarter>,
    /// The events handle: the module's events are written to its outbox in the module's own
    /// transactions.
    pub events: Events,
    /// The jobs registry, bound after composition; enqueues go through it.
    pub jobs: LateJobs,
    /// Reads of Stripe through the connections' keys (D4).
    pub stripe: Arc<dyn StripeApi>,
    /// The integrations service: the connection behind a source (its config, its status).
    pub integrations: Arc<dyn IntegrationsService>,
    /// The analytics store, when `[clickhouse]` is configured. Its database map names
    /// `revenue_raw`.
    pub clickhouse: Option<ClickHouse>,
    /// The hook points of the raw writer: the tombstone check and the archive outbox
    /// ([`ArchiveHooks`](crate::ArchiveHooks)).
    pub write_hooks: Arc<dyn WriteHooks>,
    /// The object store of the raw archive (D8).
    pub archive: Arc<dyn RawArchive>,
    /// Wraps the per-customer data keys of the archive (D8).
    pub keys: Arc<dyn KeyWrapper>,
    /// The CRM as the mapping job sees it: the resolver, companies by key, a name search (D16).
    pub crm: Arc<dyn CompanyDirectory>,
    /// The platform graph: the CRM merge consumer resolves the surviving company through it (H4).
    pub graph: wrapt_graph::Graph,
    /// How long one backfill invocation works before it snoozes (D6: about 25 seconds).
    pub backfill_budget: std::time::Duration,
    /// The project registry's directory (ADR-0112): creates resolve their project and responses
    /// name it. `None` stores every source with no project (the previous behaviour).
    pub projects: Option<Arc<dyn wrapt_projects_api::ProjectDirectory>>,
    /// The reverse lookup of resource bindings (ADR-0112 "Integrations per project"): which
    /// project binds a Stripe account. `None`: no routing, deliveries are handled as before.
    pub router: Option<Arc<dyn wrapt_projects_api::ResourceRouter>>,
    /// The Directory's reads: whether a merge is already undone (the merge path skips one that
    /// is). `None` skips the check (tests and tools that apply no merge).
    pub directory_reads: Option<Arc<dyn wrapt_directory_api::DirectoryReads>>,
    /// Revenue's write handle of the Directory: the Stripe customers of an organization
    /// (ADR-0126 section 7). `None` asserts nothing (tests of the module alone).
    pub directory: Option<Arc<dyn wrapt_directory_api::DirectoryWrites>>,
}

impl RevenueDeps {
    /// The raw writer over these handles.
    #[must_use]
    pub fn writer(&self) -> RawWriter {
        RawWriter::new(
            self.db.clone(),
            self.clickhouse.clone(),
            self.clock.clone(),
            self.write_hooks.clone(),
        )
        .with_events(self.events.clone())
    }

    /// The backfill budget of D6.
    pub const BACKFILL_BUDGET: std::time::Duration = std::time::Duration::from_secs(25);

    /// A hook set that does nothing: no archive, no tombstone check.
    #[must_use]
    pub fn no_hooks() -> Arc<dyn WriteHooks> {
        Arc::new(NoHooks)
    }

    /// The hooks of D8 and D9 over the key wrapper.
    #[must_use]
    pub fn archive_hooks(keys: Arc<dyn KeyWrapper>, clock: Arc<dyn Clock>) -> Arc<dyn WriteHooks> {
        Arc::new(ArchiveHooks::new(keys, clock))
    }
}

/// The Revenue service.
#[derive(Clone)]
pub struct Service {
    pub(crate) deps: RevenueDeps,
    /// The current build database, resolved at most every ten seconds (D17).
    pub(crate) current: crate::read::CurrentCache,
}

/// The service over the platform handles.
#[must_use]
pub fn service(deps: RevenueDeps) -> Service {
    Service {
        deps,
        current: crate::read::CurrentCache::default(),
    }
}

pub(crate) fn unavailable(error: impl std::fmt::Display) -> RevenueError {
    tracing::error!(error = %error, "revenue store error");
    RevenueError::Unavailable
}

impl Service {
    /// The gate first (a disabled module answers 503 to everyone), then authorization.
    pub(crate) fn check(&self, cx: &Ctx, need: Need) -> Result<(), RevenueError> {
        if !self.deps.settings.is_on(&ENABLED, cx.principal()) {
            return Err(RevenueError::Disabled);
        }
        authorize(cx.principal(), need)
    }

    /// Whether the module is on (the job gate): a job of an off module does nothing.
    pub(crate) fn enabled(&self, cx: &Ctx) -> bool {
        self.deps.settings.is_on(&ENABLED, cx.principal())
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, RevenueError> {
        Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)
    }

    /// [`begin`](Self::begin) for a write path that jobs, consumers and the webhook run: reads the
    /// purge fence `FOR SHARE` first and answers [`RevenueError::Disabled`] while it is set, so a
    /// plugin purge never races a writer (PL7 Revenue, `fence.rs`).
    pub(crate) async fn begin_w(&self, cx: &Ctx) -> Result<Tx, RevenueError> {
        let mut tx = self.begin(cx).await?;
        crate::fence::ensure_open(&mut tx).await?;
        Ok(tx)
    }
}

/// A source summary query over the columns of [`SourceRow`] (a macro, so the SQL stays a literal).
macro_rules! source_summary {
    ($tail:literal) => {
        concat!(
            "SELECT id, key, label, stripe_account_id, currency, status, pause_reason, consecutive_failures,
             last_webhook_at, last_event_at, last_pull_at, last_backfill_at, project_id FROM revenue.source ",
            $tail
        )
    };
}
pub(crate) use source_summary;

#[derive(FromRow)]
pub(crate) struct SourceRow {
    id: Uuid,
    key: String,
    label: String,
    stripe_account_id: String,
    currency: String,
    status: String,
    pause_reason: Option<String>,
    consecutive_failures: i64,
    last_webhook_at: Option<Timestamp>,
    last_event_at: Option<Timestamp>,
    last_pull_at: Option<Timestamp>,
    last_backfill_at: Option<Timestamp>,
    pub(crate) project_id: Option<Uuid>,
}

impl SourceRow {
    pub(crate) fn into_summary(self) -> Result<SourceSummary, RevenueError> {
        Ok(SourceSummary {
            id: self.id,
            key: self.key,
            project: None,
            project_id: self.project_id,
            label: self.label,
            stripe_account_id: self.stripe_account_id,
            currency: self.currency,
            status: SourceState::parse(&self.status).ok_or_else(|| unavailable("source status"))?,
            pause_reason: self.pause_reason,
            consecutive_failures: i32::try_from(self.consecutive_failures).unwrap_or(i32::MAX),
            last_webhook_at: self.last_webhook_at,
            last_event_at: self.last_event_at,
            last_pull_at: self.last_pull_at,
            last_backfill_at: self.last_backfill_at,
        })
    }
}

/// A build from a row of [`build_query!`](build_query).
pub(crate) fn build_of(row: &sqlx::postgres::PgRow) -> Result<BuildSummary, RevenueError> {
    BuildRow::from_row(row).map_err(unavailable)?.into_summary()
}

#[derive(FromRow)]
struct BuildRow {
    id: Uuid,
    number: i64,
    kind: String,
    status: String,
    is_current: bool,
    data_through: Option<Timestamp>,
    tests_passed: Option<i64>,
    tests_failed: Option<i64>,
    error_code: Option<String>,
    started_at: Option<Timestamp>,
    finished_at: Option<Timestamp>,
}

impl BuildRow {
    fn into_summary(self) -> Result<BuildSummary, RevenueError> {
        Ok(BuildSummary {
            id: self.id,
            number: self.number,
            kind: BuildKind::parse(&self.kind).ok_or_else(|| unavailable("build kind"))?,
            status: BuildStatus::parse(&self.status).ok_or_else(|| unavailable("build status"))?,
            is_current: self.is_current,
            data_through: self.data_through,
            tests_passed: self
                .tests_passed
                .map(|n| i32::try_from(n).unwrap_or(i32::MAX)),
            tests_failed: self
                .tests_failed
                .map(|n| i32::try_from(n).unwrap_or(i32::MAX)),
            error_code: self.error_code,
            started_at: self.started_at,
            finished_at: self.finished_at,
        })
    }
}

/// A build query over the columns of [`BuildRow`] (a macro, so the SQL stays a literal).
macro_rules! build_query {
    ($where:literal) => {
        concat!(
            "SELECT id, number, kind, status, is_current, data_through, tests_passed, tests_failed, \
             error_code, started_at, finished_at FROM revenue.build WHERE ",
            $where
        )
    };
}

pub(crate) use build_query;

/// The object kinds shown as "customers and subscriptions"; every other one is about payments.
const CUSTOMER_KINDS: [&str; 4] = ["customer", "product", "price", "subscription"];

/// The imports under way, from the windows of `revenue.ingestion_job`. The windows of an import
/// not planned yet belong to an earlier run, so they are not counted.
async fn running_imports(
    tx: &mut wrapt_db::Tx,
    now: Timestamp,
) -> Result<Vec<ImportProgress>, RevenueError> {
    #[derive(FromRow)]
    struct Row {
        id: Uuid,
        first: bool,
        not_before: Option<Timestamp>,
        planned: bool,
        customers: Vec<i64>,
        payments: Vec<i64>,
    }
    let kinds: Vec<String> = CUSTOMER_KINDS.iter().map(|k| (*k).to_owned()).collect();
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT s.id, s.last_backfill_at IS NULL AS first, s.backfill_not_before AS not_before,
                s.backfill_replan = '{}' AS planned,
                ARRAY[COALESCE(sum(j.objects) FILTER (WHERE j.object_kind = ANY($1)), 0)::bigint,
                      count(j.id) FILTER (WHERE j.object_kind = ANY($1) AND j.status = 'done'),
                      count(j.id) FILTER (WHERE j.object_kind = ANY($1))] AS customers,
                ARRAY[COALESCE(sum(j.objects) FILTER (WHERE j.object_kind <> ALL($1)), 0)::bigint,
                      count(j.id) FILTER (WHERE j.object_kind <> ALL($1) AND j.status = 'done'),
                      count(j.id) FILTER (WHERE j.object_kind <> ALL($1))] AS payments
         FROM revenue.source s
         LEFT JOIN revenue.ingestion_job j ON j.source_id = s.id AND s.backfill_replan = '{}'
         WHERE s.backfill_started_at IS NOT NULL
         GROUP BY s.id",
    )
    .bind(&kinds)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let part = |counts: &[i64]| match counts {
        [read, months_done, months] => ImportPart {
            read: *read,
            months_done: *months_done,
            months: *months,
        },
        _ => ImportPart::default(),
    };
    Ok(rows
        .into_iter()
        .map(|r| ImportProgress {
            source_id: r.id,
            first: r.first,
            starts_at: r.not_before.filter(|at| *at > now),
            planned: r.planned,
            customers: part(&r.customers),
            payments: part(&r.payments),
        })
        .collect())
}

#[async_trait]
impl RevenueService for Service {
    async fn status(&self, cx: &Ctx, project: Option<&str>) -> Result<RevenueStatus, RevenueError> {
        self.check(cx, Need::Read)?;
        let term = self.list_term(cx, project).await?;
        let mut tx = self.begin(cx).await?;
        let sources: Vec<SourceRow> = sqlx::query_as(source_summary!("ORDER BY key"))
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        let current: Option<BuildRow> = sqlx::query_as(build_query!("is_current"))
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
        let in_flight: Option<BuildRow> = sqlx::query_as(build_query!(
            "status IN ('queued', 'running', 'testing', 'publishing')"
        ))
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        // Since when the checks fail (REV-FR-08): the first failure after the last published
        // build. `None` while the latest finished build is the published one.
        let failing_since: Option<Timestamp> = sqlx::query_scalar(
            "SELECT min(COALESCE(f.finished_at, f.created_at))
             FROM revenue.build f
             WHERE f.status = 'failed'
               AND f.created_at > COALESCE((SELECT max(p.created_at) FROM revenue.build p WHERE p.status = 'published'), '-infinity'::timestamptz)",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let last_failure = if failing_since.is_some() {
            sqlx::query_as::<_, (i64, String, Option<String>, Option<Timestamp>)>(
                "SELECT f.number, f.error_code, f.error_summary, f.finished_at
                 FROM revenue.build f
                 WHERE f.status = 'failed' AND f.error_code IS NOT NULL
                   AND f.created_at > COALESCE((SELECT max(p.created_at) FROM revenue.build p WHERE p.status = 'published'), '-infinity'::timestamptz)
                 ORDER BY f.number DESC LIMIT 1",
            )
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?
            .map(|(number, error_code, error_summary, failed_at)| BuildFailure {
                number,
                error_code,
                error_summary,
                failed_at,
            })
        } else {
            None
        };
        let imports = running_imports(&mut tx, self.deps.clock.now()).await?;
        tx.rollback().await.map_err(unavailable)?;
        let current = current.map(BuildRow::into_summary).transpose()?;
        // ADR-0112: the sources of the projects the caller reaches (all, while isolation is off).
        let mut sources = sources
            .into_iter()
            .filter(|s| term.allows(s.project_id))
            .map(SourceRow::into_summary)
            .collect::<Result<Vec<_>, _>>()?;
        self.attach_projects(cx, &mut sources).await?;
        let imports = sources
            .iter()
            .filter_map(|s| imports.iter().find(|i| i.source_id == s.id).cloned())
            .collect();
        Ok(RevenueStatus {
            sources,
            imports,
            data_through: current.as_ref().and_then(|b| b.data_through),
            current_build: current,
            in_flight_build: in_flight.map(BuildRow::into_summary).transpose()?,
            checks_failing_since: failing_since,
            last_failure,
            runner_configured: self.deps.runner.configured(),
        })
    }
}

#[async_trait]
impl RevenueBuilds for Service {
    async fn data_through(&self, cx: &Ctx) -> Result<Option<Timestamp>, RevenueError> {
        self.check(cx, Need::Read)?;
        let mut tx = self.begin(cx).await?;
        let through: Option<Timestamp> =
            sqlx::query_scalar("SELECT data_through FROM revenue.build WHERE is_current")
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?
                .flatten();
        tx.rollback().await.map_err(unavailable)?;
        Ok(through)
    }
}
