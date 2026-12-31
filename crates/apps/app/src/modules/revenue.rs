//! The root-owned Revenue adapter (module author guide section 1, DT7c D1, D2).
//!
//! Group A registers the schema, events, settings, the privacy entry and the routes. The seams the
//! composition root fills: `StripeApi` (group C), `RawArchive` over the files store and the local
//! `KeyWrapper` (group D, below), `DbtRunner` and the `BuildStarter` (group F: the `revenue.build` workflow).

pub(crate) mod directory;
pub(crate) mod directory_backed;
pub mod docker;
pub mod service;

use std::sync::{Arc, LazyLock, OnceLock};

use async_trait::async_trait;
use wrapt_analytics_api::AnalyticsError;
use wrapt_core::{Ctx, Timestamp};
use wrapt_files::{ObjectStore, StoreError};
use wrapt_integrations_api::IntegrationsError;
use wrapt_revenue_api::{RevenueBuilds, RevenueError};

use wrapt_clickhouse::migrate::{Migration, SchemaSpec};
use wrapt_revenue::{
    ArchiveError, DbtRunner, KeyWrapper, LateGate, LateRevenue, LocalKeyWrapper, NoKeyWrapper,
    NoRunner, RawArchive, RevenueDeps, RevenuePrivacy, WorkflowStarter,
};
use wrapt_revenue_clickhouse::SCHEMA;

use crate::{AppBuilder, Platform};

/// `wrapt_revenue_clickhouse::SCHEMA` as the runner's [`SchemaSpec`] (the same mapping as the
/// analytics adapter: the module library is plain data without dependencies).
static MIGRATIONS: LazyLock<Vec<Migration>> = LazyLock::new(|| {
    SCHEMA
        .migrations
        .iter()
        .map(|m| Migration {
            version: m.version,
            name: m.name,
            sql: m.sql,
        })
        .collect()
});

/// The revenue ClickHouse schema as a runner spec.
pub(crate) fn schema_spec() -> SchemaSpec {
    SchemaSpec {
        owner: SCHEMA.owner,
        databases: SCHEMA.databases,
        ledger_database: SCHEMA.ledger_database,
        migrations: MIGRATIONS.as_slice(),
    }
}

/// Days after which the development bucket expires objects: the default of
/// `revenue.archive_retention_years` (10). Production sets the bucket's lifecycle at GO1.
const ARCHIVE_EXPIRY_DAYS: u32 = 3650;

/// The [`RawArchive`] over the files store: the bucket `<files prefix>-revenue-raw` (the naming
/// of `<prefix>-analytics-raw`, ADR-0014). With `[files] create_buckets` in development the bucket
/// is created on first use with a lifecycle rule of ten years; elsewhere it must exist.
pub struct StoreRawArchive {
    store: Arc<dyn ObjectStore>,
    bucket: String,
    create: bool,
    ready: tokio::sync::OnceCell<()>,
}

impl std::fmt::Debug for StoreRawArchive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreRawArchive")
            .field("bucket", &self.bucket)
            .finish_non_exhaustive()
    }
}

fn archive_error(error: StoreError) -> ArchiveError {
    match error {
        StoreError::NotFound => ArchiveError::NotFound,
        other => ArchiveError::Unavailable(other.to_string()),
    }
}

impl StoreRawArchive {
    /// An archive in `bucket` of `store`; with `create` the bucket is made on first use with a
    /// ten-year lifecycle rule.
    #[must_use]
    pub fn new(store: Arc<dyn ObjectStore>, bucket: impl Into<String>, create: bool) -> Self {
        Self {
            store,
            bucket: bucket.into(),
            create,
            ready: tokio::sync::OnceCell::new(),
        }
    }

    async fn ensure(&self) -> Result<(), ArchiveError> {
        if !self.create {
            return Ok(());
        }
        self.ready
            .get_or_try_init(|| async {
                self.store
                    .ensure_expiring_bucket(&self.bucket, ARCHIVE_EXPIRY_DAYS)
                    .await
                    .map_err(archive_error)
            })
            .await
            .map(|_| ())
    }
}

#[async_trait]
impl RawArchive for StoreRawArchive {
    async fn put(&self, key: &str, bytes: Vec<u8>) -> Result<(), ArchiveError> {
        self.ensure().await?;
        self.store
            .put_object(&self.bucket, key, "application/zstd", bytes)
            .await
            .map_err(archive_error)
    }

    async fn get(&self, key: &str) -> Result<Vec<u8>, ArchiveError> {
        let head = self
            .store
            .head(&self.bucket, key)
            .await
            .map_err(archive_error)?
            .ok_or(ArchiveError::NotFound)?;
        self.store
            .read_range(&self.bucket, key, 0..head.size)
            .await
            .map_err(archive_error)
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, ArchiveError> {
        self.store
            .list_keys(&self.bucket, prefix)
            .await
            .map_err(archive_error)
    }

    async fn delete(&self, key: &str) -> Result<(), ArchiveError> {
        self.store
            .delete_all_versions(&self.bucket, key)
            .await
            .map(|_| ())
            .map_err(archive_error)
    }
}

/// The archive over the files store of this process.
fn raw_archive(p: &Platform) -> Arc<dyn RawArchive> {
    let bucket = crate::relocation::storage::bucket_name(
        &p.files.config.bucket_prefix,
        crate::relocation::storage::suffix::REVENUE_RAW,
    );
    // Registered whatever the provisioning says: the move's inventory (OV4f D4).
    p.files.inventory.register(&bucket);
    Arc::new(StoreRawArchive::new(
        p.files.store.clone(),
        bucket,
        p.files
            .config
            .provisions_buckets(crate::config::provisions_buckets_in(&p.env_name)),
    ))
}

/// The key wrapper of `[revenue.archive] master_key`; without a valid key every wrap fails, so a
/// write that needs a data key is refused instead of archiving plaintext.
fn key_wrapper(p: &Platform) -> Arc<dyn KeyWrapper> {
    static WARNED: OnceLock<()> = OnceLock::new();
    let wrapper = p
        .revenue
        .archive
        .master_key
        .as_ref()
        .and_then(|key| LocalKeyWrapper::from_base64(key.expose()));
    match wrapper {
        Some(wrapper) => Arc::new(wrapper),
        None => {
            WARNED.get_or_init(|| {
                tracing::warn!(
                    "[revenue.archive] master_key is missing or is not the base64 of 32 bytes; \
                     revenue writes that carry personal data are refused"
                );
            });
            Arc::new(NoKeyWrapper)
        }
    }
}

/// The dbt runner of `[revenue.dbt]`: the configured one when it has everything it needs, otherwise
/// none (a build then fails at once with `runner_unavailable`, and the status says builds are not
/// configured).
pub(crate) fn dbt_runner(p: &Platform) -> Arc<dyn DbtRunner> {
    use crate::config::DbtRunnerKind::{Docker, None, Service};
    static WARNED: OnceLock<()> = OnceLock::new();
    let config = &p.revenue.dbt;
    let runner: Result<Arc<dyn DbtRunner>, &str> = match config.runner {
        None => Ok(Arc::new(NoRunner)),
        Docker => docker::DockerSettings::from_config(config)
            .map(|settings| Arc::new(docker::DockerRunner::new(settings)) as _),
        Service => service::ServiceRunner::from_config(config).map(|runner| Arc::new(runner) as _),
    };
    runner.unwrap_or_else(|missing| {
        WARNED.get_or_init(|| {
            tracing::warn!(
                "[revenue.dbt] the configured runner needs `{missing}`; revenue builds are not configured"
            );
        });
        Arc::new(NoRunner)
    })
}

pub(super) fn deps(p: &Platform) -> RevenueDeps {
    let keys = key_wrapper(p);
    RevenueDeps {
        db: p.db.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        runner: dbt_runner(p),
        // The tick starts the `revenue.build` workflow inside its own transaction (D11, D12).
        starter: Arc::new(WorkflowStarter::new(p.late_jobs.clone())),
        events: p.events.clone(),
        jobs: p.late_jobs.clone(),
        stripe: p.stripe_api(),
        integrations: Arc::new(p.integrations.clone()),
        clickhouse: p.clickhouse.clone(),
        write_hooks: RevenueDeps::archive_hooks(keys.clone(), p.clock.clone()),
        archive: raw_archive(p),
        keys,
        crm: Arc::new(directory_backed::SwitchingCompanies::new(p)),
        graph: p.graph.clone(),
        backfill_budget: RevenueDeps::BACKFILL_BUDGET,
        // ADR-0112 (PJ7): creates resolve their project, Stripe deliveries are routed by the
        // account's binding.
        projects: Some(Arc::new(p.projects.clone())),
        router: Some(Arc::new(p.projects.clone())),
        // Whether a merge is already undone: the merge path skips one that is (DR5c part 2).
        directory_reads: Some(Arc::new(wrapt_directory::DirectoryReader::new(
            p.db.clone(),
        ))),
        directory: Some(super::directory::writes_of(p, wrapt_revenue_api::MODULE)),
    }
}

/// The Revenue handles over the platform (the job and adoption tests call the module's functions
/// with them).
#[doc(hidden)]
#[must_use]
pub fn revenue_deps(p: &Platform) -> RevenueDeps {
    deps(p)
}

/// The reconciler that applies the moves of the organization merges the Directory performed (for
/// tests and tools).
#[doc(hidden)]
#[must_use]
pub fn directory_merged(p: &Platform) -> wrapt_revenue::DirectoryMergedReconciler {
    wrapt_revenue::DirectoryMergedReconciler::new(
        deps(p),
        Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
    )
}

/// The reconciler that restores the rows Revenue moved for the merges the Directory undid (for
/// tests and tools).
#[doc(hidden)]
#[must_use]
pub fn directory_unmerged(p: &Platform) -> wrapt_revenue::DirectoryUnmergedReconciler {
    wrapt_revenue::DirectoryUnmergedReconciler::new(
        deps(p),
        Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
    )
}

/// Queues a reconciliation of the Directory's undone merges, as Revenue's enable step does (for
/// tests and tools).
///
/// # Errors
/// A database or job failure, as text.
#[doc(hidden)]
pub async fn request_directory_unmerged(
    p: &Platform,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let cx = Ctx::system("revenue.enable", p.clock.clone());
    wrapt_revenue::request_directory_unmerged(&deps(p), &cx, started).await
}

/// The Billing section Revenue shows on an organization's record.
#[doc(hidden)]
#[must_use]
pub fn billing_section(p: &Platform) -> Arc<dyn wrapt_directory_api::SectionProvider> {
    Arc::new(wrapt_revenue::BillingSection::new(wrapt_revenue::service(
        deps(p),
    )))
}

/// The Revenue service over the platform handles, for tests that read through the real CRM.
#[doc(hidden)]
#[must_use]
pub fn revenue_service(p: &Platform) -> wrapt_revenue::Service {
    wrapt_revenue::service(deps(p))
}

/// Revenue's build watermark for Analytics (DT7c J2, plan DT4 D20): `data_through` of the published
/// build. The read runs as the system: the watermark is not revenue data, and Analytics has
/// already checked the caller's `dc:revenue` before it asks.
///
/// PL7: gated by the plugin. While Revenue is not enabled the answer is
/// `AnalyticsError::RevenueUnavailable` (a `source: revenue` metric answers `revenue_unavailable`).
struct BuildWatermark {
    probe: Arc<dyn wrapt_plugins_api::ModuleProbe>,
    service: wrapt_revenue::Service,
    clock: Arc<dyn wrapt_core::time::Clock>,
}

#[async_trait]
impl wrapt_analytics::revenue::RevenueWatermark for BuildWatermark {
    async fn data_through(&self, _cx: &Ctx) -> Result<Option<Timestamp>, AnalyticsError> {
        if !self.probe.enabled(wrapt_revenue_api::MODULE) {
            return Err(AnalyticsError::RevenueUnavailable);
        }
        let cx = Ctx::system("analytics.revenue_watermark", self.clock.clone());
        match RevenueBuilds::data_through(&self.service, &cx).await {
            Ok(through) => Ok(through),
            // A switched-off Revenue has no build to report.
            Err(RevenueError::Disabled | RevenueError::NotPublished) => Ok(None),
            Err(_) => Err(AnalyticsError::Unavailable),
        }
    }
}

/// The Stripe connector's event receiver, gated by the Revenue plugin (PL7 Revenue): forwards
/// only while Revenue is enabled; otherwise the answer is `ProviderUnavailable`, which the Stripe
/// connector turns into a snoozed (held) delivery that does not use its retry budget. Nothing is
/// written, so the delivery is processed once after the enable.
struct GatedStripeEvents {
    inner: Arc<dyn wrapt_integrations_api::StripeEvents>,
    probe: Arc<dyn wrapt_plugins_api::ModuleProbe>,
}

impl GatedStripeEvents {
    fn open(&self) -> Result<&dyn wrapt_integrations_api::StripeEvents, IntegrationsError> {
        if self.probe.enabled(wrapt_revenue_api::MODULE) {
            Ok(self.inner.as_ref())
        } else {
            Err(IntegrationsError::ProviderUnavailable)
        }
    }
}

#[async_trait]
impl wrapt_integrations_api::StripeEvents for GatedStripeEvents {
    async fn event(
        &self,
        cx: &Ctx,
        connection: &wrapt_integrations_api::sdk::ConnectionInfo,
        event: wrapt_integrations_api::stripe::StripeEventEnvelope,
        via: wrapt_integrations_api::stripe::EventVia,
    ) -> Result<(), IntegrationsError> {
        self.open()?.event(cx, connection, event, via).await
    }

    async fn gap_exceeded(
        &self,
        cx: &Ctx,
        connection: &wrapt_integrations_api::sdk::ConnectionInfo,
        since: Timestamp,
    ) -> Result<(), IntegrationsError> {
        self.open()?.gap_exceeded(cx, connection, since).await
    }
}

/// The provider the shared Analytics service reads the watermark through.
pub(super) fn watermark(p: &Platform) -> Arc<dyn wrapt_analytics::revenue::RevenueWatermark> {
    Arc::new(BuildWatermark {
        probe: Arc::new(p.plugin_gate.clone()),
        service: wrapt_revenue::service(deps(p)),
        clock: p.clock.clone(),
    })
}

/// The development seeder: Revenue's metrics as drafts through the Analytics catalog, as Maya.
/// Idempotent (a metric that exists is left alone).
fn seed_metrics<'a>(p: &'a Platform, cx: &'a Ctx) -> crate::builder::SeedFuture<'a> {
    // Gated (PL7): while Analytics is not enabled the catalog answers `Disabled` and the metrics
    // are skipped with a log (the next seed or publish ensures them).
    let catalog = super::analytics::gated(p);
    Box::pin(async move {
        wrapt_revenue::ensure_revenue_metrics(&catalog, cx)
            .await
            .map(|_| ())
    })
}

/// The steps after a publish (D14): the movement ledger and customer state, then the metric drafts
/// in the Analytics catalog (best effort, so it never fails the ledger step).
fn after_publish(p: &Platform) -> Arc<dyn wrapt_revenue::AfterPublish> {
    // Gated (PL7): the metric drafts are skipped while Analytics is not enabled.
    let catalog = super::analytics::gated(p);
    Arc::new(wrapt_revenue::AfterPublishAll::new(vec![
        Arc::new(wrapt_revenue::LedgerDiff::default()),
        Arc::new(wrapt_revenue::EnsureMetrics::new(Arc::new(catalog))),
    ]))
}

/// The development seed of the data: the fictional source `demo`, DT7b's synthetic Stripe rows
/// and a published build (the fixture marts without a dbt runner), through the module's own paths
/// and with no Stripe call. Idempotent. Skipped when `[clickhouse]` is not configured.
fn seed_demo<'a>(p: &'a Platform, _cx: &'a Ctx) -> crate::builder::SeedFuture<'a> {
    Box::pin(async move {
        if p.clickhouse.is_none() {
            tracing::warn!("revenue demo seed skipped: [clickhouse] is not configured");
            return Ok(());
        }
        let after = after_publish(p);
        wrapt_revenue::seed_demo(&deps(p), after.as_ref())
            .await
            .map(|outcome| tracing::info!(?outcome, "revenue demo seed"))
    })
}

/// The late handles Revenue shares with the shell adapter: the shell registers Revenue's proposal
/// handlers in its registry (built before Revenue registers) and fills the proposal gate the
/// agent tool files through.
#[derive(Clone, Default)]
pub(crate) struct RevenueLate {
    pub(crate) deps: LateRevenue,
    pub(crate) gate: LateGate,
    /// The shell's Inbox service and the admin directory (J3), bound by the shell adapter.
    pub(crate) inbox: wrapt_revenue::LateInbox,
}

/// The revenue admins: active org admins that hold `dc:revenue`, read through identity.
pub(crate) struct IdentityRevenueAdmins {
    pub(crate) identity: wrapt_identity::Identity,
    pub(crate) clock: Arc<dyn wrapt_core::time::Clock>,
}

#[async_trait]
impl wrapt_revenue::RevenueAdmins for IdentityRevenueAdmins {
    async fn revenue_admins(&self) -> Result<Vec<wrapt_core::id::UserId>, String> {
        use wrapt_core::principal::{PrincipalKind, Role};
        let cx = Ctx::system("revenue.inbox", self.clock.clone());
        let mut out = Vec::new();
        let mut after = None;
        loop {
            let page = self
                .identity
                .list_users(&cx, after, wrapt_identity::USER_PAGE_MAX)
                .await
                .map_err(|e| format!("listing admins: {e}"))?;
            for user in page
                .users
                .iter()
                .filter(|u| u.role == Role::Admin && u.status == wrapt_identity::UserStatus::Active)
            {
                let principal = self
                    .identity
                    .principal_for(user.id, PrincipalKind::Session)
                    .await
                    .map_err(|e| format!("reading a principal: {e}"))?;
                if principal.is_some_and(|p| {
                    wrapt_revenue::authorize(&p, wrapt_revenue::Need::Read).is_ok()
                }) {
                    out.push(user.id);
                }
            }
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok(out),
            }
        }
    }
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    build(app, &late.revenue);
}

/// What Revenue adds to the shell: its proposal kinds (`revenue.mapping` and
/// `revenue.mrr_override`), its alerts and weekly digest (DT7c J3), the proposal gate its agent
/// tool files through, and the Inbox with the admins to tell.
pub(crate) fn shell(parts: &mut super::shell_parts::ShellParts, late: &super::lates::Lates) {
    let revenue = &late.revenue;
    parts.proposals(wrapt_revenue::apply_handlers(&revenue.deps));
    parts.inbox(
        wrapt_revenue_api::MODULE,
        wrapt_revenue::inbox_types(),
        std::iter::empty(),
    );
    parts.conditions(wrapt_revenue::condition_checks(revenue.deps.clone()));
    let (gate, inbox) = (revenue.gate.clone(), revenue.inbox.clone());
    parts.bind(move |p, shell| {
        gate.set(shell.proposals());
        inbox.bind(
            shell.inbox(),
            Arc::new(IdentityRevenueAdmins {
                identity: p.identity.clone(),
                clock: p.clock.clone(),
            }),
        );
    });
}

/// Feeds the Revenue registration items to the composition root.
fn build(app: &mut AppBuilder, shared: &RevenueLate) {
    let late = shared.deps.clone();
    app.module(wrapt_revenue_api::MODULE, wrapt_revenue::SCHEMA)
        .migrations(wrapt_revenue::migrator_spec())
        .graph(wrapt_revenue::module_graph())
        .events(wrapt_revenue::module_events());
    for spec in wrapt_revenue::settings() {
        app.setting(spec);
    }
    // The `revenue` and `revenue-write` toolsets (D18).
    for tool in wrapt_revenue::mcp_tools(late.clone(), shared.gate.clone()) {
        app.mcp_tool(tool);
    }
    app.consumer(wrapt_revenue::connection_consumer(late.clone()));
    // The mapping signals and the CRM merge (D16, H1, H4).
    app.consumer(wrapt_revenue::projections_consumer(late.clone()));
    app.consumer(wrapt_revenue::crm_merged_consumer(late.clone()));
    // The restore of those rows when the Directory undoes a merge (DR5c part 2).
    app.consumer(wrapt_revenue::directory_unmerged_consumer(late.clone()));
    // Failures and recoveries reach the revenue admins' Inbox (J3).
    app.consumer(wrapt_revenue::inbox_consumer(
        late.clone(),
        shared.inbox.clone(),
    ));
    // The C5 provider (D15). The CRM is always composed before Revenue (`register_all`), so its
    // signal feed is injected by the first job factory below, once the platform exists.
    let feed = wrapt_revenue::LateFeed::new();
    app.consumer(wrapt_revenue::signals_consumer(late.clone(), feed.clone()));
    // The Stripe connector forwards events to Revenue (D4). Job factories run in every process
    // role that has a jobs registry, the worker among them, where deliveries are handled; this one
    // fills the consumer's late handle and binds Revenue's `StripeEvents` (fetch on notify).
    let l = late.clone();
    app.job_kind_with(move |p| {
        let deps = deps(p);
        l.set(deps.clone());
        // The purge handler (PL7, ADR-0115): the platform's plugin purges call it for `revenue`.
        // Revenue has no search provider; the search service is asked to purge its module last.
        let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            projects: None,
        }));
        p.plugin_purges
            .register(Arc::new(wrapt_revenue::RevenuePluginPurge::new(
                deps.clone(),
                search,
            )));
        // The purge fence is cleared when the plugin is enabled again; the gate opens after it.
        let for_enable = deps.clone();
        p.plugin_gate.on_enable(
            wrapt_revenue_api::MODULE,
            Arc::new(move |started| {
                let deps = for_enable.clone();
                Box::pin(async move {
                    let cx = Ctx::system("revenue.enable", deps.clock.clone());
                    // Only a fence set before this enable began: a later purge keeps it.
                    wrapt_revenue::clear_purge_fence_before(&deps, &cx, started)
                        .await
                        .map_err(|e| e.to_string())?;
                    // Merges the Directory made while Revenue was off are applied at once (the
                    // job waits for the gate to open), whatever became of their events.
                    wrapt_revenue::request_directory_merged(&deps, &cx, started).await?;
                    // Merges undone while Revenue was off are restored at once.
                    wrapt_revenue::request_directory_unmerged(&deps, &cx, started).await?;
                    // The Stripe customers of the current links, asserted at once.
                    wrapt_revenue::request_directory_identifiers(&deps, &cx, started).await
                })
            }),
        );
        feed.set(super::crm::signal_feed(p));
        p.providers.stripe_events.bind(Arc::new(GatedStripeEvents {
            inner: Arc::new(wrapt_revenue::RevenueStripeEvents::new(deps.clone())),
            probe: Arc::new(p.plugin_gate.clone()),
        }));
        wrapt_revenue::backfill_job(deps)
    });
    app.job_kind_with(|p| wrapt_revenue::fetch_job(deps(p)));
    // The moves of the organization merges the Directory performed, whatever became of their
    // events (DR5b).
    app.job_kind_with(|p| {
        wrapt_revenue::directory_merged_reconcile_job(
            deps(p),
            Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
        )
    });
    app.schedule(wrapt_revenue::directory_merged_reconcile_schedule());
    // The same over the merges the Directory undid (DR5c part 2).
    app.job_kind_with(|p| {
        wrapt_revenue::directory_unmerged_reconcile_job(
            deps(p),
            Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
        )
    });
    app.schedule(wrapt_revenue::directory_unmerged_reconcile_schedule());
    // The Stripe customers of organizations, for the links made before Revenue asserted them
    // (ADR-0126 section 7).
    app.job_kind_with(|p| wrapt_revenue::directory_identifiers_job(deps(p)));
    app.schedule(wrapt_revenue::directory_identifiers_schedule());
    // Retention of the Stripe bookkeeping tables (retention plan D1); runs while the plugin is off.
    app.job_kind_with(|p| wrapt_revenue::retention_logs::retention_job((*p.retention).clone()));
    app.schedule(wrapt_revenue::retention_logs::retention_schedule());
    app.job_kind_with(|p| wrapt_revenue::drift_job(deps(p)));
    app.job_kind_with(|p| wrapt_revenue::catalog_refetch_job(deps(p)));
    app.job_kind_with(|p| wrapt_revenue::archive_flush_job(deps(p)));
    app.job_kind_with(|p| wrapt_revenue::replay_job(deps(p)));
    // ADR-0112 (PJ7): the first-project backfill of sources, the module's report to the rollout
    // gate (read through the late handles) and the guard on `stripe_account` bindings.
    app.project_adoption(wrapt_revenue::adoption(late.clone()));
    let guard_late = late.clone();
    app.job_kind_with(move |p| {
        p.projects
            .binding_guards()
            .register(wrapt_revenue::binding_guard(guard_late.clone()));
        wrapt_revenue::project_backfill_job(deps(p))
    });
    app.schedule(wrapt_revenue::project_backfill_schedule());
    app.job_kind_with(|p| wrapt_revenue::dict_push_job(deps(p)));
    app.job_kind_with(|p| wrapt_revenue::map_customers_job(deps(p)));
    app.job_kind_with(|p| wrapt_revenue::build_tick_job(deps(p)));
    let digest_inbox = shared.inbox.clone();
    app.job_kind_with(move |p| wrapt_revenue::unmapped_digest_job(deps(p), digest_inbox.clone()));
    // After a publish the ledger diff announces movements and customer state (D14).
    // Then the metric drafts are ensured in the Analytics catalog (the composition root has no
    // startup hook; best effort, so it never fails the ledger step).
    app.workflow_with(|p| wrapt_revenue::build_workflow_with(deps(p), after_publish(p), None));
    app.seeder(wrapt_revenue_api::MODULE, seed_metrics);
    app.seeder("revenue-demo", seed_demo);
    app.schedule(wrapt_revenue::drift_sweep_schedule());
    app.schedule(wrapt_revenue::catalog_refetch_schedule());
    app.schedule(wrapt_revenue::archive_flush_schedule());
    app.schedule(wrapt_revenue::dict_push_schedule());
    app.schedule(wrapt_revenue::map_customers_schedule());
    app.schedule(wrapt_revenue::build_tick_schedule());
    app.schedule(wrapt_revenue::unmapped_digest_schedule());
    app.privacy_with(|p| wrapt_revenue::privacy_entry(Arc::new(RevenuePrivacy::new(deps(p)))));
    app.routes_with(|p| wrapt_revenue::routes(deps(p)));
    app.clickhouse_schema(schema_spec());
}
