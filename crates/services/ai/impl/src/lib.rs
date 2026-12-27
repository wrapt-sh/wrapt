//! The `ai` service (SV5, ADR-0013).

#![warn(missing_docs)]

mod agent;
mod batch;
pub mod config;
pub mod metrics;
pub mod overrides;
pub mod privacy;
pub mod prompts;
pub mod provider;
pub mod registry;
pub mod request;
pub mod schema;
#[cfg(feature = "testing")]
pub mod testing;
pub mod web_search;

pub use config::{AiConfig, AnthropicConfig, LaneConfig};
pub use overrides::{
    EffectiveRoute, ROUTE_OVERRIDES, RouteOverride, RouteOverrides, route_overrides_spec,
};
pub use privacy::{AiPrivacy, privacy_entry};
pub use provider::anthropic::AnthropicProvider;
pub use provider::{Capabilities, Provider, ProviderError};
pub use registry::{Registration, Registry};

pub mod body;
mod gate;
pub mod pipeline;
pub mod record;

pub use body::{BodyRecord, BodySink, BodySinkError, NoopBodySink};
pub use pipeline::{Ai, OverrideSource, PipelineOptions};

/// The schema owned by the AI service.
pub const SCHEMA: wrapt_db::Schema = wrapt_db::Schema::new("ai");
/// Embedded, forward-only AI migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");
/// Registration for the platform migration plan.
#[must_use]
pub fn migrator_spec() -> wrapt_db::migrate::MigratorSpec {
    wrapt_db::migrate::MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}
