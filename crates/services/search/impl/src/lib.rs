//! Search (ADR-0011): the platform-owned lexical index.
//!
//! Modules feed it through [`wrapt_search_api::SearchProvider`]; this crate owns the schema
//! `search`, the indexer, the consumer that keeps the index current and the backfill job.

mod backfill;
mod consumer;
mod http;
mod indexer;
mod mcp;
mod normalize;
pub mod privacy;
mod project_sync;
mod providers;
mod query;
mod queue;

use wrapt_db::Schema;
use wrapt_db::migrate::MigratorSpec;

pub use backfill::{
    BackfillMode, JOB_KIND, KindOutcome, PAGE_SIZE, QUEUE, backfill_job, backfill_missing_schedule,
    backfill_nightly_schedule, run_kind,
};
pub use consumer::{CONSUMER_NAME, indexer_consumer};
pub use http::{routes, routes_with};
pub use indexer::{Hook, IndexHooks};
pub use indexer::{IndexError, IndexGate, IndexOutcome, IndexPermit, IndexResults, Indexer};
pub use mcp::{mcp_tools, mcp_tools_with};
pub use privacy::{SearchPrivacy, privacy_entry};
pub use project_sync::{
    BATCH as PROJECT_SYNC_BATCH, PROJECT_SYNC_JOB_KIND, ProjectSync, SyncBatch, SyncReport,
    project_sync_job, project_sync_schedule,
};
pub use providers::{Providers, ProvidersError};
pub use query::{
    Cursor, HiddenModules, ItemKey, Page, QueryHook, QueryHooks, Search, SearchDeps, request_hash,
};
pub use queue::{QUEUE_WAKE, QueueRunner};

/// The schema this crate owns.
pub const SCHEMA: Schema = Schema::new("search");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_migrator_belongs_to_the_search_schema() {
        assert_eq!(MIGRATOR.table_name.to_string(), "search._sqlx_migrations");
        assert_eq!(SCHEMA.name(), "search");
        assert_eq!(migrator_spec().schema().name(), "search");
    }
}
