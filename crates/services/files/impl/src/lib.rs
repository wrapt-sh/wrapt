//! Implementation of the platform `files` service (ADR-0014, SV2).
//!
//! This crate exports only registration items and constructors; the root-owned adapter in
//! `wrapt-app` feeds them to the `AppBuilder` (ADR-0002 enforcement 2).

mod audit;
pub mod config;
mod error;
mod events;
mod http;
mod ingest;
mod jobs;
pub mod keys;
pub mod limits;
pub mod media;
mod media_origin;
mod media_service;
pub mod owner;
mod privacy;
mod purge;
mod repo;
pub mod retention;
mod service;
pub mod sniff;
pub mod store;
#[cfg(feature = "testing")]
pub mod testing;

use wrapt_db::Schema;
use wrapt_db::migrate::MigratorSpec;

pub use config::{
    CredentialsMode, FilesBackend, FilesConfig, FilesLimits, LocalConfig, MediaConfig, S3Config,
    ToolchainMode,
};
pub use events::module_events;
pub use http::routes;
pub use jobs::{sweep_job, sweep_schedule};
pub use media_origin::media_origin;
pub use privacy::{FilesPrivacy, privacy_entry};
pub use service::{FilesDeps, service};
pub use store::local::blob::blob_router;
pub use store::local::sweep::{SweepReport, spawn_sweeper};
pub use store::{
    BucketSetup, ByteStream, LocalDiskStore, ObjectEntry, ObjectHead, ObjectStore, ObjectStream,
    S3Store, StoreError, StoreResult, StoredPart, UnavailableStore, ensure_buckets,
};
pub use wrapt_files_api::OwnerErasure;

/// The schema this crate owns.
pub const SCHEMA: Schema = Schema::new("files");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}
