//! `wrapt-boards`: the Boards module (PRD-11, ADR-0101).
//!
//! This crate exports only **registration items**, typed by platform crates, and the service
//! constructor; the root-owned adapter `crates/apps/app/src/modules/boards.rs` feeds them to the
//! `AppBuilder` (ADR-0002 enforcement 2). Everything else is `pub(crate)`.

mod acl;
mod adoption;
mod agent;
mod apply;
mod boards;
pub mod collab;
mod comment_policy;
mod demo;
mod docs;
mod events;
mod fence;
mod files;
mod folders;
mod housekeeping;
mod http;
mod inbox;
mod mcp;
pub mod migrate_projects;
mod privacy;
mod projection;
mod purge_plugin;
mod repo;
mod roles;
mod scope;
mod search;
mod seed;
mod service;
mod settings;
mod sharing;
mod shortcuts;
mod source;
mod templates;
mod unfurl;
mod versions;
mod viewers;

pub use adoption::{LateAdoption, module_adoption};
pub use agent::{
    AgentApplied, AgentCall, AgentWrite, CREATE_KIND, EDIT_KIND, EditGate, HandlerApplyCall,
    HandlerRevertCall, LateComments, LateGate, ProposalGate, RevertApplied, RevertCall, SeedCall,
    Seeded, ToolRequest, admit, purge_before, record_gated,
};
pub use apply::{LateEditHandler, apply_handlers};
pub use collab::{compact_job, compact_schedule};
pub use comment_policy::comment_policy;
pub use demo::{DemoRemoval, apply_demo, demo_status, remove_demo};
pub use docs::{AppliedOps, BoardDocs, DocItems, DocState, DocsError, ItemOp, MemDocs, NoDocs};
pub use events::module_events;
pub use fence::{clear_purge_fence, clear_purge_fence_before};
pub use files::{
    FilesEraseError, FilesEraser, FilesErasure, LateBoards, MAX_FILE_BYTES, NoFiles,
    THUMBNAIL_FILE_NAME, attachment_policy, attachment_policy_gated, board_files,
};
pub use housekeeping::{
    AUTOVERSION_KIND, HOUSEKEEPING_KIND, autoversion_job, autoversion_job_in_batches,
    autoversion_schedule, housekeeping_job, housekeeping_schedule, purge_due, purge_now,
    settle_thumbnail_retirements,
};
pub use inbox::{inbox_describers, inbox_types};
pub use mcp::{LateBoardsTools, mcp_tools};
pub use migrate_projects::{
    BACKFILL_KIND as PROJECTS_BACKFILL_KIND, projects_backfill_job, projects_backfill_schedule,
};
pub use privacy::{BoardsPrivacy, PRIVACY_MODULE, privacy_entry};
pub use projection::{PROJECT_KIND, project_job};
pub use purge_plugin::BoardsPluginPurge;
#[doc(hidden)]
pub use purge_plugin::DELETE_ORDER;
pub use search::search_provider;
pub use seed::seed;
pub use settings::{ENABLED, settings};
pub use templates::{BuiltinTemplate, builtin_templates};
pub use viewers::ViewerSampler;

use std::sync::Arc;

use wrapt_boards_api::{BoardsAgent, BoardsService, MODULE, PREFIX};
use wrapt_core::time::Clock;
use wrapt_db::migrate::MigratorSpec;
use wrapt_db::{Db, Schema};
use wrapt_events::Events;
use wrapt_graph::{Graph, LinkKindSpec, ModuleGraph, PrefixSpec, RegistrySource};
use wrapt_http::ApiRouter;
use wrapt_identity::People;
use wrapt_settings::Settings;

/// The schema this crate owns.
pub const SCHEMA: Schema = Schema::new("boards");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The module's prefix: `B-n` entities of type `board`, opened at `/boards/{key}`.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[PrefixSpec {
            prefix: PREFIX,
            module: MODULE,
            entity_type: "board",
            children: &[],
            autodetect: true,
            route: "/boards/{key}",
            previous_owner: None,
        }],
        namespaces: &[],
        link_kinds: &[LinkKindSpec {
            kind: projection::LINK_KIND,
            label: "references",
            inverse_label: "referenced on board",
            symmetric: false,
            allowed_from: Some(&["B"]),
            allowed_to: None,
        }],
    }
}

/// The module's view of its own rows for the graph consistency job (ADR-0008).
#[must_use]
pub fn registry_source(db: Db) -> Arc<dyn RegistrySource> {
    Arc::new(source::BoardsSource::new(db))
}

/// What the module needs from the platform: the pool, the link graph, the events handle,
/// identity (to look members up), the runtime settings, the clock, the document store and the
/// files eraser. The composition root builds it from its `Platform`.
#[derive(Clone)]
pub struct BoardsDeps {
    /// The application pool.
    pub db: Db,
    /// The link graph, whose events go to the outbox.
    pub graph: Graph,
    /// The events handle every write emits through.
    pub events: Events,
    /// User lookup.
    pub people: Arc<dyn People>,
    /// Runtime values and the kill switch.
    pub settings: Settings,
    /// The clock every time comes from.
    pub clock: Arc<dyn Clock>,
    /// The document of every board (plan section 3): the `yrs` runtime in production, memory
    /// in tests.
    pub docs: Arc<dyn BoardDocs>,
    /// Erases the files a purged board owns (the files service in production, [`NoFiles`] where
    /// there is none).
    pub files_eraser: Arc<dyn FilesEraser>,
    /// The proposal gate agent writes are held at when policy asks for review (bound late; an
    /// unbound gate answers `503` to a held write).
    pub gate: LateGate,
    /// The shell's comment service, for `include_comments` (bound late; unbound gives no
    /// counts).
    pub comments: LateComments,
    /// The registry's lookup of a project by slug or id (ADR-0112): every request that names a
    /// project goes through `wrapt_projects_api::resolve_project` with it.
    pub directory: Arc<dyn wrapt_projects_api::ProjectDirectory>,
}

impl std::fmt::Debug for BoardsDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoardsDeps").finish_non_exhaustive()
    }
}

/// The Boards service, for other modules, jobs and tools. Every method authorizes the caller.
#[must_use]
pub fn service(deps: BoardsDeps) -> Arc<dyn BoardsService> {
    Arc::new(service::Service::new(deps))
}

/// The agent-facing Boards service (ADR-0103): reads, and writes under the policy order of the
/// token and the board.
#[must_use]
pub fn boards_agent(deps: BoardsDeps) -> Arc<dyn BoardsAgent> {
    Arc::new(service::Service::new(deps))
}

/// The Boards REST API under `/api/v1/boards`.
#[must_use]
pub fn routes(deps: BoardsDeps) -> ApiRouter {
    http::routes(service::Service::new(deps))
}
