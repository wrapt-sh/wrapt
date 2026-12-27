//! The DigitalOcean connector (OV4d, ADR-0125 section 3, ADR-0015).
//!
//! * [`DigitalOceanConnector`] implements the SDK of `wrapt-integrations-api`: OAuth 2.0 with PKCE
//!   and single-use refresh tokens, discovery through `GET /v2/account`, org and user scope.
//! * It also implements [`CloudServers`](wrapt_integrations_api::CloudServers), the only way the
//!   Threads module reaches a cloud provider; the ownership check of every call runs there.
//! * The composition root builds it with [`DigitalOceanConnector::new`], registers
//!   [`DigitalOceanConnector::connector`] with the core (or [`unconfigured`] without an OAuth
//!   client) and calls [`DigitalOceanConnector::bind_host`].
//! * With the feature `fake`, [`fake::FakeDigitalOcean`] is a DigitalOcean on loopback for tests.

mod client;
mod cloud;
pub mod config;
mod connector;
mod model;
mod oauth;
mod refresh;

#[cfg(feature = "fake")]
pub mod fake;

pub use config::{DigitalOceanBuildError, DigitalOceanSettings};
pub use connector::{DigitalOceanConnector, PROVIDER, descriptor, unconfigured};
