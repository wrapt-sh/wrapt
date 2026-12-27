//! The Loops contract: DTOs, commands, enums, events, errors, the service trait and the sandbox
//! host port.
//!
//! Other modules and the SPA's client generator depend on this crate without pulling in the
//! database or the HTTP stack (ADR-0002).
#![warn(missing_docs)]

mod dto;
mod enums;
mod error;
mod events;
mod host;
mod service;

pub use dto::*;
pub use enums::*;
pub use error::LoopsError;
pub use events::*;
pub use host::{HostError, HostRun, LoopRunHost, LoopRunRequest};
pub use service::LoopsService;

use wrapt_core::refs::Prefix;

wrapt_core::id!(
    /// Id of a loop (`loops.loop`).
    pub LoopId
);
wrapt_core::id!(
    /// Id of a loop version (`loops.loop_version`).
    pub LoopVersionId
);
wrapt_core::id!(
    /// Id of a trigger (`loops.trigger`).
    pub TriggerId
);
wrapt_core::id!(
    /// Id of a run (`loops.run`).
    pub RunId
);

/// The loop key prefix, `L-1`; runs are its children, `L-1/run-3`.
pub const PREFIX: Prefix = Prefix::new("L");
/// The module id and first segment of Loops event types and scopes.
pub const MODULE: &str = "loops";
/// The REST collection and realtime collection topic name.
pub const COLLECTION: &str = "loops";
/// The child kind of a run in the link graph.
pub const RUN_CHILD: &str = "run";

/// The longest instructions of a version, in characters.
pub const MAX_INSTRUCTIONS: usize = 20_000;
/// The longest loop name, in characters.
pub const MAX_NAME: usize = 200;
/// The most parallel runs of one loop.
pub const MAX_PARALLEL: u32 = 5;
/// The longest sandbox wall clock, in minutes.
pub const MAX_SANDBOX_MINUTES: u32 = 240;
