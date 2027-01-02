//! The tests that Boards has in `wrapt-app`, with Boards as a program of its own: the server is the
//! core without plugins and installs the package. The tests are the same files. What differs is
//! [`boards_form`], and the program is this test binary, so that it can follow the clock of a test.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CORE_ONLY=1`, `git` and `ssh-keygen`.

// A server with all plugins compiled in has Boards already.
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

mod boards_form;
#[path = "../../../../services/plugins/impl/tests/support/market.rs"]
mod market;
#[path = "../../../counters/tests/life/packages.rs"]
mod packages;
#[path = "../plugin/mod.rs"]
mod plugin;
mod program;
#[path = "../../../tasks/tests/form/server.rs"]
mod server;
#[path = "../../../../apps/app/tests/support/mod.rs"]
mod support;

#[path = "../../../../apps/app/tests/api/api_boards/mod.rs"]
mod api_boards;
#[path = "../../../../apps/app/tests/support/mcp_documents.rs"]
mod documents;
#[path = "../../../../apps/app/tests/mcp/mcp_boards.rs"]
mod mcp_boards;
