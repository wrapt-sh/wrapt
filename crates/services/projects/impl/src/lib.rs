//! The projects registry (ADR-0112, PJ1a): projects, membership, module switches, resource
//! bindings, the currency guard contract and the rollout gate. It is a platform service, not a
//! module: no key prefix and no module switch of its own. Identity cannot depend on it, so the
//! registry implements identity's `ProjectsProvider` and the app registers it.
//!
//! This crate exports registration items and constructors; the root-owned adapter in
//! `wrapt-app` feeds them to the `AppBuilder` (ADR-0002 enforcement 2).

mod audit;
mod auto_activate;
mod cache;
mod consumer;
mod directory;
mod error;
mod events;
mod http;
mod membership;
mod provider;
mod repo;
mod router;
mod service;
mod settings;
mod startup;

use wrapt_db::Schema;
use wrapt_db::migrate::MigratorSpec;

pub use auto_activate::AutoActivation;
pub use cache::{LatePrincipalCache, PrincipalCache};
pub use consumer::{CONSUMER, eviction_consumer};
pub use events::module_events;
pub use http::routes;
pub use membership::{MembershipError, ProjectsMembership};
pub use service::{Projects, ProjectsConfig, ProjectsDeps};
pub use settings::{ISOLATION, setting_specs};
pub use startup::{CurrencyInit, IdentityUsers, UserSource, WorkspaceRoles};

/// The schema this crate owns.
pub const SCHEMA: Schema = Schema::new("projects");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}
