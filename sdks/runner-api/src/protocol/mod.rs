//! `runner.v1` (ADR-0117 section 2): the protocol version and the JSON-RPC method names. They
//! are the `SandboxProvider` method names plus the guest relay. The names, the JSON-RPC
//! envelopes (`rpc`), the error mapping (`error`) and the message types (`messages`) live here;
//! the stdio server and the host client are in `wrapt-runner-sdk`.

mod error;
mod messages;
mod rpc;

pub use error::*;
pub use messages::*;
pub use rpc::*;

/// The largest frame (one JSON-RPC line, without its newline) either side accepts.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// The `runner.v1` protocol version, negotiated in `initialize`.
pub const PROTOCOL_VERSION: u32 = 1;

pub const METHOD_INITIALIZE: &str = "initialize";
pub const METHOD_CAPABILITIES: &str = "capabilities";
pub const METHOD_CLAIM: &str = "claim";
pub const METHOD_CREATE_WORKSPACE: &str = "create_workspace";
pub const METHOD_ATTACH: &str = "attach";
pub const METHOD_DETACH: &str = "detach";
pub const METHOD_TERMINATE: &str = "terminate";
pub const METHOD_SNAPSHOT: &str = "snapshot";
pub const METHOD_DELETE_WORKSPACE: &str = "delete_workspace";
pub const METHOD_DELETE_SNAPSHOT: &str = "delete_snapshot";
pub const METHOD_INVENTORY: &str = "inventory";
pub const METHOD_PUT_RUNTIME_FILE: &str = "put_runtime_file";
pub const METHOD_REMOVE_RUNTIME_FILES: &str = "remove_runtime_files";
/// Opens the guest relay; the answer is a session id.
pub const METHOD_GUEST_OPEN: &str = "guest.open";
/// Notification carrying one JSON line of the relay, in both directions.
pub const METHOD_GUEST_LINE: &str = "guest.line";
/// Notification, host to runner: the host dropped every `tx` sender (input half-close).
pub const METHOD_GUEST_EOF: &str = "guest.eof";
/// Notification, both ways: the relay session ended completely.
pub const METHOD_GUEST_CLOSE: &str = "guest.close";
/// Conformance probes; served only when `initialize` asked for them.
pub const METHOD_CONFORMANCE_WRITE_DATA_FILE: &str = "conformance.write_data_file";
pub const METHOD_CONFORMANCE_READ_DATA_FILE: &str = "conformance.read_data_file";
pub const METHOD_CONFORMANCE_READ_RUNTIME_FILE: &str = "conformance.read_runtime_file";
pub const METHOD_CONFORMANCE_WORKSPACE_FILES: &str = "conformance.workspace_files";
pub const METHOD_CONFORMANCE_SNAPSHOT_FILES: &str = "conformance.snapshot_files";
pub const METHOD_CONFORMANCE_PUBLISH_CHANNEL_IMAGE: &str = "conformance.publish_channel_image";
pub const METHOD_CONFORMANCE_RESTORE_CHANNEL_IMAGES: &str = "conformance.restore_channel_images";
pub const METHOD_CONFORMANCE_NEW_INSTANCE: &str = "conformance.new_instance";

/// Every method of version 1, in the order of the trait.
pub const METHODS: [&str; 25] = [
    METHOD_INITIALIZE,
    METHOD_CAPABILITIES,
    METHOD_CLAIM,
    METHOD_CREATE_WORKSPACE,
    METHOD_ATTACH,
    METHOD_DETACH,
    METHOD_TERMINATE,
    METHOD_SNAPSHOT,
    METHOD_DELETE_WORKSPACE,
    METHOD_DELETE_SNAPSHOT,
    METHOD_INVENTORY,
    METHOD_PUT_RUNTIME_FILE,
    METHOD_REMOVE_RUNTIME_FILES,
    METHOD_GUEST_OPEN,
    METHOD_GUEST_LINE,
    METHOD_GUEST_EOF,
    METHOD_GUEST_CLOSE,
    METHOD_CONFORMANCE_WRITE_DATA_FILE,
    METHOD_CONFORMANCE_READ_DATA_FILE,
    METHOD_CONFORMANCE_READ_RUNTIME_FILE,
    METHOD_CONFORMANCE_WORKSPACE_FILES,
    METHOD_CONFORMANCE_SNAPSHOT_FILES,
    METHOD_CONFORMANCE_PUBLISH_CHANNEL_IMAGE,
    METHOD_CONFORMANCE_RESTORE_CHANNEL_IMAGES,
    METHOD_CONFORMANCE_NEW_INSTANCE,
];
