//! Counters, the example of a plugin that is a program of its own.
//!
//! A counter has a key, such as `CNT-3`, and a number. The plugin shows one of everything a
//! plugin can bring: tables, routes, an agent tool, a job, a schedule, an event it publishes, an
//! event it reads, lines in the history, a setting, a list that browsers can watch, and the care for what it holds about
//! people.
//!
//! `package/` is what gets installed: `wrapt-plugin.json` says what the plugin may do, and an
//! administrator approves it. What is registered here must match it, or Wrapt does not start the
//! program.

mod counters;
mod privacy;
mod routes;
mod work;

use std::process::ExitCode;
use std::sync::Arc;

use wrapt_events::{ConsumerSpec, EventFilter};
use wrapt_jobs::{Misfire, Overlap, QueueSpec, StaticSchedule};
use wrapt_plugin_runtime::PluginBuilder;
use wrapt_realtime::CollectionSpec;

use crate::counters::Counters;

/// The plugin's schema, the first part of all its names.
const MODULE: &str = "counters";

fn main() -> ExitCode {
    wrapt_plugin_runtime::run(register)
}

fn register(plugin: &mut PluginBuilder) {
    plugin
        .graph(counters::records())
        .events(counters::events())
        .routes_with(|host| routes::router(Counters::new(host)))
        .mcp_tool_with(|host| routes::list_tool(Counters::new(host)))
        .setting(
            counters::LARGEST_STEP
                .spec()
                .description("The largest number that can be added to a counter at once.")
                .build(),
        )
        .uses_setting(counters::ISOLATION.spec().build())
        .collection(CollectionSpec::new(MODULE, counters::PREFIX))
        .queue(QueueSpec::new(MODULE, 4))
        .job_kind_with(|host| (work::ADD, Arc::new(work::Add(Counters::new(host)))))
        .job_kind_with(|host| (work::TIDY, Arc::new(work::Tidy(Counters::new(host)))))
        .schedule(StaticSchedule {
            name: "counters.tidy",
            cron: "17 3 * * *",
            timezone: "UTC",
            kind: work::TIDY.kind,
            args: serde_json::json!({}),
            queue: None,
            misfire: Misfire::RunOnce,
            overlap: Overlap::Skip,
        })
        .consumer_with(|host| {
            ConsumerSpec::new(
                "counters.new_projects",
                EventFilter::Types(vec!["projects.project.created"]),
                Arc::new(work::NewProjects(Counters::new(host))),
            )
        })
        .privacy_with(|host| privacy::entry(Counters::new(host)));
}
