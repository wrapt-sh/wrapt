//! `wrapt-directory`: the Directory plugin (ADR-0126).
//!
//! This crate owns the `directory` schema. In this release it exports the schema, its
//! migrator and the write and read implementations of `wrapt-directory-api`. Everything else
//! is `pub(crate)` (ADR-0002 enforcement 2).

use wrapt_db::Schema;
use wrapt_db::migrate::MigratorSpec;

/// The schema this crate owns.
pub const SCHEMA: Schema = Schema::new("directory");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

mod backfill;
mod creation;
mod drift;
mod ensure;
mod exports;
mod extensions;
mod fields;
mod functions;
mod http;
mod legacy;
mod merge;
mod openers;
mod peek;
mod privacy;
mod programs;
mod purge;
mod reads;
mod registration;
mod resolver;
mod search;
mod source;
mod source_statements;
mod writes;

pub use backfill::{BackfillSource, BackfillSources, SOURCE_BACKFILL_KIND, source_backfill_job};
pub use creation::SourceActivities;
pub use drift::{
    DRIFT_CHECK_KIND, DirectoryDrift, DriftMode, DriftReport, drift_check_job,
    drift_check_schedules,
};
pub use exports::DirectoryExporter;
pub use extensions::{ExtensionCatalog, PluginExtensions};
pub use http::{DirectoryHttp, DirectoryHttpDeps, routes};
pub use merge::DirectoryMerger;
pub use openers::OpenersCheck;
pub use privacy::{
    DirectoryPrivacyHandler, DirectorySubjectResolver, PERSON_TRASH_RULE, privacy_entry,
};
pub use programs::{admit_program, dismiss_program};
pub use purge::{
    DELETE_ORDER, DirectoryPluginPurge, DirectoryServicePluginPurge, clear_purge_fence_before,
};
pub use reads::DirectoryReader;
pub use registration::{module_events, module_graph};
pub use resolver::ResolverConfig;
pub use search::search_provider;
pub use source::registry_source;
pub use writes::DirectoryWriter;
