//! The product analytics adapter (DT6a, PRD-07): registers the module's schema, migrations,
//! settings, graph namespace, routes and development seed. The module registers no events.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use wrapt_analytics_api::{AccountCard, AccountDirectory, AccountRevenue, AnalyticsError};
use wrapt_core::Ctx;
use wrapt_crm_api::{AccountRange, CompanyFact, CompanyRange, CrmError, SignalSource};
use wrapt_plugins_api::Optional;
use wrapt_product::{ProductDeps, ProductPluginPurge};
use wrapt_projects_api::ModuleAdoption;

use crate::plugin_gate::PluginGate;
use crate::{AppBuilder, Platform};

/// The module namespace of the Product Analytics plugin, as the plugin gate knows it.
const PRODUCT: &str = wrapt_product_api::MODULE;

/// The CRM's Product usage source: the days of Product while the plugin is enabled, none
/// otherwise (the restatement and the back-fill skip it, logging once per call).
struct GatedSignals {
    product: Arc<dyn SignalSource>,
    gate: PluginGate,
}

#[async_trait]
impl SignalSource for GatedSignals {
    fn name(&self) -> &'static str {
        self.product.name()
    }

    async fn web_days(
        &self,
        cx: &Ctx,
        companies: &[CompanyRange],
    ) -> Result<Vec<CompanyFact>, CrmError> {
        self.product.web_days(cx, companies).await
    }

    async fn product_usage(
        &self,
        cx: &Ctx,
        accounts: &[AccountRange],
    ) -> Result<Vec<CompanyFact>, CrmError> {
        if !self.gate.module_enabled(PRODUCT) {
            tracing::info!("Product Analytics is not enabled; its signal source is skipped");
            return Ok(Vec::new());
        }
        self.product.product_usage(cx, accounts).await
    }
}

/// `source` as the CRM sees it while Product Analytics may be off.
pub fn gated_signal_source(p: &Platform, source: Arc<dyn SignalSource>) -> Arc<dyn SignalSource> {
    Arc::new(GatedSignals {
        product: source,
        gate: p.plugin_gate.clone(),
    })
}

/// The rollout gate's view of Product: complete, with no unscoped rows, while the plugin is not
/// enabled (it holds no rows then that the gate could wait for).
struct GatedAdoption {
    product: Arc<dyn ModuleAdoption>,
    gate: Arc<OnceLock<PluginGate>>,
}

impl GatedAdoption {
    fn off(&self) -> bool {
        self.gate.get().is_some_and(|g| !g.module_enabled(PRODUCT))
    }
}

#[async_trait]
impl ModuleAdoption for GatedAdoption {
    fn module(&self) -> &str {
        self.product.module()
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        if self.off() {
            return Ok(true);
        }
        self.product.project_adopted().await
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        if self.off() {
            return Ok(0);
        }
        self.product.count_unscoped().await
    }
}

/// Wraps Product's adoption report; `gate` is filled by a job factory once the platform exists.
pub fn gated_adoption(
    product: Arc<dyn ModuleAdoption>,
    gate: Arc<OnceLock<PluginGate>>,
) -> Arc<dyn ModuleAdoption> {
    Arc::new(GatedAdoption { product, gate })
}

/// The CRM handles Product uses, optional (PL7): `None` while the CRM plugin is not enabled.
fn crm_handle<T: ?Sized>(p: &Platform, service: Arc<T>) -> Optional<T> {
    Optional::bound(
        wrapt_crm_api::MODULE,
        Arc::new(p.plugin_gate.clone()),
        service,
    )
}

/// The account directory with Revenue's enrichment gated (PL7 Revenue): while the Revenue plugin
/// is not enabled `account_revenue` answers no rows, so the workspace list and detail still read
/// and simply carry no revenue fields. Nothing else changes.
struct RevenueGatedAccounts {
    inner: Arc<dyn AccountDirectory>,
    probe: Arc<dyn wrapt_plugins_api::ModuleProbe>,
}

#[async_trait]
impl AccountDirectory for RevenueGatedAccounts {
    async fn accounts(
        &self,
        cx: &Ctx,
        namespace: Option<&str>,
        search: Option<&str>,
        limit: u32,
    ) -> Result<Vec<AccountCard>, AnalyticsError> {
        self.inner.accounts(cx, namespace, search, limit).await
    }

    async fn account(
        &self,
        cx: &Ctx,
        namespace: &str,
        account_id: &str,
    ) -> Result<Option<AccountCard>, AnalyticsError> {
        self.inner.account(cx, namespace, account_id).await
    }

    async fn account_revenue(
        &self,
        cx: &Ctx,
        accounts: &[(String, String)],
    ) -> Result<Vec<AccountRevenue>, AnalyticsError> {
        if !self.probe.enabled(wrapt_revenue_api::MODULE) {
            return Ok(Vec::new());
        }
        self.inner.account_revenue(cx, accounts).await
    }
}

/// The product module's dependencies on a built platform (the tests build services from it).
#[must_use]
pub fn deps(p: &Platform) -> ProductDeps {
    // The analytics service doubles as the in-process catalog read (the caller's own view), the
    // C3 query layer and the account directory.
    let analytics = Arc::new(super::analytics::gated(p));
    ProductDeps {
        db: p.db.clone(),
        settings: p.settings.clone(),
        graph: p.graph.clone(),
        catalog: analytics.clone(),
        query: analytics.clone(),
        accounts: Arc::new(RevenueGatedAccounts {
            inner: analytics.clone(),
            probe: Arc::new(p.plugin_gate.clone()),
        }),
        usage: analytics,
        // Read-only: the directory needs neither the Inbox nor the proposal gate.
        companies: crm_handle(
            p,
            wrapt_crm::company_directory(super::crm::deps(p, &wrapt_crm::LateCrm::new())),
        ),
        // ADR-0112 (PJ7): creates resolve their project; an insight's namespace must belong to
        // it (the property directory reads through the analytics service).
        projects: Some(Arc::new(p.projects.clone())),
        properties: Some(Arc::new(super::analytics::gated(p))),
        jobs: p.late_jobs.clone(),
    }
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, _late: &super::lates::Lates) {
    build(app);
}

/// Registers the product module.
fn build(app: &mut AppBuilder) {
    app.module(wrapt_product_api::MODULE, wrapt_product::SCHEMA)
        .migrations(wrapt_product::migrator_spec())
        .graph(wrapt_product::module_graph());
    for spec in wrapt_product::settings() {
        app.setting(spec);
    }
    app.routes_with(|p| wrapt_product::routes(deps(p)));
    // C5 provider (ADR-0081): the daily usage events, and the consumer that applies the
    // `product.account.*` events to the CRM's signal feed. The consumer is registered before the
    // platform exists, so the job factory fills the feed it reads through.
    let late = wrapt_product::LateSignals::new();
    app.consumer(wrapt_product::signals_consumer(late.clone()));
    app.job_kind_with(move |p| {
        late.bind(
            crm_handle(p, super::crm::signal_feed(p)),
            p.settings.clone(),
        );
        // The purge handler (PL7, ADR-0115): the platform's plugin purges call it for
        // `product-analytics`. Product has no search documents of its own, no Files and publishes
        // no events itself, so the handler touches only its rows, jobs and graph entities.
        p.plugin_purges
            .register(Arc::new(ProductPluginPurge::new(deps(p))));
        // The purge fence is cleared when the plugin is enabled again; the gate opens after it.
        let for_enable = deps(p);
        // Keyed by the plugin id, not the module namespace.
        p.plugin_gate.on_enable(
            "product-analytics",
            Arc::new(move |started| {
                let deps = for_enable.clone();
                Box::pin(async move {
                    let cx = Ctx::system("product.enable", Arc::new(wrapt_core::time::SystemClock));
                    // Only a fence set before this enable began: a later purge keeps it.
                    wrapt_product::clear_purge_fence_before(&deps, &cx, started)
                        .await
                        .map_err(|e| e.to_string())
                })
            }),
        );
        wrapt_product::usage_job(deps(p))
    });
    app.schedule(wrapt_product::usage_schedule());
    // ADR-0112 (PJ7): the first-project backfill of dashboards and insights, and the module's
    // report to the rollout gate (registered before the platform exists; the job factory binds it).
    let late_project = wrapt_product::LateProduct::new();
    // Product is a removable plugin (PL7): it reports complete while it is not enabled.
    let gate: Arc<OnceLock<PluginGate>> = Arc::new(OnceLock::new());
    app.project_adoption(gated_adoption(
        wrapt_product::adoption(late_project.clone()),
        gate.clone(),
    ));
    app.job_kind_with(move |p| {
        let _ = gate.set(p.plugin_gate.clone());
        late_project.bind(deps(p), p.clock.clone());
        wrapt_product::project_backfill_job(deps(p))
    });
    app.schedule(wrapt_product::project_backfill_schedule());
    app.seeder(wrapt_product_api::MODULE, |p, cx| {
        Box::pin(async move {
            wrapt_product::seed(&deps(p), cx)
                .await
                .map_err(|e| e.to_string())
        })
    });
}
