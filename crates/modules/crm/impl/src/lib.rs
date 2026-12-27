//! CRM registration items (ADR-0002, ADR-0080). The composition root owns the adapter;
//! repository and service code stay private to this crate.
//!
//! Group A: schema, graph prefixes, events, settings, the registry source and the late-bound
//! dependency cells. Group B: the service for pipelines, companies, deals, persons and
//! provenance, with their REST routes. Later groups add the next action, matching, the Meetings
//! feed and the timeline.
#![warn(missing_docs)]

mod adoption;
mod apply;
mod backfill;
mod comment_policy;
mod csv;
mod currency_guard;
mod demo;
mod directory;
mod events;
mod fence;
mod fields;
mod http;
mod inbox;
mod jobs;
mod late;
pub mod matching;
mod mcp;
mod pii;
mod price_backfill;
mod price_consumer;
mod pricing;
mod privacy_entry;
pub mod privacy_subject;
mod projects_consumer;
mod purge_plugin;
mod repo;
pub mod retention_logs;
mod search;
mod seed;
mod service;
mod settings;
mod signals;
mod source;
mod tasks_consumer;
mod timeline_consumer;
mod views;
mod web;

pub use adoption::CrmAdoption;
pub use apply::{CLOSE_KIND, CREATE_KIND, FIELD_KIND, MERGE_KIND, apply_handlers};
pub use backfill::{
    BATCH as PROJECT_BACKFILL_BATCH, CrmProjectBackfill, PROJECT_BACKFILL_KIND,
    Progress as ProjectBackfillProgress, project_backfill_job, project_backfill_schedule,
};
pub use comment_policy::comment_policies;
pub use currency_guard::CrmCurrencyGuard;
pub use demo::{DemoRemoval, apply_demo, demo_status, remove_demo};
pub use directory::adopt::{
    ADOPT_CONSUMER, ADOPT_RECONCILE_KIND, CrmDirectoryAdopt, DirectoryAdoptProgress,
    directory_adopt_consumer, directory_adopt_reconcile_job, directory_adopt_reconcile_schedule,
    request_directory_adopt,
};
pub use directory::backfill::{
    BATCH as DIRECTORY_BACKFILL_BATCH, CrmDirectoryBackfill, DIRECTORY_BACKFILL_KIND,
    DirectoryBackfillProgress, directory_backfill_job, directory_backfill_schedule,
};
pub use directory::merged::{
    CrmDirectoryMerged, DirectoryMergedProgress, MERGED_CONSUMER, MERGED_RECONCILE_KIND,
    directory_merged_consumer, directory_merged_reconcile_job, directory_merged_reconcile_schedule,
    request_directory_merged,
};
pub use directory::source::{erased_ledger, erased_ledger_in, mirror_source};
pub use directory::unmerged::{
    CrmDirectoryUnmerged, DirectoryUnmergedProgress, UNMERGED_CONSUMER, UNMERGED_RECONCILE_KIND,
    directory_unmerged_consumer, directory_unmerged_reconcile_job,
    directory_unmerged_reconcile_schedule, request_directory_unmerged,
};
pub use fence::{clear_purge_fence, clear_purge_fence_before};
pub use inbox::{
    DEAL_ASSIGNED, NO_NEXT_ACTION, SIGNAL, SIGNAL_FOLDED, condition_checks, inbox_describers,
    inbox_types,
};
pub use jobs::{
    BACKFILL_COMPANY, COMPLETE_TASK, HOUSEKEEPING, HYGIENE, RECONCILE, SIGNAL_DELIVER,
    SIGNAL_RESOLVE, SIGNALS_DAILY, SIGNALS_RECONCILE, backfill_company_job, complete_task_job,
    housekeeping_job, housekeeping_schedule, hygiene_job, hygiene_schedule, reconcile_job,
    reconcile_schedule, signal_deliver_job, signal_resolve_job, signals_daily_job,
    signals_daily_schedule, signals_reconcile_job, signals_reconcile_schedule,
};
pub use late::{Late, LateCrm};
pub use mcp::mcp_tools;
pub use price_backfill::{
    DEAL_PRICE_SOURCE_BACKFILL_KIND, DealPriceSourceBackfill, DealPriceSourceProgress,
    deal_price_source_backfill_job, deal_price_source_backfill_schedule,
};
pub use price_consumer::{PRICES_CONSUMER, prices_consumer};
pub use privacy_entry::{CrmPrivacyHandler, PERSON_TRASH_RULE, TRASH_RULE, privacy_entry};
pub use projects_consumer::{PROJECTS_CONSUMER, projects_consumer};
pub use purge_plugin::CrmPluginPurge;
#[doc(hidden)]
pub use purge_plugin::DELETE_ORDER;
pub use search::{search_facets, search_provider};
pub use seed::seed;
pub use settings::{ENABLED, PERSON_RETENTION_MONTHS, WEB_LEAD_SOURCE, settings};
pub use tasks_consumer::{TASKS_CONSUMER, tasks_consumer};
pub use timeline_consumer::{TIMELINE_CONSUMER, timeline_consumer};

use std::sync::Arc;

use wrapt_core::time::Clock;
use wrapt_crm_api::{
    CompanyAccountLinkedV1, CompanyAccountUnlinkedV1, CompanyCreatedV1, CompanyDeletedV1,
    CompanyDomainAddedV1, CompanyDomainRemovedV1, CompanyHiddenV1, CompanyMergedV1,
    CompanyRestoredV1, CompanyUpdatedV1, DEAL, DealClosedV1, DealCreatedV1, DealDeletedV1,
    DealNextActionChangedV1, DealNextActionMissingV1, DealOwnerChangedV1, DealReopenedV1,
    DealRestoredV1, DealStageChangedV1, DealUpdatedV1, MODULE, PersonCreatedV1, PersonMergedV1,
    PersonTouchRecordedV1, PersonUpdatedV1, SignalAcknowledgedV1, SignalFiredV1,
};
use wrapt_db::{Db, Schema, migrate::MigratorSpec};
use wrapt_events::{Emitter, EventSpec, Events, ModuleEvents};
use wrapt_graph::{Graph, LinkKindSpec, ModuleGraph, PrefixSpec, RegistrySource};
use wrapt_http::ApiRouter;
use wrapt_identity::Identity;
use wrapt_settings::Settings;
use wrapt_tasks_api::TasksService;

/// The schema owned by this crate.
pub const SCHEMA: Schema = Schema::new("crm");
/// Embedded forward-only migrations, including seeds and derived grants.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registers the migrator with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The list registries and select lists, for plan tests of the statements they compile to
/// (performance plan PF1).
#[doc(hidden)]
pub mod plan_testing {
    /// The company registry the list endpoint compiles against.
    #[must_use]
    pub fn companies() -> &'static wrapt_http::query::FieldRegistry {
        crate::fields::companies()
    }

    /// The person registry the list endpoint compiles against.
    #[must_use]
    pub fn people() -> &'static wrapt_http::query::FieldRegistry {
        crate::fields::people()
    }

    /// The columns the company list selects.
    pub const COMPANY_SELECT: &str = crate::fields::COMPANY_SELECT;

    /// The columns the person list selects.
    pub const PERSON_SELECT: &str = crate::fields::PERSON_SELECT;
}

/// Collection reads of the CRM by project, for the tests of the project term and the `project`
/// parameter (ADR-0112, PJ6 T4): they run the same service calls as the list routes.
#[doc(hidden)]
pub mod project_testing {
    use wrapt_core::Ctx;
    use wrapt_core::query::QueryRequest;
    use wrapt_http::query::QueryResult;

    use crate::CrmDeps;
    use crate::service::Service;

    fn keys<T, F: Fn(&T) -> String>(r: QueryResult<T>, key: F) -> Vec<String> {
        match r {
            QueryResult::Page(p) => p.items.iter().map(key).collect(),
            QueryResult::Grouped(g) => g
                .groups
                .iter()
                .flat_map(|g| g.items.iter().map(&key))
                .collect(),
        }
    }

    fn failed(e: &wrapt_http::ApiError) -> (u16, String) {
        (e.status(), e.problem().code.as_str().to_owned())
    }

    /// The keys of the companies `cx` reads in `project` (`None`: the caller's own choice).
    ///
    /// # Errors
    /// The problem's status and code.
    pub async fn companies(
        deps: CrmDeps,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<String>, (u16, String)> {
        let s = Service::new(deps).in_project(project.map(str::to_owned));
        s.list_companies(cx, QueryRequest::default(), None)
            .await
            .map(|r| keys(r, |c| c.key.clone()))
            .map_err(|e| failed(&e))
    }

    /// The keys of the deals `cx` reads in `project`.
    ///
    /// # Errors
    /// The problem's status and code.
    pub async fn deals(
        deps: CrmDeps,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<String>, (u16, String)> {
        let s = Service::new(deps).in_project(project.map(str::to_owned));
        s.list_deals(cx, QueryRequest::default())
            .await
            .map(|r| keys(r, |c| c.deal.clone()))
            .map_err(|e| failed(&e))
    }

    /// The keys of the people `cx` reads in `project`.
    ///
    /// # Errors
    /// The problem's status and code.
    pub async fn people(
        deps: CrmDeps,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<String>, (u16, String)> {
        let s = Service::new(deps).in_project(project.map(str::to_owned));
        s.list_people(cx, QueryRequest::default())
            .await
            .map(|r| keys(r, |c| c.key.clone()))
            .map_err(|e| failed(&e))
    }

    /// The signal rules `cx` administers in `project`, as (key, version) pairs.
    ///
    /// # Errors
    /// The CRM error as text.
    pub async fn signal_rules(
        deps: CrmDeps,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let s = Service::new(deps).in_project(project.map(str::to_owned));
        s.list_signal_rules(cx)
            .await
            .map(|r| r.iter().map(|r| r.key.as_str().to_owned()).collect())
            .map_err(|e| wrapt_crm_api::CrmError::from(e).to_string())
    }

    /// Switches the rule `key` off in `project`.
    ///
    /// # Errors
    /// The CRM error.
    pub async fn disable_signal_rule(
        deps: CrmDeps,
        cx: &Ctx,
        project: Option<&str>,
        key: wrapt_crm_api::SignalRuleKey,
    ) -> Result<(), wrapt_crm_api::CrmError> {
        let s = Service::new(deps).in_project(project.map(str::to_owned));
        let patch = wrapt_crm_api::PatchSignalRule {
            enabled: Some(false),
            ..Default::default()
        };
        s.patch_signal_rule(cx, key, patch, None)
            .await
            .map(|_| ())
            .map_err(wrapt_crm_api::CrmError::from)
    }

    /// The CSV export of `entity` as `cx` reads it in `project`.
    ///
    /// # Errors
    /// The CRM error as text.
    pub async fn export(
        deps: CrmDeps,
        cx: &Ctx,
        project: Option<&str>,
        entity: wrapt_crm_api::ExportEntity,
    ) -> Result<String, String> {
        let s = Service::new(deps).in_project(project.map(str::to_owned));
        s.export_in(cx, entity)
            .await
            .map_err(|e| wrapt_crm_api::CrmError::from(e).to_string())
    }
}

/// The deal prefix and the CRM-owned link kinds. The person and company prefixes belong to the
/// Directory since release R2 (DR5b, ADR-0126 section 15): `wrapt_directory::module_graph` registers
/// them with the routes and entity types the CRM registered, and the link kinds below still name
/// them as endpoints. `deal_of` and `works_at` are CRM links between a deal or a person and a
/// company. `attached`, `mentions` and `created_from` are platform kinds. All prefixes are
/// `autodetect: false` (ADR-0008): short tokens such as `C-1` occur in prose. A registry that
/// contains this module needs the Directory's too (the link kinds' allowed prefixes).
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[PrefixSpec {
            prefix: DEAL,
            module: MODULE,
            entity_type: "deal",
            children: &[],
            autodetect: false,
            route: "/crm/deals/{key}",
            previous_owner: None,
        }],
        namespaces: &[],
        link_kinds: &[
            LinkKindSpec {
                kind: "deal_of",
                label: "deal of",
                inverse_label: "has deal",
                symmetric: false,
                allowed_from: Some(&["D"]),
                allowed_to: Some(&["C"]),
            },
            LinkKindSpec {
                kind: "works_at",
                label: "works at",
                inverse_label: "employs",
                symmetric: false,
                allowed_from: Some(&["P"]),
                allowed_to: Some(&["C"]),
            },
        ],
    }
}

/// Every D12 event, version 1. Activity: one entry per write (`*.created`, `*.updated`,
/// `company.deleted|restored`); the rest are consumer signals emitted beside it.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new("crm.company.created")
                .version::<CompanyCreatedV1>(1)
                .activity(),
            EventSpec::new("crm.company.updated")
                .version::<CompanyUpdatedV1>(1)
                .activity(),
            EventSpec::new("crm.company.hidden").version::<CompanyHiddenV1>(1),
            EventSpec::new("crm.company.deleted")
                .version::<CompanyDeletedV1>(1)
                .activity(),
            EventSpec::new("crm.company.restored")
                .version::<CompanyRestoredV1>(1)
                .activity(),
            EventSpec::new("crm.company.merged")
                .version::<CompanyMergedV1>(1)
                .activity(),
            EventSpec::new("crm.company.domain_added").version::<CompanyDomainAddedV1>(1),
            EventSpec::new("crm.company.domain_removed").version::<CompanyDomainRemovedV1>(1),
            EventSpec::new("crm.person.created")
                .version::<PersonCreatedV1>(1)
                .activity(),
            EventSpec::new("crm.person.updated")
                .version::<PersonUpdatedV1>(1)
                .activity(),
            EventSpec::new("crm.person.merged")
                .version::<PersonMergedV1>(1)
                .activity(),
            EventSpec::new("crm.deal.created")
                .version::<DealCreatedV1>(1)
                .activity(),
            EventSpec::new("crm.deal.updated")
                .version::<DealUpdatedV1>(1)
                .activity(),
            EventSpec::new("crm.deal.stage_changed").version::<DealStageChangedV1>(1),
            EventSpec::new("crm.deal.owner_changed").version::<DealOwnerChangedV1>(1),
            EventSpec::new("crm.deal.closed").version::<DealClosedV1>(1),
            EventSpec::new("crm.deal.reopened").version::<DealReopenedV1>(1),
            EventSpec::new("crm.deal.deleted").version::<DealDeletedV1>(1),
            EventSpec::new("crm.deal.restored").version::<DealRestoredV1>(1),
            EventSpec::new("crm.deal.next_action_changed").version::<DealNextActionChangedV1>(1),
            EventSpec::new("crm.deal.next_action_missing").version::<DealNextActionMissingV1>(1),
            // Not an activity entry: a revenue signal's event must reveal nothing (CC5 D7).
            EventSpec::new("crm.signal.fired").version::<SignalFiredV1>(1),
            EventSpec::new("crm.signal.acknowledged")
                .version::<SignalAcknowledgedV1>(1)
                .activity(),
            // Not an activity entry: the payload carries the visitor's own words (ADR-0019).
            EventSpec::new("crm.person.touch_recorded").version::<PersonTouchRecordedV1>(1),
            EventSpec::new("crm.company_account.linked")
                .version::<CompanyAccountLinkedV1>(1)
                .activity(),
            EventSpec::new("crm.company_account.unlinked")
                .version::<CompanyAccountUnlinkedV1>(1)
                .activity(),
        ],
        describer: Some(Arc::new(events::CrmDescriber)),
    }
}

/// Platform handles needed by the CRM; contains no composition-root dependency.
#[derive(Clone)]
pub struct CrmDeps {
    /// Application pool.
    pub db: Db,
    /// Graph handle, including its outbox sink.
    pub graph: Graph,
    /// Events emitted inside CRM transactions.
    pub events: Events,
    /// User lookup.
    pub identity: Identity,
    /// The Tasks service (C1), for next actions. Optional (ADR-0115, PL7-0): `None` while Tasks
    /// is not enabled. Setting a next action then answers `Unavailable` and writes nothing; the
    /// completion job waits (snoozes) and the `crm.tasks` consumer is held by the composition.
    pub tasks: wrapt_plugins_api::Optional<dyn TasksService>,
    /// The Directory's write handle for the CRM (ADR-0126): every path that writes a base row
    /// copies it into the Directory in the same transaction. The CRM requires the Directory, so
    /// the handle is always present.
    pub directory: Arc<dyn wrapt_directory_api::DirectoryWrites>,
    /// The jobs registry, bound after composition; durable completion enqueues through it.
    pub jobs: wrapt_jobs::LateJobs,
    /// The shell's Inbox service, bound by the shell adapter; company suggestions raise through it.
    pub inbox: Late<dyn wrapt_shell_api::InboxService>,
    /// The shell's proposal service, bound by the shell adapter; agent writes that need review
    /// go through it.
    pub gate: Late<dyn wrapt_shell_api::ProposalService>,
    /// The Revenue price catalog (ADR-0111), bound by the composition root; the picker, linking
    /// and the price consumer read it, the board never does. Unbound reads are unavailable.
    pub revenue: Late<dyn wrapt_revenue_api::RevenueCatalog>,
    /// Runtime values and kill switch.
    pub settings: Settings,
    /// The clock all operations and jobs use.
    pub clock: Arc<dyn Clock>,
    /// The providers the nightly restatement and the 90-day back-fill read from (CC5 D12). Empty
    /// until Web and Product register theirs; the composition root fills it.
    pub signal_sources: wrapt_crm_api::SignalSources,
    /// The projects registry's lookup (ADR-0112), for the `project` parameter. `None` only in a
    /// build that has no registry: a request that names a project is then `unavailable`.
    pub projects: Option<Arc<dyn wrapt_projects_api::ProjectDirectory>>,
    /// Whether the CRM plugin is enabled right now (ADR-0115, PL7 CRM). Every public CRM handle
    /// (the service, the feeds, the exports, the Web ports) answers `Disabled` while it says no;
    /// privacy, erasure and the currency guard read the retained rows regardless. The composition
    /// root passes the plugin gate; unit tests pass [`wrapt_plugins_api::AlwaysOn`].
    pub availability: Arc<dyn wrapt_plugins_api::ModuleProbe>,
}

impl std::fmt::Debug for CrmDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrmDeps").finish_non_exhaustive()
    }
}

/// The module's authoritative registry rows for the graph consistency job.
#[must_use]
pub fn registry_source(db: Db) -> Arc<dyn RegistrySource> {
    Arc::new(source::CrmSource::new(db))
}

/// The authorized CRM service over the module's platform handles.
#[must_use]
pub fn service(deps: CrmDeps) -> Arc<dyn wrapt_crm_api::CrmService> {
    service::service(deps)
}

/// Deletes the person `person` (a key such as `P-3`) as the revert of a proposed contact does:
/// the row goes to the trash and, unless another plugin still asserts the person in the
/// Directory, so does the graph entity (release R2, ADR-0126 section 10).
///
/// # Errors
/// [`wrapt_crm_api::CrmError`]: not found, disabled, forbidden or conflict (the person still
/// has an affiliation).
pub async fn delete_created_person(
    deps: CrmDeps,
    cx: &wrapt_core::Ctx,
    person: &str,
) -> Result<(), wrapt_crm_api::CrmError> {
    service::Service::new(deps)
        .delete_created_person_in(cx, person)
        .await
        .map_err(Into::into)
}

/// Whether any deal stores an amount, independent of the module's kill switch, for the projects
/// registry's first-project start-up check (ADR-0112, ADR-0111 CP3b).
#[must_use]
pub fn stored_amounts(deps: CrmDeps) -> Arc<dyn wrapt_crm_api::CrmStoredAmounts> {
    Arc::new(service::pipelines::StoredAmounts::new(deps))
}

/// The CRM side of the Meetings feed (C6): typed meeting facts become timeline items and complete
/// `meeting` next actions. Meetings maps its own events to [`MeetingFact`](wrapt_crm_api::MeetingFact).
#[must_use]
pub fn meeting_feed(deps: CrmDeps) -> Arc<dyn wrapt_crm_api::MeetingFeed> {
    Arc::new(service::Service::new(deps))
}

/// Runs the company summary refresh for `companies` inside `tx`. Only for the statement-count
/// and equality tests of the summary (performance plan, audit P11); no product code calls it.
#[doc(hidden)]
pub async fn refresh_summaries_for_tests(
    deps: CrmDeps,
    tx: &mut wrapt_db::Tx,
    companies: &[uuid::Uuid],
) -> Result<(), String> {
    service::Service::new(deps)
        .refresh_summaries(tx, companies)
        .await
        .map_err(|e| format!("{e:?}"))
}

/// The CRM side of the mail feed (ML1b): a mail sent from Wrapt becomes an `email.sent` timeline
/// item on each company it concerns. Outreach maps `integrations.action.executed` to
/// [`MailFact`](wrapt_crm_api::MailFact).
#[must_use]
pub fn mail_feed(deps: CrmDeps) -> Arc<dyn wrapt_crm_api::MailFeed> {
    Arc::new(service::Service::new(deps))
}

/// The CRM side of the signals feed (C5): typed company facts from Web, Product, Revenue and A/B
/// become timeline items and the company summary. Each provider maps its own events to
/// [`CompanyFact`](wrapt_crm_api::CompanyFact).
#[must_use]
pub fn signal_feed(deps: CrmDeps) -> Arc<dyn wrapt_crm_api::SignalFeed> {
    Arc::new(service::Service::new(deps))
}

/// The CRM's privacy handler (C15): find, export, erase and the non-destructive expiry. Every
/// method runs as the system actor; SV7's privacy service registers it.
#[must_use]
pub fn privacy(deps: CrmDeps) -> Arc<dyn wrapt_crm_api::CrmPrivacy> {
    Arc::new(service::privacy::Privacy::new(service::Service::new(deps)))
}

/// The CRM's system-only exports for the Analytics sync (D14 to D16). `email_pepper` is the
/// shared pepper of the email keys; without one `person_email_keys` returns no rows.
#[must_use]
pub fn exports(deps: CrmDeps, email_pepper: Option<Vec<u8>>) -> Arc<dyn wrapt_crm_api::CrmExports> {
    service::exports::Exports::build(deps, email_pepper)
}

/// The company directory Web uses to name companies under the CRM's visibility (DT5c D7).
#[must_use]
pub fn company_directory(deps: CrmDeps) -> Arc<dyn wrapt_crm_api::CompanyDirectory> {
    web::company_directory(deps)
}

/// The intake of identified visitors (DT5c D7, ADR-0082 "Callers": Web).
#[must_use]
pub fn web_intake(deps: CrmDeps) -> Arc<dyn wrapt_crm_api::WebIntake> {
    web::web_intake(deps)
}

/// The CRM routes, mounted at `/api/v1`.
#[must_use]
pub fn routes(deps: CrmDeps) -> ApiRouter {
    http::routes(service::Service::new(deps))
}
