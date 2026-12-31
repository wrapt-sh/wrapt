//! The root-owned Tasks adapter (module author guide §1, plan D1).

use std::sync::Arc;

use wrapt_realtime::CollectionSpec;
use wrapt_tasks::TasksDeps;

use crate::{AppBuilder, Platform};

pub(super) fn deps(p: &Platform) -> TasksDeps {
    TasksDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        people: Arc::new(p.identity.clone()),
        zones: wrapt_shell::time_zones(p.db.clone(), p.identity.clone(), p.zone_cache.clone()),
        files: wrapt_files::service(p.files_deps()),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        github: p.github_api(),
        directory: Arc::new(p.projects.clone()),
        // Whether a merge is already undone: the merge path skips one that is (DR5c part 2).
        directory_reads: Some(Arc::new(wrapt_directory::DirectoryReader::new(
            p.db.clone(),
        ))),
    }
}

/// A demo failure as the registry reports it: a fenced module answers `unavailable`.
fn demo_error(e: wrapt_tasks_api::TasksError) -> String {
    match e {
        wrapt_tasks_api::TasksError::Unavailable => crate::demo::UNAVAILABLE.to_owned(),
        other => other.to_string(),
    }
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    build(app, &late.tasks);
}

/// What Tasks adds to the shell: its proposal kinds, its Inbox types, and the proposal gate an
/// agent's held changes go through (Tasks' own job factory fills the rest of the cell).
pub(crate) fn shell(parts: &mut super::shell_parts::ShellParts, late: &super::lates::Lates) {
    let tasks = late.tasks.clone();
    parts.proposals(wrapt_tasks::apply_handlers(tasks.clone()));
    parts.inbox(
        wrapt_tasks_api::MODULE,
        wrapt_tasks::inbox_types(),
        wrapt_tasks::inbox_describers(),
    );
    parts.conditions(wrapt_tasks::condition_checks(tasks.clone()));
    parts.bind(move |_, shell| {
        tasks.gate().set(shell.proposals());
    });
}

/// The Tasks service over the platform handles (for tests and tools).
#[doc(hidden)]
#[must_use]
pub fn service(p: &Platform) -> std::sync::Arc<dyn wrapt_tasks_api::TasksService> {
    wrapt_tasks::service(deps(p))
}

/// The reconciler that applies the moves of the person and organization merges the Directory
/// performed (for tests and tools).
#[doc(hidden)]
#[must_use]
pub fn directory_merged(p: &Platform) -> wrapt_tasks::DirectoryMergedReconciler {
    wrapt_tasks::DirectoryMergedReconciler::new(
        deps(p),
        std::sync::Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
    )
}

/// The reconciler that restores the fields Tasks moved for the merges the Directory undid (for
/// tests and tools).
#[doc(hidden)]
#[must_use]
pub fn directory_unmerged(p: &Platform) -> wrapt_tasks::DirectoryUnmergedReconciler {
    wrapt_tasks::DirectoryUnmergedReconciler::new(
        deps(p),
        std::sync::Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
    )
}

/// Queues a reconciliation of the Directory's undone merges, as Tasks' enable step does (for
/// tests and tools).
///
/// # Errors
/// A database or job failure, as text.
#[doc(hidden)]
pub async fn request_directory_unmerged(
    p: &Platform,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let cx = wrapt_core::Ctx::system("tasks.enable", p.clock.clone());
    wrapt_tasks::request_directory_unmerged(&deps(p), &p.late_jobs, &cx, started).await
}

/// The C15 handler over the platform handles (for tests and tools).
#[doc(hidden)]
#[must_use]
pub fn privacy(p: &Platform) -> wrapt_tasks::TasksPrivacy {
    wrapt_tasks::TasksPrivacy::new(deps(p))
}

/// Feeds Tasks' registration items to the composition root (the inbox cell comes from `late`).
fn build(app: &mut AppBuilder, inbox_late: &wrapt_tasks::LateTasks) {
    let inbox_late = inbox_late.clone();
    app.module(wrapt_tasks_api::MODULE, wrapt_tasks::SCHEMA)
        .migrations(wrapt_tasks::migrator_spec())
        .graph(wrapt_tasks::module_graph())
        .events(wrapt_tasks::module_events());
    app.consumer(wrapt_tasks::subscriptions_consumer(inbox_late.clone()));
    app.consumer(wrapt_tasks::github_consumer(inbox_late.clone()));
    app.consumer(wrapt_tasks::thread_prs_consumer(inbox_late.clone()));
    app.consumer(wrapt_tasks::crm_merged_consumer(inbox_late.clone()));
    // The restore of those fields when the Directory undoes a merge (DR5c part 2).
    app.consumer(wrapt_tasks::directory_unmerged_consumer(inbox_late.clone()));
    app.consumer(wrapt_tasks::projects_consumer(inbox_late.clone()));
    for spec in wrapt_tasks::settings() {
        app.setting(spec);
    }
    app.search_provider_with(|db| wrapt_tasks::search_provider(db.clone()));
    let tools = wrapt_tasks::LateTools::with_gate(inbox_late.gate());
    for tool in wrapt_tasks::mcp_tools(tools.clone()) {
        app.mcp_tool(tool);
    }
    app.registry_source_with(|db| wrapt_tasks::registry_source(db.clone()));
    let fill = inbox_late.clone();
    app.job_kind_with(move |p| {
        let deps = deps(p);
        // The inbox handlers' dependencies (the shell fills the proposal gate): job factories
        // run in every process role.
        fill.set(deps.clone());
        tools.set(deps.clone(), wrapt_shell::saved_view_reader(p.db.clone()));
        // The purge handler (PL7, ADR-0115): the platform's plugin purges call it for `tasks`.
        let search = std::sync::Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            projects: None,
        }));
        p.plugin_purges
            .register(std::sync::Arc::new(wrapt_tasks::TasksPluginPurge::new(
                deps.clone(),
                search,
                p.late_jobs.clone(),
            )));
        // The purge fence is cleared when the plugin is enabled again; the gate opens after it.
        let for_enable = deps.clone();
        let for_jobs = p.late_jobs.clone();
        p.plugin_gate.on_enable(
            wrapt_tasks_api::MODULE,
            std::sync::Arc::new(move |started| {
                let deps = for_enable.clone();
                let jobs = for_jobs.clone();
                Box::pin(async move {
                    let cx = wrapt_core::Ctx::system("tasks.enable", deps.clock.clone());
                    // Only a fence set before this enable began: a later purge keeps it.
                    wrapt_tasks::clear_purge_fence_before(&deps, &cx, started)
                        .await
                        .map_err(|e| e.to_string())?;
                    // Merges undone while Tasks was off are restored at once.
                    wrapt_tasks::request_directory_unmerged(&deps, &jobs, &cx, started).await
                })
            }),
        );
        wrapt_tasks::suggestions_job(deps)
    });
    app.schedule(wrapt_tasks::suggestions_schedule());
    app.job_kind_with(|p| wrapt_tasks::due_job(deps(p)));
    app.schedule(wrapt_tasks::due_schedule());
    // The moves of the person and organization merges the Directory performed, whatever became of
    // their events (DR5b): held while Tasks or the Directory is off.
    app.job_kind_with(|p| {
        wrapt_tasks::directory_merged_reconcile_job(
            deps(p),
            std::sync::Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
        )
    });
    app.schedule(wrapt_tasks::directory_merged_reconcile_schedule());
    // The same over the merges the Directory undid (DR5c part 2).
    app.job_kind_with(|p| {
        wrapt_tasks::directory_unmerged_reconcile_job(
            deps(p),
            std::sync::Arc::new(wrapt_directory::DirectoryReader::new(p.db.clone())),
        )
    });
    app.schedule(wrapt_tasks::directory_unmerged_reconcile_schedule());
    let adoption = std::sync::Arc::new(wrapt_tasks::TasksAdoption::new());
    app.project_adoption(adoption.clone());
    app.job_kind_with(move |p| {
        let deps = deps(p);
        adoption.bind(&deps);
        // A non-enabled Tasks counts as ready for the Projects rollout (PL7).
        adoption.set_probe(std::sync::Arc::new(p.plugin_gate.clone()));
        wrapt_tasks::project_backfill_job(&deps)
    });
    app.schedule(wrapt_tasks::project_backfill_schedule());
    app.job_kind_with(|p| wrapt_tasks::housekeeping_job(deps(p)));
    app.schedule(wrapt_tasks::housekeeping_schedule());
    // The trash and description-history rules are sweeper rules (SV7 D5): `TasksPrivacy::expire`
    // runs them with the legal-hold snapshot; `tasks.housekeeping` keeps the rest.
    app.privacy_with(|p| {
        wrapt_tasks::privacy_entry(std::sync::Arc::new(wrapt_tasks::TasksPrivacy::new(deps(p))))
    });
    let late = wrapt_tasks::LateAttachments::new();
    app.attachment_policy(
        wrapt_tasks_api::MODULE,
        wrapt_tasks::attachment_policy(late.clone()),
    );
    app.routes_with(move |p| {
        let deps = deps(p);
        late.set(deps.clone());
        late.set_probe(std::sync::Arc::new(p.plugin_gate.clone()));
        wrapt_tasks::routes(deps)
    });
    app.seeder(wrapt_tasks_api::MODULE, |p, cx| {
        Box::pin(async move {
            wrapt_tasks::seed(&deps(p), cx)
                .await
                .map_err(|e| e.to_string())
        })
    });
    app.demo_seeder(
        wrapt_tasks_api::MODULE,
        |p, cx| {
            Box::pin(async move {
                wrapt_tasks::apply_demo(&deps(p), cx)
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
                wrapt_tasks::remove_demo(&deps(p), cx)
                    .await
                    .map(|r| crate::demo::DemoRemoved {
                        removed: r.removed,
                        kept: r.kept,
                    })
                    .map_err(demo_error)
            })
        },
        |p, _cx| {
            Box::pin(async move { wrapt_tasks::demo_status(&deps(p)).await.map_err(demo_error) })
        },
    );
    app.collection(CollectionSpec::new(
        wrapt_tasks_api::COLLECTION,
        wrapt_tasks_api::PREFIX,
    ));
}
