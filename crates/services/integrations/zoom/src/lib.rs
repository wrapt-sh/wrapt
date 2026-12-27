//! The Zoom Server-to-Server OAuth connector (ADR-0015, CC1b D7).
//!
//! * [`config`]: the connector's settings (the app's credentials from server configuration) and
//!   the base URL rule.
//! * [`model`]: Zoom's JSON objects, reduced to the fields the connector uses. Topics, host ids
//!   and emails have no field there, so they cannot leak into items or events.
//! * [`client`]: the REST client: a bearer token from the connection's `TokenSource`, every call
//!   admitted and reported through the `CallGate`, Zoom's answers mapped to `ConnectorError`s,
//!   and the streaming download client.
//! * [`token`]: the `account_credentials` grant.
//! * [`connector`]: [`ZoomConnector`] (descriptor, connect, rediscover, the `TokenRefresher`).
//! * [`sync`]: the `zoom_recording` stream.
//! * [`recordings`]: the `ZoomRecordings` domain read.
//! * `fake` (feature `fake`): a Zoom API and CDN on loopback with generated media.

pub mod client;
pub mod config;
pub mod connector;
#[cfg(feature = "fake")]
pub mod fake;
pub mod model;
pub mod recordings;
pub mod sync;
pub mod token;

pub use config::ZoomSettings;
pub use connector::{PROVIDER, ZoomConnector, descriptor, unconfigured};
pub use sync::STREAM;
