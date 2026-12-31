//! wrapt-jobs integration tests: jobs. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod actor;
mod admin;
mod cancel;
mod concurrency;
mod dst;
mod enqueue;
mod grants;
mod idle_poll;
mod module_schedules;
mod ordering;
mod outcomes;
mod plugin_schedules;
mod privacy;
mod purge;
mod queue_wake;
mod rate_limit;
mod reaper;
mod registry;
mod retention_logs;
mod scheduler;
mod schema;
mod shutdown;
mod singleton;
mod testkit;
mod worker;
mod workflow_admin;
mod workflow_cancel;
mod workflow_deadline;
mod workflow_failures;
mod workflow_ops;
mod workflow_recovery;
mod workflow_registry;
mod workflow_schema;
mod workflow_signals;
mod workflow_span;
mod workflow_start;
mod workflow_steps;
mod workflow_versions;
