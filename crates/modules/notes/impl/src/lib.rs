//! `wrapt-notes`: the Notes module (PRD-02, ADR-0032, ADR-0034).
//!
//! This crate exports only **registration items**, typed by platform crates, and the service
//! constructor; the root-owned adapter `crates/apps/app/src/modules/notes.rs` feeds them to the
//! `AppBuilder` (ADR-0002 enforcement 2). Everything else is `pub(crate)`, except [`collab`]: the
//! collaboration runtime, which the realtime socket and the server operations build on.

mod activity;
mod adoption;
mod apply;
mod apply_write;
mod child_block;
pub mod collab;
mod comment_policy;
mod content;
mod demo;
mod edit;
mod events;
mod fence;
mod fields;
mod files;
mod housekeeping;
mod http;
mod inbox;
mod ledger;
mod mcp;
mod membership;
mod move_project;
mod page_sql;
mod pages;
mod privacy;
mod project;
mod project_scope;
mod projection;
mod purge;
mod purge_plugin;
mod repo;
pub mod retention_logs;
mod roles;
mod search;
mod seed;
mod service;
mod settings;
mod shares;
mod source;
mod spaces;
mod tool_request;
mod tree;

pub use adoption::{
    NotesAdoption, NotesProjectBackfill, PROJECT_BACKFILL_KIND, project_backfill_job,
    project_backfill_schedule,
};
pub use apply::{LateEditHandler, edit_handler, edit_handler_with};
pub use apply_write::write_handlers;
pub use child_block::{CHILD_BLOCK_KIND, ChildBlockArgs, child_block_job};
pub use collab::{
    CollabConfig, CollabRuntime, UpdateGate, UpdateHold, compact_job, compact_schedule,
};
pub use comment_policy::comment_policy;
pub use demo::{DemoRemoval, apply_demo, demo_status, remove_demo};
pub use edit::{EDIT_KIND, EditGate, LateGate, ProposalGate};
pub use events::module_events;
pub use fence::{clear_purge_fence, clear_purge_fence_before};
pub use files::{
    FilesEraseError, FilesEraser, FilesErasure, LateAttachments, MAX_FILE_BYTES, attachment_policy,
};
pub use housekeeping::{
    HOUSEKEEPING_KIND, REQUEST_RETENTION, housekeeping_job, housekeeping_schedule,
};
pub use inbox::{MENTIONED, inbox_describers, inbox_types};
pub use mcp::{LateNotesTools, mcp_tools};
pub use privacy::{MODULE as PRIVACY_MODULE, NotesPrivacy, privacy_entry};
pub use project::{
    JobTrigger, PROJECT_DELAY, PROJECT_KIND, ProjectArgs, ProjectionHooks, project_job,
    project_job_with, project_key,
};
pub use purge_plugin::{DELETE_ORDER as PURGE_DELETE_ORDER, NotesPluginPurge};
pub use search::search_provider;
pub use seed::seed;
pub use settings::{ENABLED, settings};

use std::sync::Arc;

use wrapt_core::auth::Authenticator;
use wrapt_core::time::Clock;
use wrapt_db::migrate::MigratorSpec;
use wrapt_db::{Db, Schema};
use wrapt_events::Events;
use wrapt_graph::{Graph, ModuleGraph, NamespaceSpec, PrefixSpec, RegistrySource};
use wrapt_http::ApiRouter;
use wrapt_identity::{MembershipProvider, People};
use wrapt_notes_api::{MODULE, NotesService, PREFIX};
use wrapt_realtime::RealtimeConfig;
use wrapt_realtime::handshake::RecheckBus;
use wrapt_settings::Settings;

/// The schema this crate owns.
pub const SCHEMA: Schema = Schema::new("notes");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The list query contract for plan tests of the statement it compiles to (performance plan PF1).
#[doc(hidden)]
pub mod plan_testing {
    /// The Notes field registry the list endpoint validates and compiles against.
    #[must_use]
    pub fn fields() -> &'static wrapt_http::query::FieldRegistry {
        crate::fields::fields()
    }

    /// The columns the list statement selects.
    pub const SUMMARY_COLUMNS: &str = crate::fields::SUMMARY_COLUMNS;
}

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The module's prefix: `N-n` entities of type `note`, opened at `/notes/{key}`.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[PrefixSpec {
            prefix: PREFIX,
            module: MODULE,
            entity_type: "note",
            children: &[],
            autodetect: true,
            route: "/notes/{key}",
            previous_owner: None,
        }],
        // Spaces are not keyed entities, but responses that show one declare it as a resource,
        // so each is an external entity `notes_space:<uuid>` (plan D3).
        namespaces: &[NamespaceSpec {
            namespace: "notes_space",
            entity_type: "notes_space",
            route: "/notes/spaces/{id}",
        }],
        link_kinds: &[],
    }
}

/// What the module needs from the platform: the pool, the link graph, the events handle,
/// identity (to look users up and evict cached principals after a membership change), the
/// runtime settings and the clock. The composition root builds it from its `Platform`.
#[derive(Clone)]
pub struct NotesDeps {
    /// The application pool.
    pub db: Db,
    /// The link graph, whose events go to the outbox.
    pub graph: Graph,
    /// The events handle every write emits through.
    pub events: Events,
    /// User lookup and principal-cache eviction.
    pub people: Arc<dyn People>,
    /// Runtime values and the kill switch.
    pub settings: Settings,
    /// The clock every time comes from.
    pub clock: Arc<dyn Clock>,
    /// Authenticates the credentials of a collaboration socket (ADR-0005's lifecycle); the
    /// composition root passes identity.
    pub authenticator: Arc<dyn Authenticator>,
    /// Asks the collaboration sockets of a user to re-authenticate now (the server's identity
    /// hook sends on it for `identity.*` feed items).
    pub recheck: RecheckBus,
    /// The realtime layer's configuration: the app origin, the session cookie name and the
    /// authentication timings the collaboration socket shares with `/api/v1/ws`.
    pub realtime: RealtimeConfig,
    /// Erases the files of a purged page; the composition root implements it over the files
    /// service's privacy operations.
    pub files_eraser: Arc<dyn FilesEraser>,
    /// The jobs handle (bound after the registry is built): the flush trigger and the
    /// housekeeping sweep enqueue `notes.project` through it.
    pub jobs: wrapt_jobs::LateJobs,
    /// The proposal gate for agent edits that are held back for review (bound after the shell
    /// exists).
    pub gate: LateGate,
    /// The workspace projects registry's directory (ADR-0112): resolves a request's `project`
    /// (slug or id), names the projects of spaces and pages and tells archived from live ones.
    /// It authorizes nothing; the resolver in `wrapt-projects-api` applies the caller's rules.
    pub directory: Arc<dyn wrapt_projects_api::ProjectDirectory>,
    /// Whether the Notes plugin is enabled right now (ADR-0115, PL7): the collaboration socket,
    /// the leader's request loop and the Files policy ask it on every use, so a disable takes
    /// effect without a restart. The composition root implements it over the plugin gate.
    pub probe: Arc<dyn wrapt_plugins_api::ModuleProbe>,
}

impl std::fmt::Debug for NotesDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotesDeps").finish_non_exhaustive()
    }
}

/// The Notes service, for other modules, jobs and tools. Every method authorizes the caller.
#[must_use]
pub fn service(deps: NotesDeps) -> Arc<dyn NotesService> {
    Arc::new(service::Service::new(deps))
}

/// [`service`] whose server operations (`render_live` for `min_version` reads) run in this
/// process's collaboration leader when it leads, and through the request queue otherwise.
#[must_use]
pub fn service_with_ops(deps: NotesDeps, ops: collab::DocOps) -> Arc<dyn NotesService> {
    Arc::new(service::Service::with_ops(deps, ops))
}

/// The Notes REST API under `/api/v1/notes`: spaces, members and pages.
#[must_use]
pub fn routes(deps: NotesDeps) -> ApiRouter {
    http::routes(service::Service::new(deps))
}

/// [`routes`] over [`service_with_ops`]'s service.
#[must_use]
pub fn routes_with_ops(deps: NotesDeps, ops: collab::DocOps) -> ApiRouter {
    http::routes(service::Service::with_ops(deps, ops))
}

/// The module's view of its own rows for the graph consistency job (ADR-0008).
#[must_use]
pub fn registry_source(db: Db) -> Arc<dyn RegistrySource> {
    Arc::new(source::NotesSource::new(db))
}

/// The restricted spaces a user is a member of, as identity principal sets (plan D3).
#[must_use]
pub fn membership_provider(db: Db) -> Arc<dyn MembershipProvider> {
    Arc::new(membership::NotesMembership::new(db))
}

/// The collaboration runtime of this process (plan D6, D24): the election, the
/// `GET /api/v1/collab` route and the document registry. The composition root builds one per
/// process.
#[must_use]
pub fn collab_runtime(deps: NotesDeps) -> Arc<CollabRuntime> {
    let config = CollabConfig {
        projection: Arc::new(JobTrigger::new(deps.jobs.clone())),
        ..CollabConfig::default()
    };
    Arc::new(CollabRuntime::with_config(deps, config))
}
