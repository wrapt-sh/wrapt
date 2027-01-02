//! Tasks as a program of its own, which Wrapt installs from a package.
//!
//! What Tasks does is in `wrapt-tasks`, and the server with all plugins compiled in runs the same
//! code. Here it gets its surroundings: the database through the plugin's own login, and people,
//! projects, files, GitHub and the review queue through Wrapt. `package/` is what gets installed.

use std::sync::Arc;

use wrapt_core::{Ctx, Timestamp};
use wrapt_directory_api::RemoteDirectoryReads;
use wrapt_jobs::{JobHandler, JobSpec, QueueSpec, StaticSchedule};
use wrapt_mcp_api::Access;
use wrapt_plugin_runtime::{Host, PluginBuilder, Provided};
use wrapt_realtime::CollectionSpec;
use wrapt_settings::SettingKey;
use wrapt_tasks::{LateAttachments, LateTasks, LateTools, TasksDeps, TasksPrivacy};
use wrapt_tasks_api::{COLLECTION, MODULE, PREFIX, TasksService, serve_tasks_service};

/// The contract that Wrapt and other plugins call. What only Wrapt itself may ask of Tasks
/// (`set_source_acl`, `cancel_by_source`, `source_task_keys`) is not offered: it belongs to the
/// plugin that owns the source, and nothing says yet which one that is.
const CONTRACT: Provided = Provided {
    name: "tasks",
    version: 1,
    reads: &["get", "validate_origin", "changed_since", "code_links"],
    writes: &[
        "create",
        "update",
        "accept",
        "dismiss",
        "edit_description",
        "clear_source_excerpt",
    ],
};

/// The events of Wrapt and of other plugins that Tasks reads, all in their first version.
const READS: [&str; 11] = [
    "comments.comment.created",
    "crm.company.merged",
    "directory.organization.merged",
    "directory.organization.unmerged",
    "directory.person.merged",
    "directory.person.unmerged",
    "graph.user.mentioned",
    "integrations.github_branch.synced",
    "integrations.github_pull_request.synced",
    "projects.project.created",
    "threads.pr.linked",
];

/// Whether projects are apart. Tasks reads it when a task names no project.
const ISOLATION: SettingKey<bool> = SettingKey::new("projects.isolation", || false);

fn deps(host: &Host) -> TasksDeps {
    TasksDeps {
        db: host.db.clone(),
        graph: host.graph.clone(),
        events: host.events.clone(),
        people: host.people(),
        zones: host.time_zones(),
        files: host.files(),
        settings: host.settings.clone(),
        clock: host.clock.clone(),
        github: host.github(),
        directory: host.projects(),
        directory_reads: Some(contacts(host)),
    }
}

/// The contacts of the plugin Directory. Without that plugin nobody merges contacts.
fn contacts(host: &Host) -> Arc<dyn wrapt_directory_api::DirectoryReads> {
    Arc::new(RemoteDirectoryReads::new(host.contracts()))
}

/// The service of Tasks in the surroundings of `host`.
#[must_use]
pub fn service(host: &Host) -> Arc<dyn TasksService> {
    wrapt_tasks::service(deps(host))
}

/// Registers everything Tasks offers. It is what the adapter in the server registers, and the
/// manifest in `package/` must say the same.
pub fn register(plugin: &mut PluginBuilder) {
    // What registers before there is a `Host` gets its surroundings with the routes, which are
    // made before the program answers or works on anything.
    let late = LateTasks::new();
    let tools = LateTools::with_gate(late.gate());
    let (cell, tool_cell) = (late.clone(), tools.clone());
    plugin
        .graph(wrapt_tasks::module_graph())
        .events(wrapt_tasks::module_events())
        .routes_with(move |host| {
            cell.set(deps(host));
            cell.gate().set(host.proposals());
            tool_cell.set(deps(host), host.saved_views());
            wrapt_tasks::routes(deps(host))
        })
        .collection(CollectionSpec::new(COLLECTION, PREFIX))
        .uses_setting(ISOLATION.spec().build());
    for setting in wrapt_tasks::settings() {
        plugin.setting(setting);
    }
    for tool in wrapt_tasks::mcp_tools(tools) {
        if tool.access == Access::Read {
            plugin.mcp_tool_with(|_| tool);
        } else {
            // Every one of them files a proposal when the agent's changes need a review.
            plugin.reviewed_tool_with(|_| tool);
        }
    }

    shell(plugin, &late);
    work(plugin, &late);

    plugin
        .search_provider_with(|host| wrapt_tasks::search_provider(host.db.clone()))
        .registry_source_with(|host| wrapt_tasks::registry_source(host.db.clone()))
        .attachment_policy_with(|host| {
            let late = LateAttachments::new();
            late.set(deps(host));
            wrapt_tasks::attachment_policy(late)
        })
        .privacy_with(|host| wrapt_tasks::privacy_entry(Arc::new(TasksPrivacy::new(deps(host)))))
        .contract_with(CONTRACT, |host| {
            let tasks = service(host);
            Arc::new(move |cx, method, arguments| {
                let tasks = tasks.clone();
                Box::pin(
                    async move { serve_tasks_service(&*tasks, &cx, &method, &arguments).await },
                )
            })
        })
        .on_enable_with(|host| {
            let (deps, jobs) = (deps(host), host.jobs.clone());
            Arc::new(move |cx: Ctx| {
                let (deps, jobs) = (deps.clone(), jobs.clone());
                Box::pin(async move {
                    let seeded = wrapt_tasks::seed_first_project(&deps, &cx).await;
                    seeded.map_err(|e| e.to_string())?;
                    // Merges undone while Tasks was off are restored at once.
                    let now: Timestamp = deps.clock.now();
                    wrapt_tasks::request_directory_unmerged(&deps, &jobs, &cx, now).await
                })
            })
        });
}

/// The kinds of proposal and the types of Inbox item.
fn shell(plugin: &mut PluginBuilder, late: &LateTasks) {
    let (proposals, checks) = (late.clone(), late.clone());
    plugin
        .apply_handlers_with(|_| wrapt_tasks::apply_handlers(proposals))
        .conditions_with(|_| wrapt_tasks::condition_checks(checks));
    for kind in wrapt_tasks::inbox_types() {
        plugin.inbox_type(kind);
    }
    for (event, describer) in wrapt_tasks::inbox_describers() {
        plugin.inbox_describer(event, describer);
    }
}

/// The jobs with their schedules, and the consumers.
fn work(plugin: &mut PluginBuilder, late: &LateTasks) {
    for event in READS {
        plugin.reads_event(event, 1);
    }
    plugin.queue(QueueSpec::new(MODULE, 2));
    job(plugin, wrapt_tasks::suggestions_schedule(), |host| {
        wrapt_tasks::suggestions_job(deps(host))
    });
    job(plugin, wrapt_tasks::due_schedule(), |host| {
        wrapt_tasks::due_job(deps(host))
    });
    job(plugin, wrapt_tasks::housekeeping_schedule(), |host| {
        wrapt_tasks::housekeeping_job(deps(host))
    });
    job(
        plugin,
        wrapt_tasks::directory_merged_reconcile_schedule(),
        |host| wrapt_tasks::directory_merged_reconcile_job(deps(host), contacts(host)),
    );
    job(
        plugin,
        wrapt_tasks::directory_unmerged_reconcile_schedule(),
        |host| wrapt_tasks::directory_unmerged_reconcile_job(deps(host), contacts(host)),
    );
    for consumer in [
        wrapt_tasks::subscriptions_consumer(late.clone()),
        wrapt_tasks::github_consumer(late.clone()),
        wrapt_tasks::thread_prs_consumer(late.clone()),
        wrapt_tasks::crm_merged_consumer(late.clone()),
        wrapt_tasks::directory_unmerged_consumer(late.clone()),
        wrapt_tasks::projects_consumer(late.clone()),
    ] {
        plugin.consumer(consumer);
    }
}

/// A job with its schedule. In the server it waits in the queue of all maintenance work, here in
/// the plugin's own.
fn job(
    plugin: &mut PluginBuilder,
    schedule: StaticSchedule,
    make: impl FnOnce(&Host) -> (JobSpec, Arc<dyn JobHandler>) + 'static,
) {
    plugin
        .job_kind_with(|host| {
            let (spec, handler) = make(host);
            let queue = MODULE;
            (JobSpec { queue, ..spec }, handler)
        })
        .schedule(schedule);
}
