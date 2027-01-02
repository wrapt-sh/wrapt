//! The plugins service (ADR-0115, PL1b): install state of every plugin.
//!
//! This crate exports registration items and constructors; the root-owned adapter in
//! `wrapt-app` feeds them to the `AppBuilder` (ADR-0002 enforcement 2).

mod audit;
mod catalog;
mod content;
mod error;
mod fetch;
mod http;
mod http_market;
mod http_service;
mod install;
mod marketplace;
mod official;
mod policy;
mod privacy;
mod process;
mod repo;
mod service;
mod service_tier;
mod updates;

use wrapt_db::Schema;
use wrapt_db::migrate::MigratorSpec;

pub use catalog::{CatalogEntry, PluginCatalog};
pub use http::routes;
pub use http_service::service_routes;
pub use official::{OFFICIAL_MARKETPLACE, official_marketplace};
pub use policy::{DEFAULT_STORE_DIR, PluginsPolicy, StaticPolicy};
pub use privacy::{PluginsPrivacy, privacy_entry};
pub use process::{
    CallError, CoreSide, Destination, Hold, Instance, KeptProgram, MoveProblem, Mover, Offer,
    OffersHook, OwnRecord, PROGRAMS, Place, PluginCall, PluginCarrier, PluginSocket,
    ProcessPrivacy, ProcessTools, Programs, ProgramsDeps, SchemaDumps, SharedData, ShellParts,
    WeakPrograms, WebSocketPath, arriving_folder, delete_packages, described_settings, drop_places,
    forward_routes, kept_programs, lasting, places_in, this_server,
};
pub use service::{ChangeHook, CorePath, InstalledPlugin, Plugins, PluginsDeps};
pub use service_tier::{
    ApprovedEndpoint, DeliveryGate, DeliveryHold, HealthReport, LatePlugins, Method,
    PLUGIN_EVENT_PUBLISHED, PluginEventPublishedV1, SERVICE_TOOL_CALL_KIND, ServiceCallError,
    ServiceClient, ServiceRequest, ServiceResponse, ServiceRuntime, WEBHOOKS_DISABLED,
    WebhookAccess, WebhooksDisabledV1, module_events, retry_delay_secs, service_tool_handler,
    webhook_consumer,
};

pub use updates::ChecksReport;
pub use wrapt_plugin_sdk::official::{Checkpoint, OfficialMarketplace};

/// The schema this crate owns.
pub const SCHEMA: Schema = Schema::new("plugins");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}
