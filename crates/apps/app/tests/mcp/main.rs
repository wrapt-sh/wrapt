//! wrapt-app integration tests: mcp. Each module is a former test binary.

#[path = "../support/mcp_documents.rs"]
mod documents;
#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod mcp_ab;
mod mcp_boards;
mod mcp_campaigns;
mod mcp_comments;
mod mcp_crm;
mod mcp_inbox_review;
mod mcp_loops;
mod mcp_meetings;
mod mcp_notes;
mod mcp_product;
mod mcp_projects;
mod mcp_search;
mod mcp_tasks;
mod mcp_web;
