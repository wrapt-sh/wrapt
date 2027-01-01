//! The console service (ADR-0053 as built, AG4): schema `console`, tickets, SSH certificates,
//! previews and the gateway's internal API. Built in plan group G3.
#![warn(missing_docs)]

mod audit;
mod config;
mod error;
mod events;
mod http;
mod managed;
pub mod privacy;
mod recordings;
pub mod retention_logs;
mod service;
mod ssh;
mod store;
#[cfg(feature = "testing")]
pub mod testing;

pub use config::{ConsoleConfig, SshConfig};
pub use error::ConsoleError;
pub use events::module_events;
pub use http::{problem_response, routes};
pub use managed::{LiveGateway, ManagedGateway, NoRoom, OpenTerminal, TerminalLimits};
pub use privacy::{ConsolePrivacy, privacy_entry};
pub use recordings::RecordingTiming;
pub use service::{ConsoleDeps, ConsoleService, GatewayCtx, PreviewTouch};
pub use ssh::{GeneratedSshCa, generate_ssh_ca};
pub use store::{RecordingStore, StoreError};

use wrapt_db::{Schema, migrate::MigratorSpec};

/// Schema owned by the console service.
pub const SCHEMA: Schema = Schema::new("console");
/// Embedded forward-only migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");
/// Registers the service's migrator with the composition root.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}
