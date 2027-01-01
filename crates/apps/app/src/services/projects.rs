//! The adapter of the projects registry (ADR-0112, PJ1a): its schema and migrator, events, the
//! guarded `projects.isolation` setting, the REST routes, the eviction consumer, the identity
//! provider and the start-up passes.
//!
//! * [`SWITCHABLE`] and [`NON_SWITCHABLE`] classify every registered module (a test fails when a
//!   module is in neither): only the switchable ones can be switched per project and must report
//!   adoption before `:activateIsolation`.
//! * [`Registration`] holds what the registrations collected for the registry: the module
//!   adoption reports (`AppBuilder::project_adoption`) and the late-bound cache handle the
//!   eviction consumer is registered with before identity exists.
//! * [`build`] makes the registry once identity exists and registers it as identity's provider.
//! * [`initialize`] runs the idempotent first-project passes (members, currency).

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_db::Db;
use wrapt_events::Events;
use wrapt_graph::Graph;
use wrapt_identity::Identity;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_projects::{
    AutoActivation, CurrencyInit, IdentityUsers, LatePrincipalCache, PrincipalCache, Projects,
    ProjectsConfig, ProjectsDeps,
};
use wrapt_projects_api::{
    CurrencyGuards, FirstProjectCurrencySource, ModuleAdoption, PLATFORM_TABLES, PlatformReadiness,
};
use wrapt_realtime::handshake::{RecheckBus, RecheckTarget};
use wrapt_settings::Settings;

use crate::{AppBuilder, Platform};

/// The modules a project admin may switch off (ADR-0112 decision (b), plan PJ1a decision 10): the
/// module ids of the manifest. Mail is not one of them: its send log follows the CRM (`outreach`,
/// ADR-0112 Appendix A) and the `mail` service is workspace-level, so no module ever reports a
/// `mail` adoption and listing it here made `:activateIsolation` unanswerable.
pub const SWITCHABLE: &[&str] = &[
    #[cfg(feature = "bundled-plugins")]
    "tasks",
    #[cfg(feature = "bundled-plugins")]
    "notes",
    #[cfg(feature = "bundled-plugins")]
    "meetings",
    "threads",
    "loops",
    #[cfg(feature = "bundled-plugins")]
    "boards",
    #[cfg(feature = "bundled-plugins")]
    "campaigns",
    #[cfg(feature = "bundled-plugins")]
    "web",
    #[cfg(feature = "bundled-plugins")]
    "product",
    #[cfg(feature = "bundled-plugins")]
    "revenue",
    #[cfg(feature = "bundled-plugins")]
    "ab",
    #[cfg(feature = "bundled-plugins")]
    "crm",
];

/// The registered modules that are not switchable: the shell (inbox, review queue, comments), the
/// shared analytics implementation (switched through `web` and `product`), the Mail send log,
/// which follows the CRM (`outreach`), and the Directory, a foundation with no per-project switch
/// (ADR-0126 section 1). The `mail` service is workspace-level and registers no module. A
/// registered module in neither list fails the build's test.
pub const NON_SWITCHABLE: &[&str] = &[
    "shell",
    #[cfg(feature = "bundled-plugins")]
    "analytics",
    #[cfg(feature = "bundled-plugins")]
    "outreach",
    #[cfg(feature = "bundled-plugins")]
    "directory",
];

/// The registered modules that store amounts and must register a currency guard before the
/// currency of a project can change (ADR-0112 "Currency"; PJ6 registers the guards).
const AMOUNT_MODULES: &[&str] = &[
    #[cfg(feature = "bundled-plugins")]
    "campaigns",
    #[cfg(feature = "bundled-plugins")]
    "crm",
];

/// What the registrations collect for the registry.
#[derive(Default)]
pub(crate) struct Registration {
    /// The modules' reports to the rollout gate.
    pub(crate) adoptions: Vec<Arc<dyn ModuleAdoption>>,
    /// The cache handle the eviction consumer holds; bound to identity in [`build`].
    pub(crate) cache: LatePrincipalCache,
}

/// Feeds the service's registration items to the builder.
pub(crate) fn register(app: &mut AppBuilder) {
    app.service(wrapt_projects_api::MODULE, wrapt_projects::SCHEMA)
        .migrations(wrapt_projects::migrator_spec())
        .events(wrapt_projects::module_events());
    for (_, spec) in wrapt_projects::setting_specs() {
        app.setting(spec);
    }
    let cache = Arc::new(app.projects.cache.clone());
    app.consumer(wrapt_projects::eviction_consumer(cache));
    app.routes_with(|p| wrapt_projects::routes(Arc::new(p.projects.clone())));
    // The automatic switch to multi-project mode retries hourly until the gate is clear.
    app.job_kind_with(|p| auto_activate_job(p.projects.clone()));
    app.schedule(auto_activate_schedule());
}

/// The module ids of the foundation plugins (ADR-0126): a foundation has no per-project switch.
fn foundation_modules() -> Vec<String> {
    let owners = super::plugins::namespace_owners();
    let mut out = Vec::new();
    for entry in super::plugins::first_party_catalog()
        .entries()
        .filter(|e| e.foundation)
    {
        out.push(entry.id.clone());
        out.extend(
            owners
                .iter()
                .filter(|(_, plugin)| *plugin == entry.id)
                .map(|(module, _)| module.clone()),
        );
    }
    out
}

/// The registry configuration: the gate waits for every switchable module.
fn config() -> ProjectsConfig {
    let list: Vec<String> = SWITCHABLE.iter().map(|m| (*m).to_owned()).collect();
    ProjectsConfig {
        modules: list.clone(),
        switchable: list,
    }
}

/// What this process knows about people: the cached rights, and the open sockets that were let in
/// with them. Both hear of a changed membership and of a module that is switched in a project.
struct KnownPeople {
    identity: Identity,
    recheck: RecheckBus,
}

impl PrincipalCache for KnownPeople {
    fn evict_user(&self, user: UserId) {
        self.identity.evict_projects_for(user);
        self.recheck.notify(RecheckTarget::User(user.as_uuid()));
    }

    fn evict_all(&self) {
        self.identity.evict_projects_all();
        self.recheck.notify(RecheckTarget::All);
    }
}

/// Builds the registry, binds identity to its evictions and registers it as identity's projects
/// provider and as the rollout gate's readiness reporter.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build(
    db: &Db,
    lookup_db: Db,
    clock: Arc<dyn wrapt_core::Clock>,
    events: Events,
    settings: Settings,
    identity: &Identity,
    recheck: RecheckBus,
    graph: Graph,
    registration: Registration,
) -> Projects {
    let Registration { adoptions, cache } = registration;
    let clock_for_readiness = clock.clone();
    let clock_for_roles = clock.clone();
    #[cfg(feature = "bundled-plugins")]
    let clock_for_guards = clock.clone();
    cache.bind(Arc::new(KnownPeople {
        identity: identity.clone(),
        recheck,
    }));
    let projects = Projects::new(
        ProjectsDeps {
            db: db.clone(),
            lookup_db,
            clock,
            events,
            settings,
            cache: Arc::new(cache),
            guards: CurrencyGuards::requiring(AMOUNT_MODULES.iter().copied()),
        },
        config(),
    );
    projects.set_workspace_roles(Arc::new(IdentityUsers::new(
        identity.clone(),
        clock_for_roles,
    )));
    // The modules that store amounts guard a currency change (ADR-0112 "Currency", PJ6 T5).
    #[cfg(feature = "bundled-plugins")]
    projects
        .guards()
        .register(Arc::new(wrapt_crm::CrmCurrencyGuard::new(
            db.clone(),
            clock_for_guards.clone(),
        )));
    #[cfg(feature = "bundled-plugins")]
    projects
        .guards()
        .register(Arc::new(wrapt_campaigns::CampaignsCurrencyGuard::new(
            db.clone(),
            clock_for_guards,
        )));
    for adoption in adoptions {
        projects.register_adoption(adoption);
    }
    projects.set_foundations(foundation_modules());
    projects.set_platform_readiness(Arc::new(PlatformTables {
        db: db.clone(),
        search: wrapt_search::ProjectSync::new(db.clone(), graph.clone()),
        activity: wrapt_events::project_backfill::ActivityProjectBackfill::new(
            db.clone(),
            graph_project_lookup(db.clone(), graph.clone()),
        ),
        inbox: wrapt_shell::InboxProjectBackfill::new(db.clone(), graph.clone()),
        proposals: wrapt_shell::ProposalProjectBackfill::new(db.clone(), graph.clone()),
        graph,
        clock: clock_for_readiness,
    }));
    identity.set_projects_provider(Arc::new(projects.clone()));
    projects
}

/// The projects of graph entities for the events crate's activity backfill (which cannot read the
/// graph): `Graph::projects_of` in a short transaction of its own.
pub(crate) fn graph_project_lookup(
    db: Db,
    graph: Graph,
) -> wrapt_events::project_backfill::ProjectLookup {
    Arc::new(move |cx, ids| {
        let (db, graph) = (db.clone(), graph.clone());
        Box::pin(async move {
            let mut tx = wrapt_db::Tx::begin(&db, wrapt_graph::SCHEMA, cx)
                .await
                .map_err(|e| e.to_string())?;
            let out = graph.projects_of(&mut tx, ids).await;
            let _ = tx.rollback().await;
            out.map_err(|e| e.to_string())
        })
    })
}

/// Gives the `graph.entity` rows of retired modules (Samples) the first project: no live module's
/// backfill ever stamps them. Idempotent; returns the rows stamped.
pub(crate) async fn stamp_retired_entities(platform: &Platform) -> Result<u64, String> {
    let cx = Ctx::system("projects.retired_entities", platform.clock.clone());
    platform
        .graph
        .backfill_retired_project(&platform.db, &cx, wrapt_projects_api::DEFAULT_PROJECT_ID)
        .await
        .map_err(|e| e.to_string())
}

/// The platform tables' readiness (ADR-0112 "Rollout gate", PJ1b plan decision 16):
///
/// * `graph.entity`: no entity has a null project;
/// * `search.document`: no document's copy differs from its graph entity's project
///   ([`wrapt_search::ProjectSync::mismatches`]), so a copy made before a module's own graph
///   backfill is caught and the gate re-runs the check every time;
/// * `events.activity` and `shell.inbox_item`: no row whose subject has a project still has a null
///   copy (rows about workspace-level subjects are legitimately null);
/// * `identity.agent_grant`: done once the column exists (personal grants are legitimately null and
///   nothing legacy needs binding);
/// * `shell.proposal`: no proposal has a null `project_id`, and no subjectless review Inbox item
///   still waits for its proposal's project ([`wrapt_shell::ProposalProjectBackfill::remaining`]).
struct PlatformTables {
    db: Db,
    graph: Graph,
    search: wrapt_search::ProjectSync,
    activity: wrapt_events::project_backfill::ActivityProjectBackfill,
    inbox: wrapt_shell::InboxProjectBackfill,
    proposals: wrapt_shell::ProposalProjectBackfill,
    clock: Arc<dyn wrapt_core::Clock>,
}

impl PlatformTables {
    /// Whether `schema.table` has a `project_id` column, read from the catalogue (no privileges on
    /// the table or its schema are needed).
    async fn has_project_column(
        &self,
        cx: &Ctx,
        schema: &str,
        table: &str,
    ) -> Result<bool, String> {
        let mut tx = wrapt_db::Tx::begin(&self.db, wrapt_projects::SCHEMA, cx)
            .await
            .map_err(|e| e.to_string())?;
        let found = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_attribute a \
               JOIN pg_class c ON c.oid = a.attrelid \
               JOIN pg_namespace n ON n.oid = c.relnamespace \
              WHERE n.nspname = $1 AND c.relname = $2 AND a.attname = 'project_id' \
                AND NOT a.attisdropped)",
        )
        .bind(schema)
        .bind(table)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string());
        let _ = tx.rollback().await;
        found
    }
}

#[async_trait]
impl PlatformReadiness for PlatformTables {
    async fn not_ready(&self) -> Result<Vec<String>, String> {
        let cx = Ctx::system("projects.readiness", self.clock.clone());
        let mut out = Vec::new();
        for table in PLATFORM_TABLES {
            let done = match *table {
                "graph.entity" => {
                    self.graph
                        .count_unscoped(&self.db, &cx)
                        .await
                        .map_err(|e| e.to_string())?
                        == 0
                }
                "search.document" => {
                    self.search
                        .mismatches(&cx)
                        .await
                        .map_err(|e| e.to_string())?
                        == 0
                }
                "events.activity" => self.activity.remaining(&cx).await? == 0,
                "shell.inbox_item" => self.inbox.remaining(&cx).await? == 0,
                "identity.agent_grant" => {
                    self.has_project_column(&cx, "identity", "agent_grant")
                        .await?
                }
                "shell.proposal" => self.proposals.remaining(&cx).await? == 0,
                _ => false,
            };
            if !done {
                out.push((*table).to_owned());
            }
        }
        Ok(out)
    }
}

/// Campaigns' stored currency and whether the CRM holds amounts, read through their public
/// surfaces: Campaigns' runtime setting `campaigns.currency` and the CRM's stored-amounts check.
#[cfg(feature = "bundled-plugins")]
struct CurrencySource<'a> {
    platform: &'a Platform,
}

#[cfg(feature = "bundled-plugins")]
#[async_trait]
impl FirstProjectCurrencySource for CurrencySource<'_> {
    async fn campaigns_currency(&self) -> Result<Option<String>, String> {
        Ok(Some(self.platform.settings.get(&wrapt_campaigns::CURRENCY)))
    }

    async fn crm_holds_amounts(&self) -> Result<bool, String> {
        // Whether or not the CRM is switched on: its amounts are stored either way (ADR-0112).
        crate::modules::crm::stored_amounts(self.platform)
            .holds_amounts()
            .await
            .map_err(|e| e.to_string())
    }
}

/// A build without the plugins that store amounts: the first project keeps the default currency.
#[cfg(not(feature = "bundled-plugins"))]
struct NoAmounts;

#[cfg(not(feature = "bundled-plugins"))]
#[async_trait]
impl FirstProjectCurrencySource for NoAmounts {
    async fn campaigns_currency(&self) -> Result<Option<String>, String> {
        Ok(None)
    }

    async fn crm_holds_amounts(&self) -> Result<bool, String> {
        Ok(false)
    }
}

/// Runs the first-project passes (plan PJ1a decision 7): members of Default, then its currency.
/// Both are idempotent and safe to run in every process on every start.
///
/// # Errors
/// A message naming the failure; stored CRM amounts before the first project's currency was
/// initialized stop start-up.
pub(crate) async fn initialize(platform: &Platform) -> Result<(), String> {
    // The currency check reads Campaigns' stored value, so the persisted settings load first: the
    // snapshot of a fresh process holds only the registered defaults.
    platform
        .settings
        .load()
        .await
        .map_err(|e| format!("cannot load the persisted settings: {e}"))?;
    let cx = Ctx::system("projects.startup", platform.clock.clone());
    let users = IdentityUsers::new(platform.identity.clone(), platform.clock.clone());
    platform
        .projects
        .ensure_default_members(&cx, &users)
        .await
        .map_err(|e| format!("cannot initialize the members of the first project: {e}"))?;
    #[cfg(feature = "bundled-plugins")]
    let amounts = CurrencySource { platform };
    #[cfg(not(feature = "bundled-plugins"))]
    let amounts = NoAmounts;
    match platform
        .projects
        .initialize_first_project_currency(&cx, &amounts)
        .await
    {
        Ok(CurrencyInit::AlreadyDone | CurrencyInit::Initialized { .. }) => {}
        Err(e) => {
            return Err(format!(
                "cannot initialize the currency of the first project: {e}"
            ));
        }
    }
    // The entities a retired module left behind belong to the first project (ADR-0003).
    stamp_retired_entities(platform)
        .await
        .map_err(|e| format!("cannot give the retired modules' entities a project: {e}"))?;
    Ok(())
}

/// Switches `projects.isolation` on when every module and platform table is ready (the plan
/// `projects-default-on`): safe to repeat, and a no-op once it is on. Not ready is an outcome, not
/// an error; the items are logged at info.
///
/// # Errors
/// A message naming a settings, database or audit failure; callers log it and carry on.
pub async fn activate_when_ready(platform: &Platform) -> Result<AutoActivation, String> {
    let cx = Ctx::system("projects.auto_activate", platform.clock.clone());
    let outcome = platform
        .projects
        .auto_activate_isolation(&cx)
        .await
        .map_err(|e| format!("cannot switch projects isolation on: {e}"))?;
    log_outcome(&outcome);
    Ok(outcome)
}

fn log_outcome(outcome: &AutoActivation) {
    match outcome {
        AutoActivation::NotReady(items) => {
            tracing::info!(items = ?items, "projects isolation waits for these items");
        }
        AutoActivation::Activated => tracing::info!("projects isolation switched on"),
        AutoActivation::AlreadyOn => {}
    }
}

/// The job kind and the schedule's name.
const AUTO_ACTIVATE_KIND: &str = "projects.auto_activate";

/// One pass of the `projects.auto_activate` job: every outcome is success (not ready retries at
/// the next fire).
///
/// # Errors
/// A message naming a settings, database or audit failure.
pub async fn auto_activate_job_pass(
    projects: &wrapt_projects::Projects,
    cx: &Ctx,
) -> Result<(), String> {
    let outcome = projects
        .auto_activate_isolation(cx)
        .await
        .map_err(|e| e.to_string())?;
    log_outcome(&outcome);
    Ok(())
}

struct AutoActivateHandler {
    projects: wrapt_projects::Projects,
}

impl JobHandler for AutoActivateHandler {
    fn run<'a>(
        &'a self,
        cx: &'a JobCtx,
    ) -> futures_core::future::BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            auto_activate_job_pass(&self.projects, cx.cx())
                .await
                .map_err(JobError::retryable)
        })
    }
}

fn auto_activate_job(projects: wrapt_projects::Projects) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: AUTO_ACTIVATE_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: std::time::Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(AutoActivateHandler { projects }),
    )
}

/// Hourly at minute 17 UTC; a missed fire runs once, a running pass is not doubled.
fn auto_activate_schedule() -> StaticSchedule {
    StaticSchedule {
        name: AUTO_ACTIVATE_KIND,
        cron: "17 * * * *",
        timezone: "UTC",
        kind: AUTO_ACTIVATE_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ids the registrations made, with the platform's and services'.
    fn registered() -> Vec<String> {
        let mut app = AppBuilder::new();
        crate::platform::register(&mut app);
        super::super::register_all(&mut app);
        crate::modules::register_all(&mut app);
        app.modules.iter().map(|m| m.id.clone()).collect()
    }

    /// The registered modules that are in neither list.
    fn unclassified(ids: &[String]) -> Vec<String> {
        ids.iter()
            .filter(|id| {
                !SWITCHABLE.contains(&id.as_str()) && !NON_SWITCHABLE.contains(&id.as_str())
            })
            .cloned()
            .collect()
    }

    #[test]
    fn every_registered_module_is_switchable_or_explicitly_not() {
        let ids = registered();
        #[cfg(feature = "bundled-plugins")]
        assert!(ids.len() >= 14, "the adapters registered: {ids:?}");
        #[cfg(not(feature = "bundled-plugins"))]
        assert_eq!(ids, ["threads", "loops", "shell"]);
        assert_eq!(unclassified(&ids), Vec::<String>::new());
    }

    #[test]
    fn a_new_module_in_neither_list_fails_the_check() {
        let mut ids = registered();
        ids.push("newmod".to_owned());
        assert_eq!(unclassified(&ids), vec!["newmod".to_owned()]);
    }

    #[test]
    fn the_lists_are_disjoint_and_name_real_modules() {
        for m in SWITCHABLE {
            assert!(!NON_SWITCHABLE.contains(m), "{m} is in both lists");
        }
        let ids = registered();
        // Every switchable module is a registered module: a phantom key can never report adoption.
        for m in SWITCHABLE {
            assert!(
                ids.iter().any(|id| id == m),
                "{m} is not a registered module"
            );
        }
        for m in NON_SWITCHABLE {
            assert!(
                ids.iter().any(|id| id == m),
                "{m} is not a registered module"
            );
        }
    }

    #[test]
    fn modules_default_to_per_project_scope() {
        let mut app = AppBuilder::new();
        crate::platform::register(&mut app);
        super::super::register_all(&mut app);
        crate::modules::register_all(&mut app);
        assert!(
            app.modules
                .iter()
                .all(|m| m.project_scope == wrapt_core::principal::ProjectScope::PerProject)
        );
    }

    #[test]
    fn project_scope_applies_to_the_module_registered_last() {
        use wrapt_core::principal::ProjectScope;
        let mut app = AppBuilder::new();
        app.module("alpha", wrapt_db::Schema::new("alpha"))
            .project_scope(ProjectScope::Optional);
        app.module("beta", wrapt_db::Schema::new("beta"));
        assert_eq!(app.modules[0].project_scope, ProjectScope::Optional);
        assert_eq!(app.modules[1].project_scope, ProjectScope::PerProject);
        assert!(app.problems.is_empty());
        let mut empty = AppBuilder::new();
        empty.project_scope(ProjectScope::Optional);
        assert_eq!(empty.problems.len(), 1);
    }
}
