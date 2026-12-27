//! The Google per-user calendar connector (SV3b, ADR-0015, ADR-0046).
//!
//! * [`GoogleConnector`] implements the SDK of `wrapt-integrations-api`: OAuth 2.0 with PKCE
//!   ([`oauth2`] types over this crate's own HTTP client), discovery through `userinfo` plus a
//!   calendar probe, the refresh grant and push-channel verification.
//! * [`map_event`] and [`bounded`] turn Google events into the minimised, size-bounded payloads
//!   of `integrations.google_calendar_event.synced` (D12).
//! * The composition root builds it with [`GoogleConnector::new`], registers
//!   [`GoogleConnector::connector`] with the core (or [`unconfigured`] without an OAuth client)
//!   and calls [`GoogleConnector::bind_host`].
//! * With the feature `fake`, [`fake::FakeGoogle`] is a Google on loopback for tests.

mod calendar;
mod channel;
pub mod client;
pub mod config;
mod connector;
mod mail;
mod meet;
pub mod minimize;
pub mod model;
mod oauth;
mod refresh;
mod sync;
mod sync_meet;
mod webhook;

#[cfg(feature = "fake")]
pub mod fake;

pub use config::{GoogleBuildError, GoogleSettings};
pub use connector::{GoogleConnector, MEET_STREAM, PROVIDER, STREAM, descriptor, unconfigured};
pub use minimize::{bounded, map_event};
pub use model::WireEvent;
pub use oauth::{CALENDAR_SCOPE, DRIVE_MEET_SCOPE, MEET_SCOPE};
