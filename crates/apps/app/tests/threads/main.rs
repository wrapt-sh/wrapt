//! wrapt-app integration tests: threads. Each module is a former test binary.

// Without the plugins some helpers have no caller: their tests are not compiled.
#![cfg_attr(not(feature = "bundled-plugins"), allow(dead_code, unused_imports))]

#[path = "../support/mod.rs"]
mod support;
#[cfg(feature = "bundled-plugins")]
#[path = "../support/tasks_form.rs"]
mod tasks_form;

mod api_sandbox;
mod api_sandbox_internal;
mod attachments_e2e;
mod console;
mod egress_directory;
mod egress_e2e;
mod lima_runner;
mod local_runner;
mod loops_sandbox;
#[cfg(feature = "bundled-plugins")]
mod loops_tasks;
mod loops_world;
mod runner_admin;
mod runner_cloud_app;
mod runner_proxy;
mod terminal;
mod threads_e2e;
mod threads_github;
mod threads_inbox;
mod threads_internal;
mod threads_internet;
mod threads_mcp;
mod threads_pool_http;
mod threads_repo_discovery;
#[cfg(feature = "bundled-plugins")]
mod threads_sources;
mod threads_stream;
