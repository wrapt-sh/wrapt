//! Meetings registration items (ADR-0002, ADR-0047). The composition root owns the adapter;
//! repository and domain code stay private to this crate.

mod access;
mod acl;
mod adoption;
mod apply;
pub mod calendar;
mod control;
pub mod crm;
mod delete;
mod demo;
mod deps;
mod derived;
mod download;
mod events;
mod expire;
mod failure;
mod fence;
mod http;
mod import;
mod inbox;
pub mod insights;
mod jobs;
pub mod matching;
mod mcp;
pub mod media;
mod meeting;
pub mod people;
mod privacy;
mod process;
mod project_backfill;
mod projects;
mod purge;
mod purge_plugin;
mod read;
mod reconnect;
mod recorder;
mod recording;
mod recordings;
mod repo;
pub mod rules;
mod search;
mod seed;
pub mod segments;
mod series;
mod service;
mod settings;
mod share;
mod source;
pub mod speakers;
mod subscriptions;
mod task_backfill;
mod workflow;
mod write;

use std::sync::Arc;

use wrapt_db::{Db, Schema, migrate::MigratorSpec};
use wrapt_graph::{ModuleGraph, PrefixSpec, RegistrySource};
use wrapt_http::ApiRouter;
use wrapt_meetings_api::{MODULE, PREFIX};

pub use acl::{AclInput, audience_covers, meeting_acl};
pub use adoption::{MeetingsAdoption, TASKS_PROJECT_WIRED};
pub use apply::{ADD_DRAFT, SET_RECORDING, SHARE, apply_handlers};
pub use calendar::{
    CALENDAR_CONNECTED_CONSUMER, CALENDAR_CONSUMER, CALENDAR_EVENT_KIND, EXPAND_KIND, HELD_KIND,
    SERIES_HORIZON_KIND, ZOOM_HOST_KIND, calendar_connected_consumer, calendar_event_job,
    calendar_ingest_consumer, expand_series_job, held_job, held_schedule, series_horizon_job,
    series_horizon_schedule, zoom_host_job,
};
pub use control::{RunStart, regenerate, retry};
pub use crm::guests::{EarlierGuest, EarlierGuests, earlier_guests, is_earlier_guest, kept_guests};
pub use crm::{
    CRM_DOMAIN_CONSUMER, CRM_FEED_CONSUMER, CRM_MATCH_KIND, CRM_MERGED_CONSUMER, CRM_MERGED_KIND,
    CRM_REMATCH_DOMAIN_KIND, CRM_REMATCH_KIND, CRM_SWEEP_KIND, DIRECTORY_MERGED_RECONCILE,
    DirectoryMergedProgress, DirectoryMergedReconciler, FEED_TRIGGERS, crm_domain_consumer,
    crm_feed_consumer, crm_match_job, crm_merged_consumer, crm_merged_job,
    crm_rematch_daily_schedule, crm_rematch_hourly_schedule, crm_rematch_job, crm_sweep_job,
    directory_merged_reconcile_job, directory_merged_reconcile_schedule, rematch_domain_job,
    request_directory_merged,
};
pub use crm::{
    DIRECTORY_UNMERGED_CONSUMER, DIRECTORY_UNMERGED_RECONCILE, DirectoryUnmergedProgress,
    DirectoryUnmergedReconciler, directory_unmerged_consumer, directory_unmerged_reconcile_job,
    directory_unmerged_reconcile_schedule, request_directory_unmerged,
};
pub use demo::{DemoRemoval, apply_demo, demo_status, remove_demo};
pub use deps::{
    AllAvailable, Availability, CalendarPresence, CrmLink, DbCalendarPresence, DirectoryLinkError,
    DirectoryLinks, GuestMeeting, InboxLink, LateMeetings, MeetingsDeps, NoDirectory,
    ParticipantDirectory, ProposalLink, TasksLink,
};
pub use derived::{RESTRICT_KIND, restrict_derived_tasks, restrict_job};
pub use events::module_events;
pub use expire::{Expired, default_cutoffs, expire_meetings, expire_meetings_limited, expire_with};
pub use fence::{clear_purge_fence, clear_purge_fence_before};
pub use import::import_note_now;
pub use inbox::{
    CONNECT_CALENDAR_TYPE, RECONNECT_GOOGLE_TYPE, RECORDING_FAILED_TYPE, inbox_describers,
    inbox_types,
};
pub use insights::output::{INSIGHTS_ROUTE, TOPICS_ROUTE, insight_routes};
pub use jobs::{CLASSIFY_KIND, classify_job, import_job};
pub use mcp::{LateMeetingsTools, mcp_tools};
pub use privacy::{MeetingsPrivacy, privacy_entry};
pub use process::suggest::{TaskTarget, suggest_tasks, task_target};
pub use project_backfill::{
    PROJECT_BACKFILL_KIND, project_backfill_job, project_backfill_schedule,
};
pub use purge_plugin::{DELETE_ORDER as PURGE_DELETE_ORDER, MeetingsPluginPurge};
pub use reconnect::{RECONNECT_GOOGLE_KIND, reconnect_google_job, reconnect_google_schedule};
pub use recordings::{
    FETCH_RECORDING_KIND, PACKAGE_RECORDING_KIND, RECORDING_INGEST_CONSUMER, RECORDINGS_SWEEP_KIND,
    REVOKE_MEDIA_KIND, fetch_recording_job, package_recording_job, recording_ingest_consumer,
    recordings_sweep_job, recordings_sweep_schedule, revoke_media_job,
};
pub use repo::{CreatedFrom, NewMeeting, create_meeting};
pub use search::{
    SEARCH_TRIGGERS, company_facet, language_facet, person_facet, search_provider, series_facet,
    topic_facet,
};
pub use seed::seed;
pub use service::{Service, service};
pub use settings::{
    ENABLED, IMPORT_HOSTED_BY_OTHERS, KEYWORDS, Keywords, Markers, OPT_OUT_ACTION, OPT_OUT_MARKERS,
    RECORDINGS_MAX_BYTES, RECORDINGS_UNMATCHED_DAYS, ensure_enabled, settings,
};
pub use share::{
    PROJECT_ARCHIVED_CONSUMER, SHARED_PROJECTS_SYNC_KIND, project_archived_consumer,
    shared_projects_sync_job, shared_projects_sync_schedule,
};
pub use subscriptions::{
    IMPORT_CONSUMER, IMPORT_KIND, TASK_STATE_CONSUMER, import_consumer, task_state_consumer,
};
pub use task_backfill::{
    TASK_STATUS_BACKFILL_KIND, task_status_backfill_job, task_status_backfill_schedule,
};
pub use workflow::{MeetingsProcess, PROCESS_KIND, ProcessData, process_workflow};

/// The schema owned by this crate.
pub const SCHEMA: Schema = Schema::new("meetings");
/// Embedded forward-only migrations, including seeds and derived grants.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registers the migrator with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The meeting prefix. Meetings add no link kinds: `discussed_in` and `created_from` are
/// platform kinds (plan D2).
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[PrefixSpec {
            prefix: PREFIX,
            module: MODULE,
            entity_type: "meeting",
            children: &[],
            autodetect: true,
            route: "/meetings/{key}",
            previous_owner: None,
        }],
        namespaces: &[],
        link_kinds: &[],
    }
}

/// The module's authoritative registry rows for the graph consistency job.
#[must_use]
pub fn registry_source(db: Db) -> Arc<dyn RegistrySource> {
    Arc::new(source::MeetingsSource::new(db))
}

/// The Meetings REST routes, mounted at `/api/v1` (plan D17).
#[must_use]
pub fn routes(deps: MeetingsDeps) -> ApiRouter {
    http::routes(service(deps))
}
