//! The root-owned Meetings adapter (module author guide §1, CC2a).

use std::sync::Arc;

use wrapt_meetings::{
    Availability, DbCalendarPresence, LateMeetings, MeetingsDeps, MeetingsPluginPurge, TasksLink,
};

use crate::plugin_gate::PluginGate;
use crate::{AppBuilder, Platform};

/// Whether Tasks and the CRM are enabled, asked of the plugin gate (PL5).
struct GateAvailability(PluginGate);

impl Availability for GateAvailability {
    fn tasks(&self) -> bool {
        self.0.module_enabled(wrapt_tasks_api::MODULE)
    }

    fn crm(&self) -> bool {
        self.0.module_enabled(wrapt_crm_api::MODULE)
    }

    fn tasks_purged(&self) -> bool {
        self.0.purged(wrapt_tasks_api::MODULE)
    }
}

/// The Meetings dependencies from the platform handles.
/// A demo failure as the registry reports it: a fenced (or switched-off) module answers
/// `unavailable`.
fn demo_error(e: wrapt_meetings_api::MeetingsError) -> String {
    match e {
        wrapt_meetings_api::MeetingsError::Disabled => crate::demo::UNAVAILABLE.to_owned(),
        other => other.to_string(),
    }
}

pub(super) fn deps(p: &Platform) -> MeetingsDeps {
    MeetingsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        ai: p.ai.service(),
        granola: p.granola_notes(),
        // Connection health for the recorder status (statuses only).
        integrations: Arc::new(p.integrations.clone()),
        // A person is connected when they own an active Google user connection; the event cache
        // is Meetings' own table (plan D3a, G6).
        presence: Arc::new(DbCalendarPresence::new(
            p.clock.clone(),
            Arc::new(p.integrations.clone()),
        )),
        // Series expansion through the Google connector's client (system callers).
        google: p.google_calendar(),
        inbox: p.meetings_inbox.clone(),
        // C1: suggested tasks for the action items, written as the Meetings system actor.
        // Optional (PL5): used only while the Tasks plugin is enabled.
        tasks: TasksLink::bound(wrapt_tasks::service(super::tasks::deps(p))),
        availability: Arc::new(GateAvailability(p.plugin_gate.clone())),
        jobs: p.late_jobs.clone(),
        // Native recordings: the streaming ingest and purge of originals, consent evidence, and
        // the Meet and Zoom downloads (system contexts only, CC1b).
        files: wrapt_files::service(p.files_deps()),
        privacy: Arc::new(p.privacy.clone()),
        meet: p.google_meet_recordings(),
        zoom: p.zoom_recordings(),
        // The CRM registers after Meetings: its adapter binds the matching service and the feed.
        crm: p.meetings_crm.clone(),
        // While the CRM cannot answer, the Directory links the known people and organizations
        // (DR4); it serves only when the shared gate says so.
        directory: Arc::new(super::meetings_directory::DirectoryParticipants::gated(p)),
        proposals: p.meetings_proposals.clone(),
        // The project of a background insert and of a read (ADR-0112, PJ4).
        projects: Arc::new(p.projects.clone()),
        // Whether a merge is already undone: the merge path skips one that is (DR5c part 2).
        directory_reads: Some(Arc::new(wrapt_directory::DirectoryReader::new(
            p.db.clone(),
        ))),
    }
}

/// The reconciler that applies the moves of the merges the Directory performed (for tests and
/// tools).
#[doc(hidden)]
#[must_use]
pub fn directory_merged(p: &Platform) -> wrapt_meetings::DirectoryMergedReconciler {
    wrapt_meetings::DirectoryMergedReconciler::new(
        deps(p),
        Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
    )
}

/// The reconciler that restores Meetings' rows for the merges the Directory undid (for tests and
/// tools).
#[doc(hidden)]
#[must_use]
pub fn directory_unmerged(p: &Platform) -> wrapt_meetings::DirectoryUnmergedReconciler {
    wrapt_meetings::DirectoryUnmergedReconciler::new(
        deps(p),
        Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
    )
}

/// Queues a reconciliation of the Directory's undone merges, as Meetings' enable step does (for
/// tests and tools).
///
/// # Errors
/// A database or job failure, as text.
#[doc(hidden)]
pub async fn request_directory_unmerged(
    p: &Platform,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let cx = wrapt_core::Ctx::system("meetings.enable", p.clock.clone());
    wrapt_meetings::request_directory_unmerged(&deps(p), &cx, started).await
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    late.meetings.set(build(app));
}

/// What Meetings adds to the shell: its proposal kinds (`meetings.set_recording` and
/// `meetings.add_draft`), its Inbox types, and the handles to the Inbox and to the proposal gate
/// its write tools submit through.
pub(crate) fn shell(parts: &mut super::shell_parts::ShellParts, late: &super::lates::Lates) {
    parts.proposals(wrapt_meetings::apply_handlers(late.meetings.get()));
    parts.inbox(
        wrapt_meetings_api::MODULE,
        wrapt_meetings::inbox_types(),
        wrapt_meetings::inbox_describers(),
    );
    parts.bind(|p, shell| {
        p.meetings_inbox.bind(shell.inbox());
        p.meetings_proposals.bind(shell.proposals());
    });
}

/// Feeds Meetings' registration items to the composition root: schema, migrator, graph prefix,
/// events, settings, the registry source, the import, calendar and connection consumers, the
/// import, classify, calendar event, series, held and recording fetch jobs (with the nightly and five-minute
/// schedules), the
/// `meetings.process` workflow and the two insight routes, the REST routes, the search provider, the
/// six read tools, the two write tools and the daily retention job.
fn build(app: &mut AppBuilder) -> LateMeetings {
    app.module(wrapt_meetings_api::MODULE, wrapt_meetings::SCHEMA)
        .migrations(wrapt_meetings::migrator_spec())
        .graph(wrapt_meetings::module_graph())
        .events(wrapt_meetings::module_events());
    // Routes belong to the module registered last, so they come after `app.module`.
    for (route, prompts) in wrapt_meetings::insight_routes() {
        app.ai_route(route, prompts);
    }
    for spec in wrapt_meetings::settings() {
        app.setting(spec);
    }
    app.registry_source_with(|db| wrapt_meetings::registry_source(db.clone()));
    app.search_provider_with(|db| wrapt_meetings::search_provider(db.clone()));
    let late = LateMeetings::new();
    let handlers = late.clone();
    let tools = wrapt_meetings::LateMeetingsTools::new();
    for tool in wrapt_meetings::mcp_tools(tools.clone()) {
        app.mcp_tool(tool);
    }
    // The rollout gate asks Meetings whether it has adopted projects (ADR-0112, PJ4).
    app.project_adoption(Arc::new(wrapt_meetings::MeetingsAdoption::new(
        late.clone(),
    )));
    app.consumer(wrapt_meetings::import_consumer(late.clone()));
    app.consumer(wrapt_meetings::calendar_ingest_consumer(late.clone()));
    app.consumer(wrapt_meetings::calendar_connected_consumer(late.clone()));
    app.consumer(wrapt_meetings::recording_ingest_consumer(late.clone()));
    app.consumer(wrapt_meetings::task_state_consumer(late.clone()));
    // The CRM timeline feed and the re-match on the CRM's domain changes (CC3 D6).
    app.consumer(wrapt_meetings::crm_feed_consumer(late.clone()));
    app.consumer(wrapt_meetings::crm_domain_consumer(late.clone()));
    // The CRM merge events re-point company links and person keys (CC3 G4b).
    app.consumer(wrapt_meetings::crm_merged_consumer(late.clone()));
    // The restore of those rows when the Directory undoes a merge (DR5c part 2).
    app.consumer(wrapt_meetings::directory_unmerged_consumer(late.clone()));
    // An archived project loses the meetings shared into it (ADR-0112, PJ4S).
    app.consumer(wrapt_meetings::project_archived_consumer(late.clone()));
    // The registry entry and the access and erasure handler (C15, ADR-0019).
    // The six transcript and video rules are sweeper rules (CC3 D9): `MeetingsPrivacy::expire`
    // runs them with the legal-hold snapshot.
    app.privacy_with(|p| {
        wrapt_meetings::privacy_entry(
            Arc::new(wrapt_meetings::MeetingsPrivacy::new(deps(p))),
            p.retention.meetings_calendar_event_days,
        )
    });
    app.job_kind_with(move |p| {
        let deps = deps(p);
        late.set(deps.clone());
        // Tools run in every process role; their search reader is the platform's.
        let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            projects: None,
        }));
        // `meetings.search` may name a project (ADR-0112), and a project-scoped agent (a thread's,
        // an Ask turn's) always does: without the directory every such search answered
        // `service_unavailable`.
        let tool_search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            projects: Some(Arc::new(p.projects.clone())),
        }));
        tools.set(deps.clone(), tool_search);
        // The purge handler (PL5, ADR-0115): the platform's plugin purges call it for `meetings`.
        p.plugin_purges.register(Arc::new(
            MeetingsPluginPurge::new(deps.clone(), search)
                .with_directory(super::directory::writes_of(p, wrapt_meetings_api::MODULE)),
        ));
        // The purge fence is cleared when the plugin is enabled again; the gate opens after it.
        let for_enable = deps.clone();
        p.plugin_gate.on_enable(
            wrapt_meetings_api::MODULE,
            Arc::new(move |started| {
                let deps = for_enable.clone();
                Box::pin(async move {
                    let cx = wrapt_core::Ctx::system("meetings.enable", deps.clock.clone());
                    // Only a fence set before this enable began: a later purge keeps it.
                    wrapt_meetings::clear_purge_fence_before(&deps, &cx, started)
                        .await
                        .map_err(|e| e.to_string())?;
                    // Merges the Directory made while Meetings was off are applied at once (the
                    // job waits for the gate to open), whatever became of their events.
                    wrapt_meetings::request_directory_merged(&deps, &cx, started).await?;
                    // Merges undone while Meetings was off are restored at once.
                    wrapt_meetings::request_directory_unmerged(&deps, &cx, started).await
                })
            }),
        );
        wrapt_meetings::import_job(deps)
    });
    app.job_kind_with(|p| wrapt_meetings::classify_job(deps(p)));
    // The moves of the merges the Directory performed, whatever became of their events (DR5b).
    app.job_kind_with(|p| {
        wrapt_meetings::directory_merged_reconcile_job(
            deps(p),
            Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
        )
    });
    app.schedule(wrapt_meetings::directory_merged_reconcile_schedule());
    // The same over the merges the Directory undid (DR5c part 2).
    app.job_kind_with(|p| {
        wrapt_meetings::directory_unmerged_reconcile_job(
            deps(p),
            Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
        )
    });
    app.schedule(wrapt_meetings::directory_unmerged_reconcile_schedule());
    app.job_kind_with(|p| wrapt_meetings::restrict_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::calendar_event_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::expand_series_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::series_horizon_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::held_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::fetch_recording_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::package_recording_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::recordings_sweep_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::reconnect_google_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::crm_match_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::crm_rematch_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::crm_sweep_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::rematch_domain_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::crm_merged_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::zoom_host_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::revoke_media_job(deps(p)));
    app.job_kind_with(|p| wrapt_meetings::task_status_backfill_job(deps(p)));
    // Existing meetings and series take the Default project (ADR-0112, PJ4); idempotent.
    app.job_kind_with(|p| wrapt_meetings::project_backfill_job(deps(p)));
    app.schedule(wrapt_meetings::project_backfill_schedule());
    // The share table, the local mirror and the graph array agree (PJ4S); idempotent.
    app.job_kind_with(|p| wrapt_meetings::shared_projects_sync_job(deps(p)));
    app.schedule(wrapt_meetings::shared_projects_sync_schedule());

    app.schedule(wrapt_meetings::recordings_sweep_schedule());
    app.schedule(wrapt_meetings::reconnect_google_schedule());
    app.schedule(wrapt_meetings::series_horizon_schedule());
    app.schedule(wrapt_meetings::held_schedule());
    app.schedule(wrapt_meetings::task_status_backfill_schedule());
    app.workflow_with(|p| wrapt_meetings::process_workflow(deps(p)));
    app.schedule(wrapt_meetings::crm_rematch_daily_schedule());
    app.schedule(wrapt_meetings::crm_rematch_hourly_schedule());
    app.routes_with(|p| wrapt_meetings::routes(deps(p)));
    app.seeder(wrapt_meetings_api::MODULE, |p, cx| {
        Box::pin(async move {
            wrapt_meetings::seed(&deps(p), cx)
                .await
                .map_err(|e| e.to_string())
        })
    });
    // The demo dataset (OS6f): two fictional meetings with a transcript and a summary.
    app.demo_seeder(
        wrapt_meetings_api::MODULE,
        |p, cx| {
            Box::pin(async move {
                wrapt_meetings::apply_demo(&deps(p), cx)
                    .await
                    .map(|created| crate::demo::DemoApplied {
                        created,
                        skipped: None,
                    })
                    .map_err(demo_error)
            })
        },
        |p, cx| {
            Box::pin(async move {
                wrapt_meetings::remove_demo(&deps(p), cx)
                    .await
                    .map(|r| crate::demo::DemoRemoved {
                        removed: r.removed,
                        kept: r.kept,
                    })
                    .map_err(demo_error)
            })
        },
        |p, _cx| {
            Box::pin(async move {
                wrapt_meetings::demo_status(&deps(p))
                    .await
                    .map_err(demo_error)
            })
        },
    );
    // The shell registers the two ApplyHandlers over this cell (filled by the job factory above).
    handlers
}
