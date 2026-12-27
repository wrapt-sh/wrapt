//! The Granola connector (ADR-0047, CC1).
//!
//! * [`model`]: Granola's JSON objects and their mapping to the domain types of
//!   `wrapt_integrations_api::granola`. The private parts of a note (`private_notes_*`,
//!   `attachments`) have no field there, so they cannot leak.
//! * [`client`]: the thin REST client: a bearer key, a base URL per connection, every call admitted
//!   and reported through the `CallGate`, Granola's answers mapped to `ConnectorError`s.
//! * [`config`]: the connection's config and the base URL rule.
//! * [`connector`]: [`GranolaConnector`] (descriptor, connect, rediscover).
//! * [`sync`]: the `granola_note` and `granola_note_changes` streams.
//! * [`notes`]: the `GranolaNotes` domain read.
//! * `fake` (feature `fake`): a deterministic fake Granola API on loopback and fictional fixtures.

pub mod client;
pub mod config;
pub mod connector;
#[cfg(feature = "fake")]
pub mod fake;
pub mod model;
pub mod notes;
pub mod sync;

pub use connector::{GranolaConnector, ReadLimits};
