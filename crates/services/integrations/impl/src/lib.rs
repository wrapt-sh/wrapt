//! The integrations service (ADR-0015, SV3): connections to external providers, their
//! envelope-encrypted write-only credentials, token refresh, the status machine and the circuit
//! breaker.
//!
//! * [`config`]: `[integrations]` settings;
//! * [`crypto`]: envelope encryption behind a [`KeyProvider`](crypto::KeyProvider);
//! * [`credentials`]: the write-only versioned secret store;
//! * [`Integrations`]: the handle (connections, status machine, refresh, gate, host);
//! * [`ingress`]: the webhook router; [`metrics`]: its counters;
//! * [`CallbackParams`], [`OAuthFailure`]: the generic OAuth engine (`Integrations::oauth_start`,
//!   `oauth_complete`);
//! * [`privacy`]: find, export, erase and expire (C15 shape);
//! * [`http`]: the status API router;
//! * [`jobs`]: queue, job kinds and schedules; [`events`]: event registration and subjects;
//! * `testing` (feature `testing`): a fake connector for this crate's and the connectors' tests.

mod action;
pub mod config;
mod connections;
pub mod credentials;
pub mod crypto;
mod deliveries;
mod error;
pub mod events;
mod gate;
mod host;
pub mod http;
pub mod ingress;
mod issued_tokens;
pub mod jobs;
pub mod local_key;
pub mod mail_secrets;
pub mod metrics;
mod move_probe;
mod oauth;
mod origin_bindings;
pub mod privacy;
mod refresh;
mod rows;
pub mod runner_secrets;
mod service;
mod status;
mod sync;
#[cfg(feature = "testing")]
pub mod testing;
mod util;

use wrapt_db::{Schema, migrate::MigratorSpec};

pub use config::{
    DigitalOceanConfig, GithubAppConfig, GoogleAdsConfig, GoogleConfig, GranolaConfig,
    IntegrationsConfig, KeyProviderKind, LinkedinAdsConfig, MetaAdsConfig, ProviderConfig,
    StripeConfig, ZoomConfig,
};
pub use connections::{EnsureReport, SYNC_KIND, credential_kind_for};
pub use credentials::{ActiveSecret, Credentials, INACTIVE_RETENTION_DAYS, PutOptions};
pub use deliveries::{DELIVERY_RETENTION_DAYS, PROCESS_DELIVERY_KIND};
pub use error::{CoreError, CoreResult};
pub use events::{
    connection_acl, connection_subject, derive_uuid, emit as emit_event, emit_item,
    emit_item_in_projects, external_ref, item_subject, module_events, provider_subject,
};
pub use gate::{BASE_COOLDOWN_SECS, DbGate, FAILURES_TO_OPEN, MAX_COOLDOWN_SECS, cooldown_secs};
pub use issued_tokens::{IssuedTokensRun, MAX_ATTEMPTS as ISSUED_TOKEN_MAX_ATTEMPTS};
pub use jobs::{
    ISSUED_TOKENS_KIND, POLL_KIND, RECONCILE_KIND, REFRESH_SWEEP_KIND, error_code,
    issued_tokens_job, issued_tokens_schedule, job_error, poll_job, poll_schedule,
    process_delivery_job, queue_spec, reconcile_job, reconcile_schedule, refresh_job,
    refresh_sweep_job, refresh_sweep_schedule, sync_job, sync_job_spec,
};
pub use metrics::{IngressMetrics, IngressSnapshot};
pub use oauth::{
    CallbackParams, FeatureOutcome, OAuthCompleted, OAuthFailure, OAuthOptions, REVOKE_BUDGET,
    STATE_TTL_SECS, return_to_allowed,
};
pub use privacy::{IntegrationsPrivacy, privacy_entry};
pub use refresh::{
    REFRESH_AHEAD_SECS, REFRESH_KIND, REFRESH_ON_USE_SECS, RefreshedToken, access_kind,
};
pub use rows::ConnRow;
pub use service::{Integrations, IntegrationsBuildError, IntegrationsDeps, WeakIntegrations};
pub use status::StatusChange;
pub use sync::SyncArgs;

/// The schema owned by the integrations service.
pub const SCHEMA: Schema = Schema::new("integrations");

/// Embedded forward-only integrations migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registration for the platform migration plan.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The queue every integrations job runs on.
pub const QUEUE: &str = "integrations";
