//! Tasks registration items (ADR-0002, ADR-0030). The composition root owns the adapter;
//! repository and activity code stay private to this crate. The service and REST operations
//! implement the task core, commands, catalogs, C1/C2 and the collection query layer.

mod adoption;
mod apply;
mod attachments;
mod branch;
mod catalog;
mod catalog_seed;
mod crm_merged;
mod demo;
mod events;
mod fence;
mod fields;
pub mod github;
mod http;
mod inbox;
mod jobs;
mod late;
mod mcp;
mod mentions;
mod merge_reconcile;
mod privacy;
mod purge_plugin;
mod query_defaults;
mod repo;
mod search;
mod seed;
mod service;
mod settings;
mod source;
mod subscriptions;
mod unmerge_restore;
mod unmerged;
mod views;
mod workflow;

#[cfg(test)]
#[path = "../tests/tasks/support/directory.rs"]
mod test_directory;
#[cfg(test)]
#[path = "../tests/tasks/support/files.rs"]
mod test_files;

pub use adoption::{
    PROJECT_BACKFILL_KIND, TasksAdoption, TasksProjectBackfill, project_backfill_job,
    project_backfill_schedule,
};
pub use apply::{LateTaskGate, apply_handlers};
pub use attachments::{LateAttachments, attachment_policy};
pub use catalog_seed::{PROJECTS_CONSUMER, projects_consumer};
pub use crm_merged::{CRM_MERGED_CONSUMER, MERGE_MOVE_RULE, crm_merged_consumer};
pub use demo::{DemoRemoval, apply_demo, demo_status, remove_demo};
pub use fence::{clear_purge_fence, clear_purge_fence_before, seed_first_project};
pub use github::consumer::{github_consumer, set_after_first_read};
pub use github::threads::thread_prs_consumer;
pub use inbox::{condition_checks, inbox_describers, inbox_types};
pub use jobs::{
    due_job, due_schedule, housekeeping_job, housekeeping_schedule, suggestions_job,
    suggestions_schedule,
};
pub use late::LateTasks;
pub use mcp::{LateTools, mcp_tools};
pub use merge_reconcile::{
    DIRECTORY_MERGED_RECONCILE, DirectoryMergedProgress, DirectoryMergedReconciler,
    directory_merged_reconcile_job, directory_merged_reconcile_schedule,
};
pub use privacy::{TasksPrivacy, privacy_entry};
#[doc(hidden)]
pub use purge_plugin::PURGE_DELETE_ORDER;
pub use purge_plugin::TasksPluginPurge;
pub use repo::DUPLICATE_HINT_JOIN_ON;
pub use search::search_provider;
pub use seed::{seed, stamp_seed_catalog};
pub use service::DUPLICATE_SCAN_SQL;
pub use settings::{ARCHIVE_AFTER_DAYS, ENABLED, settings};
pub use subscriptions::subscriptions_consumer;
pub use unmerged::{
    DIRECTORY_UNMERGED_CONSUMER, DIRECTORY_UNMERGED_RECONCILE, DirectoryUnmergedProgress,
    DirectoryUnmergedReconciler, directory_unmerged_consumer, directory_unmerged_reconcile_job,
    directory_unmerged_reconcile_schedule, request_directory_unmerged,
};

use std::sync::Arc;

use wrapt_core::time::Clock;
use wrapt_db::{Db, Schema, migrate::MigratorSpec};
use wrapt_events::{Emitter, EventSpec, Events, ModuleEvents};
use wrapt_graph::{Graph, LinkKindSpec, ModuleGraph, PrefixSpec, RegistrySource};
use wrapt_http::ApiRouter;
use wrapt_identity::People;
use wrapt_settings::Settings;
use wrapt_tasks_api::{
    CodeLinkAddedV1, CodeLinkAttentionClearedV1, CodeLinkRemovedV1, CodeLinkStateChangedV1,
    CodeLinkUpdatedV1, DueClearedV1, DueSoonV1, MODULE, OverdueV1, PREFIX, ParentChangedV1,
    RelationAddedV1, RelationRemovedV1, SuggestionAcceptedV1, SuggestionDismissedV1,
    SuggestionEscalationDueV1, SuggestionReminderDueV1, SuggestionReroutedV1, TaskArchivedV1,
    TaskAssignedV1, TaskCreatedV1, TaskDeletedV1, TaskRestoredV1, TaskStatusChangedV1,
    TaskSuggestedV1, TaskUnarchivedV1, TaskUpdatedV1, VisibilityChangedV1,
};

/// The schema owned by this crate.
pub const SCHEMA: Schema = Schema::new("tasks");
/// Embedded forward-only migrations, including seeds and derived grants.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registers the migrator with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The task prefix and Tasks-owned link kinds. `relates_to` and `created_from` are platform kinds.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[PrefixSpec {
            prefix: PREFIX,
            module: MODULE,
            entity_type: "task",
            children: &[],
            autodetect: true,
            route: "/tasks/{key}",
            previous_owner: None,
        }],
        namespaces: &[],
        link_kinds: &[
            LinkKindSpec {
                kind: "blocks",
                label: "blocks",
                inverse_label: "blocked by",
                symmetric: false,
                allowed_from: Some(&["T"]),
                allowed_to: Some(&["T"]),
            },
            LinkKindSpec {
                kind: "duplicate_of",
                label: "duplicate of",
                inverse_label: "has duplicate",
                symmetric: false,
                allowed_from: Some(&["T"]),
                allowed_to: Some(&["T"]),
            },
            LinkKindSpec {
                kind: "subtask_of",
                label: "sub-task of",
                inverse_label: "has sub-task",
                symmetric: false,
                allowed_from: Some(&["T"]),
                allowed_to: Some(&["T"]),
            },
        ],
    }
}

/// Every D11 event, version 1. Only the thirteen permanent-history events produce activity;
/// status, assignment, routing and lifecycle notices are consumer signals alongside them.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new("tasks.task.created")
                .version::<TaskCreatedV1>(1)
                .activity(),
            EventSpec::new("tasks.task.suggested")
                .version::<TaskSuggestedV1>(1)
                .activity(),
            EventSpec::new("tasks.task.updated")
                .version::<TaskUpdatedV1>(1)
                .activity(),
            EventSpec::new("tasks.task.status_changed").version::<TaskStatusChangedV1>(1),
            EventSpec::new("tasks.task.assigned").version::<TaskAssignedV1>(1),
            EventSpec::new("tasks.task.suggestion_accepted")
                .version::<SuggestionAcceptedV1>(1)
                .activity(),
            EventSpec::new("tasks.task.suggestion_dismissed")
                .version::<SuggestionDismissedV1>(1)
                .activity(),
            EventSpec::new("tasks.task.suggestion_rerouted").version::<SuggestionReroutedV1>(1),
            EventSpec::new("tasks.task.visibility_changed")
                .version::<VisibilityChangedV1>(1)
                .activity(),
            EventSpec::new("tasks.task.archived")
                .version::<TaskArchivedV1>(1)
                .activity(),
            EventSpec::new("tasks.task.unarchived")
                .version::<TaskUnarchivedV1>(1)
                .activity(),
            EventSpec::new("tasks.task.deleted")
                .version::<TaskDeletedV1>(1)
                .activity(),
            EventSpec::new("tasks.task.restored")
                .version::<TaskRestoredV1>(1)
                .activity(),
            EventSpec::new("tasks.task.suggestion_reminder_due")
                .version::<SuggestionReminderDueV1>(1),
            EventSpec::new("tasks.task.suggestion_escalation_due")
                .version::<SuggestionEscalationDueV1>(1),
            EventSpec::new("tasks.task.due_soon").version::<DueSoonV1>(1),
            EventSpec::new("tasks.task.overdue").version::<OverdueV1>(1),
            EventSpec::new("tasks.task.due_cleared").version::<DueClearedV1>(1),
            EventSpec::new("tasks.relation.added")
                .version::<RelationAddedV1>(1)
                .activity(),
            EventSpec::new("tasks.relation.removed")
                .version::<RelationRemovedV1>(1)
                .activity(),
            EventSpec::new("tasks.task.parent_changed")
                .version::<ParentChangedV1>(1)
                .activity(),
            EventSpec::new("tasks.code_link.added")
                .version::<CodeLinkAddedV1>(1)
                .activity(),
            EventSpec::new("tasks.code_link.state_changed")
                .version::<CodeLinkStateChangedV1>(1)
                .activity(),
            EventSpec::new("tasks.code_link.removed")
                .version::<CodeLinkRemovedV1>(1)
                .activity(),
            EventSpec::new("tasks.code_link.updated").version::<CodeLinkUpdatedV1>(1),
            EventSpec::new("tasks.code_link.attention_cleared")
                .version::<CodeLinkAttentionClearedV1>(1),
        ],
        describer: Some(Arc::new(events::TaskDescriber)),
    }
}

/// Platform handles needed by Tasks; contains no composition-root dependency.
#[derive(Clone)]
pub struct TasksDeps {
    /// Application pool.
    pub db: Db,
    /// Graph handle, including its outbox sink.
    pub graph: Graph,
    /// Events emitted inside Tasks transactions.
    pub events: Events,
    /// User lookup.
    pub people: Arc<dyn People>,
    /// Effective user time zones, including shell preferences and the identity/UTC fallbacks.
    pub zones: Arc<dyn wrapt_shell_api::TimeZones>,
    /// Viewer-authorized attachment listings, loaded only after Tasks HTTP operations complete.
    pub files: Arc<dyn wrapt_files_api::FilesService>,
    /// Runtime values and kill switch.
    pub settings: Settings,
    /// The clock all operations and jobs use.
    pub clock: Arc<dyn Clock>,
    /// Reads of GitHub for manual pull-request links (ADR-0035, WK3).
    pub github: Arc<dyn wrapt_integrations_api::domain::GithubApi>,
    /// The workspace projects registry's directory (ADR-0112): resolves a request's `project`
    /// (slug or id), names the projects of task rows and tells archived from live ones. It
    /// authorizes nothing; the resolver in `wrapt-projects-api` applies the caller's rules.
    pub directory: Arc<dyn wrapt_projects_api::ProjectDirectory>,
    /// The Directory's reads: whether a merge is already undone (the merge path skips one that
    /// is). `None` skips the check (tests and tools that apply no merge).
    pub directory_reads: Option<Arc<dyn wrapt_directory_api::DirectoryReads>>,
}

impl std::fmt::Debug for TasksDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TasksDeps").finish_non_exhaustive()
    }
}

/// The Tasks core, catalog and query routes, mounted at `/api/v1`.
#[must_use]
pub fn routes(deps: TasksDeps) -> ApiRouter {
    http::routes(service::Service::new(deps))
}

/// The module's authoritative registry rows for the graph consistency job.
#[must_use]
pub fn registry_source(db: Db) -> Arc<dyn RegistrySource> {
    Arc::new(source::TasksSource::new(db))
}

/// The authorized Tasks service over the module's platform handles.
#[must_use]
pub fn service(deps: TasksDeps) -> Arc<dyn wrapt_tasks_api::TasksService> {
    Arc::new(service::Service::new(deps))
}
