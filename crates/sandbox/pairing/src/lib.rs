//! The OV4b runner pairing protocol: a pure library shared by the core
//! (`wrapt-threads`) and the machine (`wrapt-sandbox`).
//!
//! * [`key`]: the machine's Ed25519 identity and its OpenSSH SHA-256 fingerprint (D1);
//! * [`code`]: the one-time pairing code (D2);
//! * [`metadata`]: the canonical encoding of what the core records about a machine (D2, B1);
//! * [`handshake`]: protocols `pair.v1`, `pair.v2` (OV4c) and `pair.v2-token` (OV4d2), the code handshake between Wrapt
//!   and the machine (D2);
//! * [`claim`]: the pairing token and the claim and status signatures (D3, D4);
//! * [`proof`]: the `Wrapt-Runner-Proof` header of a paired runner's requests (D6);
//! * `discovery` (feature): mDNS advertise and browse (D8);
//! * `server` and `client` (features): the machine's pairing listener and Wrapt's dial (D2).
//!
//! Signatures and MACs are always computed over the exact strings that travel on the wire.

pub mod claim;
pub mod code;
pub mod handshake;
pub mod key;
pub mod metadata;
pub mod proof;
mod wire;

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "discovery")]
pub mod discovery;
#[cfg(feature = "server")]
pub mod server;

pub use claim::{
    ClaimError, ClaimRequest, PairingState, PairingToken, StatusRequest, StatusResponse,
    VerifiedClaim, sign_claim, sign_status, verify_claim, verify_status,
};
pub use code::{CODE_TTL, MAX_WRONG, PairingCode};
pub use handshake::{
    ClientHandshake, HandshakeError, HelloRequest, HelloResponse, JoinError, JoinRequest,
    JoinResponse, Joined, LinkDirection, LinkInfo, MachineSession, PROTOCOL, PROTOCOL_V2,
    PROTOCOL_V2_TOKEN, VerifiedMachine,
};
pub use key::{Error, MachineKey, PublicKey};
pub use metadata::{K8sSettings, Metadata, MetadataError, canonical_json, parse_canonical};
pub use proof::{PROOF_HEADER, ProofCheck, sign_proof, verify_proof};

/// The pairing port a machine listens on (D2).
pub const DEFAULT_PAIR_PORT: u16 = 8097;
/// How far a signed timestamp may be from the verifier's clock, in seconds (D3, D4, D6).
pub const CLOCK_WINDOW_SECS: i64 = 300;
