//! The move contract (OV4f, ADR-0125 section 5). Code says "relocation" because `move` is a Rust
//! keyword; the UI, the API paths, the protocol and the docs say "move".
//!
//! * [`Mode`], [`AttemptState`], [`ReceiveState`], [`Step`], [`FailureReason`]: the vocabulary of
//!   the two state machines (plan D1);
//! * [`manifest`]: the manifest of the bundle `wrapt-move-bundle.v1` (plan D4, D5);
//! * [`protocol`]: the messages of the move protocol `wrapt-move.v1` (plan D3).

pub mod manifest;
pub mod protocol;
mod servers;
mod state;
pub mod target_env;

pub use manifest::{
    BucketEntry, InventoryBinding, InventorySignIn, KeyEntry, LeftHomeV1, Manifest, MigrationEntry,
    MovedPlugin, OriginInventoryV1, StoreEntry, check_value_is_well_formed,
};
pub use servers::{AddressKind, ServerProvider, ServerState, Via};
pub use state::{AttemptState, FailureReason, KeyProbe, Mode, ReceiveState, Step, ThreadDecision};
pub use target_env::{
    PROXY_KEY_SHA256, PROXY_PEERS, chart_target_env, compose_target_env, env_file_text,
    proxy_key_env, setup_env, target_env,
};

/// The id of the relocation service (its schema and its audit and error namespace).
pub const MODULE: &str = "relocation";
/// The move protocol the two servers speak.
pub const PROTOCOL: &str = "wrapt-move.v1";
/// The format of the move bundle.
pub const BUNDLE_FORMAT: &str = "wrapt-move-bundle.v1";
