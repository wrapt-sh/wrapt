//! The Tasks contract (C1, C2): commands, reader DTOs, bounded events and the service trait.
//!
//! Other modules depend on this crate without importing the Tasks database or HTTP stack
//! (ADR-0002). Service methods authorize their caller and use the clock in its context.
#![warn(missing_docs)]

mod dto;
mod enums;
mod error;
mod events;
mod patch;
mod service;

pub use dto::*;
pub use enums::*;
pub use error::TasksError;
pub use events::*;
pub use service::{RemoteTasksService, TasksService, serve_tasks_service};

use wrapt_core::refs::Prefix;

wrapt_core::id!(
    /// Id of a task (`tasks.task`), allocated before its first write.
    pub TaskId
);
wrapt_core::id!(
    /// Id of a label (`tasks.label`).
    pub LabelId
);
wrapt_core::id!(
    /// Id of a relation (`tasks.relation`).
    pub RelationId
);

/// The version of the contract [`TasksService`] between programs. A change that an older caller
/// or an older Tasks does not understand gets a new number.
pub const CONTRACT_VERSION: u32 = 1;

/// The task key prefix, `T-1`.
pub const PREFIX: Prefix = Prefix::new("T");
/// The module id and first segment of Tasks event types and scopes.
pub const MODULE: &str = "tasks";
/// The REST collection and realtime collection topic name.
pub const COLLECTION: &str = "tasks";
/// Maximum labels on a task; event diffs carry their ids rather than repeated names.
pub const MAX_LABELS: usize = 50;
/// Maximum principals on a task; bounds ACL and event payload size.
pub const MAX_PRINCIPALS: usize = 100;
