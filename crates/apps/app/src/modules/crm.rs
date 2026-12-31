//! The root-owned CRM adapter (module author guide §1, CC4 D1).

use wrapt_crm::CrmDeps;
use wrapt_realtime::CollectionSpec;
use wrapt_revenue_api::RevenueError;

use crate::{AppBuilder, Platform};

/// A module's report to the rollout gate that is registered before the platform handles exist and
/// bound by the module's job factory (which runs in every process role). Until bound, the gate
/// treats the module as not ready.
pub(super) struct LateAdoption {
    module: &'static str,
    cell:
        std::sync::Arc<std::sync::OnceLock<std::sync::Arc<dyn wrapt_projects_api::ModuleAdoption>>>,
}

impl LateAdoption {
    pub(super) fn new(
        module: &'static str,
    ) -> (
        Self,
        std::sync::Arc<std::sync::OnceLock<std::sync::Arc<dyn wrapt_projects_api::ModuleAdoption>>>,
    ) {
        let cell = std::sync::Arc::new(std::sync::OnceLock::new());
        (
            Self {
                module,
                cell: cell.clone(),
            },
            cell,
        )
    }

    fn bound(&self) -> Result<&std::sync::Arc<dyn wrapt_projects_api::ModuleAdoption>, String> {
        self.cell
            .get()
            .ok_or_else(|| format!("{} adoption is not bound yet", self.module))
    }
}

#[async_trait::async_trait]
impl wrapt_projects_api::ModuleAdoption for LateAdoption {
    fn module(&self) -> &str {
        self.module
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        self.bound()?.project_adopted().await
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        self.bound()?.count_unscoped().await
    }
}

/// CRM's price catalog over Revenue, gated by the Revenue plugin (PL7 Revenue): delegates only
/// while Revenue is enabled, otherwise every call answers [`RevenueError::Disabled`], the error
/// CRM already handles "while the module gate is off".
struct GatedCatalog {
    inner: std::sync::Arc<dyn wrapt_revenue_api::RevenueCatalog>,
    probe: std::sync::Arc<dyn wrapt_plugins_api::ModuleProbe>,
}

impl GatedCatalog {
    fn open(&self) -> Result<&dyn wrapt_revenue_api::RevenueCatalog, RevenueError> {
        if self.probe.enabled(wrapt_revenue_api::MODULE) {
            Ok(self.inner.as_ref())
        } else {
            Err(RevenueError::Disabled)
        }
    }
}

#[async_trait::async_trait]
impl wrapt_revenue_api::RevenueCatalog for GatedCatalog {
    async fn catalog_prices(
        &self,
        cx: &wrapt_core::Ctx,
        q: &wrapt_revenue_api::CatalogQuery,
    ) -> Result<wrapt_revenue_api::CatalogPage, RevenueError> {
        self.open()?.catalog_prices(cx, q).await
    }

    async fn catalog_price(
        &self,
        cx: &wrapt_core::Ctx,
        source: Option<&str>,
        price_id: &str,
        currency: Option<&str>,
    ) -> Result<wrapt_revenue_api::CatalogPrice, RevenueError> {
        self.open()?
            .catalog_price(cx, source, price_id, currency)
            .await
    }

    async fn catalog_price_in_project(
        &self,
        cx: &wrapt_core::Ctx,
        project: Option<&str>,
        source: Option<&str>,
        price_id: &str,
        currency: Option<&str>,
    ) -> Result<wrapt_revenue_api::CatalogPrice, RevenueError> {
        self.open()?
            .catalog_price_in_project(cx, project, source, price_id, currency)
            .await
    }

    async fn catalog_price_by_source_id(
        &self,
        cx: &wrapt_core::Ctx,
        source_id: uuid::Uuid,
        price_id: &str,
        currency: Option<&str>,
    ) -> Result<wrapt_revenue_api::CatalogPrice, RevenueError> {
        self.open()?
            .catalog_price_by_source_id(cx, source_id, price_id, currency)
            .await
    }

    async fn catalog_products(
        &self,
        cx: &wrapt_core::Ctx,
        source: Option<&str>,
        q: Option<&str>,
    ) -> Result<Vec<wrapt_revenue_api::CatalogProduct>, RevenueError> {
        self.open()?.catalog_products(cx, source, q).await
    }

    async fn catalog_products_in_project(
        &self,
        cx: &wrapt_core::Ctx,
        project: Option<&str>,
        source: Option<&str>,
        q: Option<&str>,
    ) -> Result<Vec<wrapt_revenue_api::CatalogProduct>, RevenueError> {
        self.open()?
            .catalog_products_in_project(cx, project, source, q)
            .await
    }
}

/// A demo failure as the registry reports it: a fenced (or switched-off) module answers
/// `unavailable`.
/// The job kinds of other modules that carry events into the CRM; the retention job keeps the
/// guard rows while one of them is outstanding.
const RETENTION_DELIVERY_KINDS: &[&str] =
    &[wrapt_web::COMPANY_SIGNALS_KIND, wrapt_web::CRM_INTAKE_KIND];

fn demo_error(e: wrapt_crm_api::CrmError) -> String {
    match e {
        wrapt_crm_api::CrmError::Disabled => crate::demo::UNAVAILABLE.to_owned(),
        other => other.to_string(),
    }
}

pub(super) fn deps(p: &Platform, late: &wrapt_crm::LateCrm) -> CrmDeps {
    CrmDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        // Tasks is an optional neighbour (PL7-0): `None` while the plugin gate says it is off.
        tasks: wrapt_plugins_api::Optional::bound(
            wrapt_tasks_api::MODULE,
            std::sync::Arc::new(p.plugin_gate.clone()),
            wrapt_tasks::service(super::tasks::deps(p)),
        ),
        // The CRM requires the Directory: its writer, bound to the CRM by the delegation the
        // manifests allow.
        directory: super::directory::writes_of(p, wrapt_crm_api::MODULE),
        jobs: p.late_jobs.clone(),
        inbox: late.inbox(),
        gate: late.gate(),
        revenue: late.revenue(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        signal_sources: signal_sources(p),
        projects: Some(std::sync::Arc::new(p.projects.clone())),
        // The CRM plugin's own state (ADR-0115): every public CRM handle answers `Disabled`
        // while it is not enabled; privacy, erasure and the currency guard are exempt.
        availability: std::sync::Arc::new(p.plugin_gate.clone()),
    }
}

/// The providers the nightly restatement and the 90-day back-fill read from (CC5 D12): Web's
/// (DT5c D9), over the analytics company activity port. DT6b (Product) registers its own here.
/// It builds from the analytics handles only, so it never loops back into the web or CRM deps.
fn signal_sources(p: &Platform) -> wrapt_crm_api::SignalSources {
    wrapt_crm_api::SignalSources::new()
        // Web is a removable plugin (PL7): its source answers no days while it is not enabled.
        .with(super::web::gated_signal_source(
            p,
            std::sync::Arc::new(wrapt_web::web_signal_source(
                std::sync::Arc::new(super::analytics::gated(p)),
                std::sync::Arc::new(super::analytics::gated(p)),
                p.settings.clone(),
                p.clickhouse.is_some(),
            )),
        ))
        // DT6b I3: the usage days of product accounts, read through the C3 query layer.
        // Product Analytics is a removable plugin (PL7): its source answers no days while it is
        // not enabled.
        .with(super::product::gated_signal_source(
            p,
            std::sync::Arc::new(wrapt_product::product_signal_source(
                std::sync::Arc::new(super::analytics::gated(p)),
                p.settings.clone(),
                p.clickhouse.is_some(),
            )),
        ))
}

/// The CRM's signal feed (C5) over the platform handles, for the provider adapters and tests. It
/// never reaches the Inbox or the proposal gate, so it needs no shell handles.
#[must_use]
pub fn signal_feed(p: &Platform) -> std::sync::Arc<dyn wrapt_crm_api::SignalFeed> {
    wrapt_crm::signal_feed(deps(p, &wrapt_crm::LateCrm::new()))
}

/// The CRM service over the platform handles, for tests and tools that write CRM data as a
/// principal without the shell adapter (no Inbox, no proposal gate).
#[must_use]
pub fn service(p: &Platform) -> std::sync::Arc<dyn wrapt_crm_api::CrmService> {
    wrapt_crm::service(deps(p, &wrapt_crm::LateCrm::new()))
}

/// Deletes a person the CRM created (the revert of a proposed contact), for tests and tools.
///
/// # Errors
/// As [`wrapt_crm::delete_created_person`].
pub async fn delete_created_person(
    p: &Platform,
    cx: &wrapt_core::Ctx,
    person: &str,
) -> Result<(), wrapt_crm_api::CrmError> {
    wrapt_crm::delete_created_person(deps(p, &wrapt_crm::LateCrm::new()), cx, person).await
}

/// The CRM's rows as the Directory's drift checker reads them (ADR-0126, DR3).
#[must_use]
pub fn mirror_source(p: &Platform) -> std::sync::Arc<dyn wrapt_directory_api::MirrorSource> {
    wrapt_crm::mirror_source(deps(p, &wrapt_crm::LateCrm::new()))
}

/// The reconciler that adopts the records the Directory created, for tests and tools.
#[must_use]
pub fn directory_adopt(p: &Platform) -> wrapt_crm::CrmDirectoryAdopt {
    wrapt_crm::CrmDirectoryAdopt::new(
        deps(p, &wrapt_crm::LateCrm::new()),
        std::sync::Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
    )
}

/// Queues a reconciliation of the records the Directory created, as the CRM's enable step does
/// (for tests and tools).
///
/// # Errors
/// A database or job failure, as text.
pub async fn request_directory_adopt(
    p: &Platform,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let cx = wrapt_core::Ctx::system("crm.enable", p.clock.clone());
    wrapt_crm::request_directory_adopt(&deps(p, &wrapt_crm::LateCrm::new()), &cx, started).await
}

/// The reconciler that applies the moves of the merges the Directory performed, for tests and
/// tools.
#[must_use]
pub fn directory_merged(p: &Platform) -> wrapt_crm::CrmDirectoryMerged {
    wrapt_crm::CrmDirectoryMerged::new(
        deps(p, &wrapt_crm::LateCrm::new()),
        std::sync::Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
    )
}

/// Queues a reconciliation of the Directory's merges, as the CRM's enable step does (for tests
/// and tools).
///
/// # Errors
/// A database or job failure, as text.
pub async fn request_directory_merged(
    p: &Platform,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let cx = wrapt_core::Ctx::system("crm.enable", p.clock.clone());
    wrapt_crm::request_directory_merged(&deps(p, &wrapt_crm::LateCrm::new()), &cx, started).await
}

/// The reconciler that restores the CRM's rows for the merges the Directory undid, for tests and
/// tools.
#[must_use]
pub fn directory_unmerged(p: &Platform) -> wrapt_crm::CrmDirectoryUnmerged {
    wrapt_crm::CrmDirectoryUnmerged::new(
        deps(p, &wrapt_crm::LateCrm::new()),
        std::sync::Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
    )
}

/// Queues a reconciliation of the Directory's undone merges, as the CRM's enable step does (for
/// tests and tools).
///
/// # Errors
/// A database or job failure, as text.
pub async fn request_directory_unmerged(
    p: &Platform,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let cx = wrapt_core::Ctx::system("crm.enable", p.clock.clone());
    wrapt_crm::request_directory_unmerged(&deps(p, &wrapt_crm::LateCrm::new()), &cx, started).await
}

/// The back-fill of the Directory from the CRM's rows, for tests and tools.
#[must_use]
pub fn directory_backfill(p: &Platform) -> wrapt_crm::CrmDirectoryBackfill {
    wrapt_crm::CrmDirectoryBackfill::new(deps(p, &wrapt_crm::LateCrm::new()))
}

/// The CRM's privacy handler over the platform handles, for tests and tools.
#[must_use]
pub fn privacy(p: &Platform) -> std::sync::Arc<dyn wrapt_crm_api::CrmPrivacy> {
    wrapt_crm::privacy(deps(p, &wrapt_crm::LateCrm::new()))
}

/// The CRM company directory Web uses over the platform handles, for tests and tools.
#[must_use]
pub fn company_directory(p: &Platform) -> std::sync::Arc<dyn wrapt_crm_api::CompanyDirectory> {
    wrapt_crm::company_directory(deps(p, &wrapt_crm::LateCrm::new()))
}

/// The CRM's stored-amounts check (any deal amount, no gate) for the projects registry.
pub fn stored_amounts(p: &Platform) -> std::sync::Arc<dyn wrapt_crm_api::CrmStoredAmounts> {
    wrapt_crm::stored_amounts(deps(p, &wrapt_crm::LateCrm::new()))
}

/// The CRM's exports for the Analytics sync (CC6 D14) over the platform handles. They never reach
/// the Inbox or the proposal gate. `email_pepper` is `[analytics] email_pepper`.
#[must_use]
pub fn exports(
    p: &Platform,
    email_pepper: Option<Vec<u8>>,
) -> std::sync::Arc<dyn wrapt_crm_api::CrmExports> {
    wrapt_crm::exports(deps(p, &wrapt_crm::LateCrm::new()), email_pepper)
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    late.crm.set(build(app));
}

/// What the CRM adds to the shell: its proposal kinds (`crm.field`, `crm.deal_close` and
/// `crm.create`), its Inbox types (deal assignment, the missing next action and the company
/// suggestion), its comment rules (companies and deals while the module is on, never persons),
/// and its dependencies with the proposal gate and the Inbox.
pub(crate) fn shell(parts: &mut super::shell_parts::ShellParts, late: &super::lates::Lates) {
    let crm = late.crm.get();
    parts.proposals(wrapt_crm::apply_handlers(&crm));
    parts.inbox(
        wrapt_crm_api::MODULE,
        wrapt_crm::inbox_types(),
        wrapt_crm::inbox_describers(),
    );
    parts.conditions(wrapt_crm::condition_checks(crm.clone()));
    for (prefix, policy) in wrapt_crm::comment_policies(crm.clone()) {
        parts.comments(wrapt_crm_api::MODULE, prefix, policy);
    }
    parts.bind(move |p, shell| {
        crm.set(deps(p, &crm));
        crm.gate().set(shell.proposals());
        crm.inbox().set(shell.inbox());
    });
}

/// Feeds the CRM's registration items to the composition root before shell composition. The
/// returned handle is filled by the shell adapter's first job factory, which also binds the
/// proposal gate and the Inbox service.
fn build(app: &mut AppBuilder) -> wrapt_crm::LateCrm {
    let late = wrapt_crm::LateCrm::new();
    app.module(wrapt_crm_api::MODULE, wrapt_crm::SCHEMA)
        .migrations(wrapt_crm::migrator_spec())
        .graph(wrapt_crm::module_graph())
        .events(wrapt_crm::module_events());
    // The rollout gate's report and the batched backfill to the first project (ADR-0112, PJ6).
    let (adoption, cell) = LateAdoption::new(wrapt_crm_api::MODULE);
    app.project_adoption(std::sync::Arc::new(adoption));
    app.job_kind_with(move |p| {
        let _ = cell.set(std::sync::Arc::new(wrapt_crm::CrmAdoption::new(
            p.db.clone(),
            p.graph.clone(),
            p.clock.clone(),
        )));
        wrapt_crm::project_backfill_job(p.graph.clone())
    });
    app.schedule(wrapt_crm::project_backfill_schedule());
    // The source row id of old price snapshots (PJ8h): from the key, through the deal's project.
    let l = late.clone();
    app.job_kind_with(move |p| wrapt_crm::deal_price_source_backfill_job(deps(p, &l)));
    app.schedule(wrapt_crm::deal_price_source_backfill_schedule());
    // The copy of the CRM's rows into the Directory (ADR-0126, DR3): runs by itself, and a
    // finished copy costs one short read.
    let l = late.clone();
    app.job_kind_with(move |p| wrapt_crm::directory_backfill_job(deps(p, &l)));
    app.schedule(wrapt_crm::directory_backfill_schedule());
    // The adoption of the records the Directory created while the CRM was off (DR5b): the
    // reconciler pages the Directory's changes, whatever became of their events.
    let l = late.clone();
    app.job_kind_with(move |p| {
        wrapt_crm::directory_adopt_reconcile_job(
            deps(p, &l),
            std::sync::Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
        )
    });
    app.schedule(wrapt_crm::directory_adopt_reconcile_schedule());
    // The facet moves of the merges the CRM did not start (DR5b): the reconciler pages the
    // Directory's merge records, whatever became of their events.
    let l = late.clone();
    app.job_kind_with(move |p| {
        wrapt_crm::directory_merged_reconcile_job(
            deps(p, &l),
            std::sync::Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
        )
    });
    app.schedule(wrapt_crm::directory_merged_reconcile_schedule());
    // The restore of the CRM's rows when the Directory undoes a merge (DR5c part 2): the same,
    // over the Directory's undone merges.
    let l = late.clone();
    app.job_kind_with(move |p| {
        wrapt_crm::directory_unmerged_reconcile_job(
            deps(p, &l),
            std::sync::Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
        )
    });
    app.schedule(wrapt_crm::directory_unmerged_reconcile_schedule());
    for spec in wrapt_crm::settings() {
        app.setting(spec);
    }
    for tool in wrapt_crm::mcp_tools(late.clone()) {
        app.mcp_tool(tool);
    }
    app.consumer(wrapt_crm::tasks_consumer(late.clone()));
    app.consumer(wrapt_crm::timeline_consumer(late.clone()));
    app.consumer(wrapt_crm::prices_consumer(late.clone()));
    // A new project gets its default pipeline.
    app.consumer(wrapt_crm::projects_consumer(late.clone()));
    app.consumer(wrapt_crm::directory_adopt_consumer(late.clone()));
    app.consumer(wrapt_crm::directory_merged_consumer(late.clone()));
    app.consumer(wrapt_crm::directory_unmerged_consumer(late.clone()));
    let l = late.clone();
    app.job_kind_with(move |p| {
        // Meetings registers first, so it takes the CRM through a late cell filled here, in every
        // process role (the plain hand-over of CC3 D6; no CRM logic).
        let d = deps(p, &l);
        // The merge consumer asks the Directory whether a merge is already undone.
        l.directory_reads()
            .set(std::sync::Arc::new(wrapt_directory::DirectoryReader::new(
                p.db.clone(),
            )));
        // The price catalog (ADR-0111). Revenue's own deps build a CRM directory from a fresh
        // `LateCrm`, so no cell is filled twice and nothing recurses.
        l.revenue().set(std::sync::Arc::new(GatedCatalog {
            inner: std::sync::Arc::new(wrapt_revenue::service(super::revenue::deps(p))),
            probe: std::sync::Arc::new(p.plugin_gate.clone()),
        }));
        p.meetings_crm.bind(
            wrapt_crm::service(d.clone()),
            wrapt_crm::meeting_feed(d.clone()),
        );
        // The purge handler (PL7, ADR-0115): the platform's plugin purges call it for `crm`. It
        // needs the search service and Analytics' cleanup of the CRM-derived dimensions.
        let search = std::sync::Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            projects: None,
        }));
        p.plugin_purges
            .register(std::sync::Arc::new(wrapt_crm::CrmPluginPurge::new(
                d.clone(),
                search,
                wrapt_analytics::crm_dimensions_purge(super::analytics::deps(p)),
            )));
        // The purge fence is cleared when the plugin is enabled again; the gate opens after it.
        let for_enable = d.clone();
        p.plugin_gate.on_enable(
            wrapt_crm_api::MODULE,
            std::sync::Arc::new(move |started| {
                let deps = for_enable.clone();
                Box::pin(async move {
                    let cx = wrapt_core::Ctx::system("crm.enable", deps.clock.clone());
                    // Only a fence set before this enable began: a later purge keeps it.
                    wrapt_crm::clear_purge_fence_before(&deps, &cx, started)
                        .await
                        .map_err(|e| e.to_string())?;
                    // Records the Directory created while the CRM was off are adopted at once
                    // (the job waits for the gate to open), whatever became of their events.
                    wrapt_crm::request_directory_adopt(&deps, &cx, started).await?;
                    // Merges the Directory made while the CRM was off are applied at once.
                    wrapt_crm::request_directory_merged(&deps, &cx, started).await?;
                    // Merges undone while the CRM was off are restored at once.
                    wrapt_crm::request_directory_unmerged(&deps, &cx, started).await
                })
            }),
        );
        wrapt_crm::complete_task_job(d)
    });
    let l = late.clone();
    app.job_kind_with(move |p| wrapt_crm::hygiene_job(deps(p, &l)));
    app.schedule(wrapt_crm::hygiene_schedule());
    let l = late.clone();
    app.job_kind_with(move |p| wrapt_crm::reconcile_job(deps(p, &l)));
    app.schedule(wrapt_crm::reconcile_schedule());
    let l = late.clone();
    app.job_kind_with(move |p| wrapt_crm::housekeeping_job(deps(p, &l)));
    app.schedule(wrapt_crm::housekeeping_schedule());
    // Retention of the bookkeeping tables (retention plan D1); runs while the plugin is off. The
    // guard rows wait while a Web delivery job that can still carry their event is outstanding.
    app.job_kind_with(|p| {
        wrapt_crm::retention_logs::retention_job(
            (*p.retention).clone(),
            p.late_jobs.clone(),
            RETENTION_DELIVERY_KINDS,
        )
    });
    app.schedule(wrapt_crm::retention_logs::retention_schedule());
    // The signal rules' Inbox delivery and resolve jobs (CC5 D7) and the daily rule evaluation.
    let l = late.clone();
    app.job_kind_with(move |p| wrapt_crm::signal_deliver_job(deps(p, &l)));
    let l = late.clone();
    app.job_kind_with(move |p| wrapt_crm::signal_resolve_job(deps(p, &l)));
    let l = late.clone();
    app.job_kind_with(move |p| wrapt_crm::signals_daily_job(deps(p, &l)));
    app.schedule(wrapt_crm::signals_daily_schedule());
    // The nightly restatement of the last three days and the 90-day back-fill (CC5 D12); both
    // read the providers `signal_sources` registers, and do nothing while there are none.
    let l = late.clone();
    app.job_kind_with(move |p| wrapt_crm::signals_reconcile_job(deps(p, &l)));
    app.schedule(wrapt_crm::signals_reconcile_schedule());
    let l = late.clone();
    app.job_kind_with(move |p| wrapt_crm::backfill_company_job(deps(p, &l)));
    // The C15 handler (SV7 G8): the CRM's own privacy trait, adapted in the privacy directory.
    let l = late.clone();
    app.privacy_with(move |p| {
        wrapt_crm::privacy_entry(std::sync::Arc::new(
            wrapt_crm::CrmPrivacyHandler::new(wrapt_crm::privacy(deps(p, &l)))
                .with_person_trash_days(p.retention.crm_person_trash_days),
        ))
    });
    app.search_provider_with(|db| wrapt_crm::search_provider(db.clone()));
    app.registry_source_with(|db| wrapt_crm::registry_source(db.clone()));
    let l = late.clone();
    app.routes_with(move |p| wrapt_crm::routes(deps(p, &l)));
    // After Tasks' seeder (registered first): next actions are tasks.
    let l = late.clone();
    app.seeder(wrapt_crm_api::MODULE, move |p, cx| {
        let deps = deps(p, &l);
        Box::pin(async move { wrapt_crm::seed(&deps, cx).await.map_err(|e| e.to_string()) })
    });
    // The demo dataset (OS6f): three companies with deals and contacts, tagged and removable.
    let (la, lr, ls) = (late.clone(), late.clone(), late.clone());
    app.demo_seeder(
        wrapt_crm_api::MODULE,
        move |p, cx| {
            let deps = deps(p, &la);
            Box::pin(async move {
                wrapt_crm::apply_demo(&deps, cx)
                    .await
                    .map(|created| crate::demo::DemoApplied {
                        created,
                        skipped: None,
                    })
                    .map_err(demo_error)
            })
        },
        move |p, cx| {
            let deps = deps(p, &lr);
            Box::pin(async move {
                wrapt_crm::remove_demo(&deps, cx)
                    .await
                    .map(|r| crate::demo::DemoRemoved {
                        removed: r.removed,
                        kept: r.kept,
                    })
                    .map_err(demo_error)
            })
        },
        move |p, _cx| {
            let deps = deps(p, &ls);
            Box::pin(async move { wrapt_crm::demo_status(&deps).await.map_err(demo_error) })
        },
    );
    // Live boards: `collection:companies`, `collection:people` and `collection:deals` (D13).
    for (collection, prefix) in [
        (wrapt_crm_api::COMPANIES, wrapt_crm_api::COMPANY),
        (wrapt_crm_api::PEOPLE, wrapt_crm_api::PERSON),
        (wrapt_crm_api::DEALS, wrapt_crm_api::DEAL),
    ] {
        app.collection(CollectionSpec::new(collection, prefix));
    }
    late
}

#[cfg(test)]
mod tests {
    use super::RETENTION_DELIVERY_KINDS;

    /// Both Web jobs that store a durable event payload and dedupe through `crm.feed_event`.
    #[test]
    fn the_retention_guard_names_every_web_delivery_job() {
        assert!(RETENTION_DELIVERY_KINDS.contains(&wrapt_web::COMPANY_SIGNALS_KIND));
        assert!(RETENTION_DELIVERY_KINDS.contains(&wrapt_web::CRM_INTAKE_KIND));
    }
}
