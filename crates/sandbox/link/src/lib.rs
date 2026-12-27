//! The OV4c runner link: a pure protocol library shared by the core
//! (`wrapt-threads`) and the machine (`wrapt-sandbox`).
//!
//! * [`key`]: the link key, a pinned peer key and its OpenSSH forms (D1);
//! * [`tls`]: pinned mutual TLS 1.3 with self-signed Ed25519 certificates (D1);
//! * [`preface`]: the JSON version negotiation inside the TLS session (D2);
//! * [`agent`]: the agent stream's HTTP/2 channel, the `wrapt-agent.v1` wire types and the
//!   install grant (OV4g2);
//! * [`streams`]: the stream kinds, the policy and the byte stream of one HTTP/2 stream (D3);
//! * [`link`]: the runner and Wrapt ends of the multiplexer and the one-link-per-pairing slots (D3);
//! * [`backoff`]: the reconnect schedule (D6);
//! * `upgrade` (feature `client`): the HTTP upgrade a runner uses to dial Wrapt (D6, D8).
//!
//! The runner is always the HTTP/2 client and Wrapt the HTTP/2 server, whichever side dialed
//! TCP; every stream is opened by the runner.

use std::time::Duration;

pub mod agent;
pub mod backoff;
mod error;
pub mod key;
pub mod link;
pub mod moved;
pub mod preface;
pub mod streams;
pub mod tls;
#[cfg(feature = "client")]
pub mod upgrade;

pub use backoff::{Backoff, BackoffPreset};
pub use error::LinkError;
pub use key::{LinkKey, PeerKey};
pub use link::{LinkSlots, PairingCheck, RunnerLink, WraptLink, runner_start, wrapt_start};
pub use preface::{
    AcceptedState, EndedState, MovedDirection, MovedNotice, PREFACE_MAX, Preface, PrefaceAnswer,
    Refusal, UpdateSide, negotiate,
};
pub use streams::{LinkIo, LinkStream, OpenError, StreamKind, StreamPolicy};
pub use tls::{
    PinVerifier, accept_tls, client_config, client_config_with_verifier, dial_tls, peer_key_of,
    server_config_any_ed25519, server_config_pinned, server_config_with_verifier, tls_accept,
    tls_connect,
};
#[cfg(feature = "client")]
pub use upgrade::{UPGRADE_PATH, UpgradeTls, upgrade_dial, upgrade_dial_via, upgrade_dial_with};

/// The ALPN protocol both sides require.
pub const ALPN: &[u8] = b"wrapt-link";
/// The link versions this build speaks (ADR-0117 §2). Version 2 adds the `moved` answer
/// (OV4g); version 3 adds the `/agent` stream (OV4g2).
pub const SUPPORTED_VERSIONS: &[u16] = &[1, 2, 3];
/// A TLS handshake must finish within this time (D1).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Most concurrent streams per link (D1).
pub const MAX_STREAMS: u32 = 256;
/// h2 PING interval (D3). A liveness setting, not tested as a timing.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
/// A link that misses this many PINGs is closed (D3).
pub const KEEPALIVE_MISSES: u32 = 2;
