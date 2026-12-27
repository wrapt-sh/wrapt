//! `wrapt-outreach`: the Outreach ("Mail") module (ADR-0110, PRD-13).
//!
//! This crate exports only **registration items**, typed by platform crates, and the service
//! constructor; the root-owned adapter `crates/apps/app/src/modules/outreach.rs` feeds them to
//! the builder. Repository and service code stay private to the crate.
//!
//! Task T1 (scaffold): the schema, the graph prefix `MD`, the settings gate, the privacy entry
//! and handler, the apply ledger, and the empty-but-registered apply handlers, MCP tools and
//! routes. The send service, the apply handler, the drafts, the consumers and the sweeper follow
//! in the later tasks of the lane.
#![warn(missing_docs)]

mod apply;
mod backfill;
mod draft_consumer;
mod fence;
mod http;
mod jobs;
mod late;
mod mail_log;
mod mcp;
mod privacy;
mod purge_plugin;
mod repo;
mod service;
mod settings;
mod source;
#[doc(hidden)]
pub mod testkit;

pub use apply::apply_handlers;
pub use backfill::{
    BATCH as PROJECT_BACKFILL_BATCH, OutreachProjectBackfill, PROJECT_BACKFILL_KIND,
    Progress as ProjectBackfillProgress, project_backfill_job, project_backfill_schedule,
};
pub use draft_consumer::{DRAFT_CLOSED_CONSUMER, draft_consumer};
pub use fence::clear_purge_fence_before;
pub use jobs::{SWEEP, sweep_job, sweep_schedule};
pub use late::{Late, LateOutreach};
pub use mail_log::{MAIL_LOG_CONSUMER, mail_log_consumer};
pub use mcp::mcp_tools;
pub use privacy::{DRAFT_RULE, OutreachPrivacy, PRIVACY_MODULE, SEND_REQUEST_RULE, privacy_entry};
pub use purge_plugin::{DELETE_ORDER, HeldEntities, MailPluginPurge};
pub use settings::{ENABLED, settings};

use std::sync::Arc;

use wrapt_core::time::Clock;
use wrapt_db::{Db, Schema, migrate::MigratorSpec};
use wrapt_events::Events;
use wrapt_graph::{Graph, ModuleGraph, PrefixSpec};
use wrapt_identity::Identity;
use wrapt_outreach_api::{DRAFT_ENTITY_TYPE, MODULE, PREFIX, SourceAccess};
use wrapt_settings::Settings;

/// The schema owned by this crate.
pub const SCHEMA: Schema = Schema::new("outreach");
/// Embedded forward-only migrations, including derived grants.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registers the migrator with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The draft prefix `MD`: the graph entity an agent's `outreach.send` proposal targets
/// (`autodetect` is off: `MD-12` is a key people are shown, not one they type into free text).
/// Send requests have no key and no graph entity.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[PrefixSpec {
            prefix: PREFIX,
            module: MODULE,
            entity_type: DRAFT_ENTITY_TYPE,
            children: &[],
            autodetect: false,
            route: "/outreach/drafts/{key}",
            previous_owner: None,
        }],
        namespaces: &[],
        link_kinds: &[],
    }
}

/// Platform handles and ports the Outreach service needs; contains no composition-root
/// dependency.
#[derive(Clone)]
pub struct OutreachDeps {
    /// Application pool.
    pub db: Db,
    /// Graph handle, including its outbox sink.
    pub graph: Graph,
    /// Events emitted inside Outreach transactions.
    pub events: Events,
    /// User lookup.
    pub identity: Identity,
    /// Runtime values and the kill switch.
    pub settings: Settings,
    /// The jobs registry, bound after composition.
    pub jobs: wrapt_jobs::LateJobs,
    /// The clock all operations use.
    pub clock: Arc<dyn Clock>,
    /// Whether the caller may read what a mail is written from (the app adapter calls each
    /// owning module's `-api`).
    pub sources: Arc<dyn SourceAccess>,
    /// A person's Gmail send, behind the execute-and-persist boundary (receipt and
    /// `integrations.action.*` event in one transaction).
    pub mail: Arc<dyn wrapt_integrations_api::GoogleMail>,
    /// The read-only lookup of stored action receipts, for the sweeper and `settle`.
    pub receipts: Arc<dyn wrapt_integrations_api::ActionReceipts>,
    /// The caller's own connections: the sender's Google connection id and address.
    pub connections: Arc<dyn wrapt_integrations_api::IntegrationsService>,
    /// The shell's proposal service, bound by the shell adapter; an agent's draft is filed
    /// through it. An unbound gate answers `503` to such a write.
    pub gate: Late<dyn wrapt_shell_api::ProposalService>,
    /// The projects registry's directory, to resolve the `project` a request names (ADR-0112).
    /// `None` leaves every row in the Default project.
    pub projects: Option<Arc<dyn wrapt_projects_api::ProjectDirectory>>,
}

impl std::fmt::Debug for OutreachDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutreachDeps").finish_non_exhaustive()
    }
}

/// The module's authoritative registry rows (the drafts) for the graph consistency job.
#[must_use]
pub fn registry_source(db: Db) -> Arc<dyn wrapt_graph::RegistrySource> {
    Arc::new(source::OutreachSource::new(db))
}

/// The authorized Outreach service over the module's platform handles.
#[must_use]
pub fn service(deps: OutreachDeps) -> Arc<dyn wrapt_outreach_api::OutreachService> {
    Arc::new(service::Service::new(deps))
}

/// The Outreach routes, mounted at `/api/v1`.
#[must_use]
pub fn routes(deps: OutreachDeps) -> wrapt_http::ApiRouter {
    http::routes(service::Service::new(deps))
}
