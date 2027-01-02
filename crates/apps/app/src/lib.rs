//! Wrapt composition root (ADR-0002, plan KR10a): configuration, the environment map, the
//! registration, wiring and startup checks that the `wrapt-server` and `wrapt-worker`
//! binaries share.
//!
//! * [`config::AppConfig`] and [`env`]: what the processes are configured with.
//! * [`AppBuilder`] and [`modules`]: registration of migrators, graph, events, jobs and (later)
//!   routes; modules reach it through root-owned adapters.
//! * [`build`] and [`build_with`]: open the pools and build [`Events`](wrapt_events::Events),
//!   [`Graph`](wrapt_graph::Graph), [`Identity`](wrapt_identity::Identity) and
//!   [`Mail`](wrapt_mail::Mail), then [`Jobs`](wrapt_jobs::Jobs), into an [`App`].
//! * [`http`]: the assembled HTTP app (`/auth`, the API, health, the OpenAPI document) and its
//!   server.
//! * [`App::startup_checks`]: the database matches the binary before anything listens or claims.
//! * [`audit::AuditSink`] and [`actor::IdentityActorGuard`]: identity's security audit and the
//!   job actor hook.

mod absent;
pub mod actor;
pub mod agent_catalog;
pub mod audit;
mod builder;
pub mod cli;
#[cfg(feature = "bundled-plugins")]
pub mod collector;
pub mod config;
pub mod demo;
pub mod egress;
pub mod env;
mod error;
pub mod events;
pub mod host_facts;
pub mod http;
mod identity_prune;
pub mod lima_runner;
pub mod lima_setup;
pub mod local_key;
pub mod local_runner;
mod mail;
pub mod mail_settings;
pub mod mcp;
pub mod migrate;
pub mod modules;
mod platform;
pub mod plugin_gate;
pub mod plugin_registrations;
mod plugins_gen;
mod privacy;
pub mod realtime;
pub mod relocation;
mod search;
pub mod seed;
#[cfg(feature = "bundled-plugins")]
pub mod seedpack;
mod services;
pub mod settings;
mod setup_env;
mod setup_sources;
mod startup;
pub mod supervise;
pub mod terminal;
mod wiring;
pub mod worker;

pub use builder::{AppBuilder, ModuleInfo, SeedFuture, ServerExtension};
pub use error::BuildError;
pub use mail::{SendTestEmailError, send_test_email};
#[cfg(feature = "bundled-plugins")]
pub use modules::ab::{
    ClickHouseExposureReader, ClickHouseExposureSubjects,
    exposure_subjects as ab_exposure_subjects, metric_source, privacy_handler as ab_privacy,
    subject_expander as ab_subject_expander,
};
#[cfg(feature = "bundled-plugins")]
pub use modules::analytics::StoreArchiveReader;
#[cfg(feature = "bundled-plugins")]
pub use modules::revenue::docker::{DockerRunner, DockerSettings};
#[cfg(feature = "bundled-plugins")]
pub use modules::revenue::service::ServiceRunner;
#[cfg(feature = "bundled-plugins")]
pub use modules::revenue::{StoreRawArchive, revenue_deps, revenue_service};
pub use services::AiHandle;
pub use services::plugin_delegations::{DelegationRefused, PluginDelegations};
pub use services::plugins::{first_party_catalog, graph_webhook_access};
pub use services::projects::{
    NON_SWITCHABLE, SWITCHABLE, activate_when_ready, auto_activate_job_pass,
};
pub use startup::{
    ClickHouseStatus, StartupError, StartupProblem, StartupReport, fallback_priced_deals_message,
};
pub use wiring::{
    App, AttachmentPolicies, FilesHandle, LocalBlob, Overrides, Platform, ProcessRole,
    Registration, build, build_with,
};
pub use wrapt_plugins::OfficialMarketplace;
