//! Integration tests of the Boards module on a real Postgres database (`WRAPT_TEST_DATABASE_URL`):
//! one test binary, one module per topic.

mod agent_actor;
mod agent_handler;
mod agent_layout;
mod agent_service;
mod audit_database_indexes;
mod authz;
mod collab;
mod comments;
mod crud;
mod demo;
mod events;
mod files;
mod folders;
mod lifecycle;
mod matrix;
mod parity;
mod plugin;
mod pool_of_one;
mod privacy;
mod projection;
mod projects;
mod purge_claim;
mod real_docs;
mod schema;
mod sharing;
mod shortcuts;
mod support;
mod templates;
mod thumbnail;
mod v1_items;
mod versions;
mod viewer_history;
