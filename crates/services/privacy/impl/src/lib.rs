//! The privacy service (ADR-0019, SV7): requests, tombstones, the retention sweeper, legal holds,
//! retention overrides and consent records.
//!
//! * [`Privacy`]: the handle; its methods authorize themselves (admin, plus step-up where the
//!   plan marks it), and `impl PrivacyService` answers other modules;
//! * [`requests`]: intake, verify, reject, close, retry, get, list;
//! * [`fanout`]: tasks, `execute_task`, the tombstone ledger and the export assembly;
//! * [`export`]: the access-export download, filtered by the downloader's rights;
//! * [`sweep`], [`holds`], [`retention`], [`deadlines`], [`restore`], [`consent`];
//! * [`http`]: the admin REST API (`routes`);
//! * [`jobs`]: queue, job kinds, constructors and schedules; [`events`]: event registration;
//! * [`own_handler`]: the service's own C15 handler and registry entry ([`privacy_entry`]);
//! * [`store`]: the object-store seam and a memory store; [`metrics`];
//! * [`config`]: `[privacy]` settings (the tombstone pepper);
//! * [`tombstone`]: keyed hashes of erased identifiers;
//! * [`seal`]: AES-256-GCM sealing of the replay record under a key derived from the pepper.

mod audit;
pub mod config;
pub mod consent;
pub mod deadlines;
pub mod error;
pub mod events;
pub mod export;
pub mod fanout;
pub mod holds;
pub mod http;
pub mod jobs;
pub mod metrics;
pub mod own_handler;
pub mod plugin_pressure;
pub mod requests;
pub mod restore;
pub mod retention;
pub mod retention_logs;
mod rows;
pub mod seal;
mod service;
pub mod store;
pub mod sweep;
pub mod tombstone;

use wrapt_db::{Schema, migrate::MigratorSpec};

pub use config::PrivacyConfig;
pub use deadlines::DeadlineReport;
pub use error::{AdminResult, PrivacyAdminError};
pub use events::module_events;
pub use fanout::{TaskOutcome, WAIT_SNOOZE};
pub use jobs::{
    ASSEMBLE_KIND, DEADLINES_KIND, EXPIRE_KIND, HANDLE_KIND, LEDGER_KIND, QUEUE, SWEEP_KIND,
    assemble_export_job, deadlines_job, deadlines_schedule, expire_job, handle_request_job,
    ledger_job, queue_spec, sweep_job, sweep_schedule,
};
pub use metrics::{PrivacyMetrics, PrivacySnapshot};
pub use own_handler::privacy_entry;
pub use plugin_pressure::{AssertedData, AssertedEntities, DataPressure, OwnedEntities};
pub use service::{AdminDirectory, Privacy, PrivacyDeps};
pub use store::{MemoryStore, PrivacyStore, StoreBucket, StoreError};
pub use sweep::ExpireOutcome;

/// The schema owned by the privacy service.
pub const SCHEMA: Schema = Schema::new("privacy");

/// Embedded forward-only privacy migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registration for the platform migration plan.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}
