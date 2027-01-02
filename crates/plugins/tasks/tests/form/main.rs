//! The tests that Tasks has in `wrapt-app`, with Tasks as a program of its own: the server is the
//! core without plugins and installs the package. The tests are the same files. What differs is
//! [`tasks_form`], and the program is this test binary, so that it can follow the clock of a test.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CORE_ONLY=1`, `git` and `ssh-keygen`.
//!
//! Two files of Tasks there are not here: `tasks_crm_optional` and `unmerge_tasks` need the
//! plugins CRM and Directory in the server.

// A server with all plugins compiled in has Tasks already.
#![cfg(not(feature = "bundled-plugins"))]
#![allow(
    dead_code,
    unused_imports,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::print_stdout
)]

#[path = "../../../../services/plugins/impl/tests/support/market.rs"]
mod market;
#[path = "../../../counters/tests/life/packages.rs"]
mod packages;
#[path = "../plugin/mod.rs"]
mod plugin;
mod program;
mod server;
#[path = "../../../../apps/app/tests/support/mod.rs"]
mod support;
mod tasks_form;
mod trust;

#[path = "../../../../apps/app/tests/api/api_tasks/mod.rs"]
mod api_tasks;
#[path = "../../../../apps/app/tests/modules/ask_tasks.rs"]
mod ask_tasks;
#[path = "../../../../apps/app/tests/mcp/loops_agents.rs"]
mod loops_agents;
#[path = "../../../../apps/app/tests/mcp/loops_source.rs"]
mod loops_source;
#[path = "../../../../apps/app/tests/threads/loops_tasks.rs"]
mod loops_tasks;
#[path = "../../../../apps/app/tests/threads/loops_world.rs"]
mod loops_world;
#[path = "../../../../apps/app/tests/mcp/mcp_tasks.rs"]
mod mcp_tasks;
#[path = "../../../../apps/app/tests/modules/tasks_github.rs"]
mod tasks_github;
