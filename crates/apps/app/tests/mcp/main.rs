//! wrapt-app integration tests: mcp. Each module is a former test binary.

// Without the plugins some helpers have no caller: their tests are not compiled.
#![cfg_attr(not(feature = "bundled-plugins"), allow(dead_code, unused_imports))]

#[cfg(feature = "bundled-plugins")]
#[path = "../support/boards_form.rs"]
mod boards_form;
#[path = "../support/mcp_documents.rs"]
mod documents;
#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;
#[cfg(feature = "bundled-plugins")]
#[path = "../support/tasks_form.rs"]
mod tasks_form;

mod loops_agents;
#[cfg(feature = "bundled-plugins")]
mod loops_source;
#[cfg(feature = "bundled-plugins")]
mod mcp_ab;
#[cfg(feature = "bundled-plugins")]
mod mcp_boards;
#[cfg(feature = "bundled-plugins")]
mod mcp_campaigns;
mod mcp_comments;
#[cfg(feature = "bundled-plugins")]
mod mcp_crm;
mod mcp_inbox_review;
mod mcp_loops;
#[cfg(feature = "bundled-plugins")]
mod mcp_meetings;
#[cfg(feature = "bundled-plugins")]
mod mcp_notes;
#[cfg(feature = "bundled-plugins")]
mod mcp_product;
mod mcp_projects;
mod mcp_search;
#[cfg(feature = "bundled-plugins")]
mod mcp_tasks;
#[cfg(feature = "bundled-plugins")]
mod mcp_web;
