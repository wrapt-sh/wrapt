//! wrapt-search integration tests: search. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod admin;
mod backfill;
mod consumer;
mod indexer;
mod indexer_batch;
mod indexer_pinned;
mod paging;
mod pool;
mod pool_queries;
mod privacy;
mod project_id;
mod project_search;
mod purge_module;
mod queue;
mod relevance;
mod schema;
mod search_cost;
mod visibility;
