//! The link between Wrapt and a plugin that runs as a program of its own, for both sides.
//!
//! Wrapt and the plugin talk JSON over HTTP/1.1 on two Unix sockets: Wrapt calls the plugin on
//! one, the plugin calls Wrapt on the other. This crate holds what both must agree on:
//!
//! * [`start`]: the document a plugin reads from its standard input when it starts;
//! * [`socket`]: the folder of the sockets, which only the server's user can open;
//! * [`sign`]: the key of one start, and the signature every request and answer carries;
//! * [`caller`]: who a call is for, complete, by value and valid for 30 seconds;
//! * [`client`] and [`server`]: sending and accepting signed requests, with their limits;
//! * [`wire`]: the paths and the documents that travel on them.

pub mod caller;
pub mod client;
pub mod server;
pub mod sign;
pub mod socket;
pub mod start;
pub mod wire;

pub use caller::{Caller, CallerError, Rights, Sealer};
pub use client::{Answer, Call, Link, LinkError, Opened, Pipe};
pub use server::{CallerOf, Guard, IdempotencyKey};
pub use sign::{Side, StartKey};
pub use socket::SocketDir;
pub use start::{Mode, Start};

/// The most bytes of a request's or an answer's body, unless a call allows its answer more.
pub const MAX_BODY: usize = 10 * 1024 * 1024;

/// The most bytes of the answer to `privacy/export`: everything a plugin holds about one person is
/// one answer. The limit is only there for a program that never stops writing.
pub const MAX_EXPORT: usize = 512 * 1024 * 1024;

/// How long one call may take, unless its path says otherwise.
pub const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
