//! Agent writes (ADR-0103, plan BD6). [`batch`], [`layout`], [`revert`] and [`ops`] are
//! **pure** logic over `Vec<BoardItem>` (no database, Yjs or clock); [`call`], [`ledger`],
//! [`tool_request`] and [`rate`] are the data and statements the document actor runs in its
//! fenced transaction (`collab::agent_ops`).
//!
//! - [`batch`]: resolves an add batch (temporary ids to real ids, defaults, stamps, z ranks),
//!   checks the `expect` hashes of an update batch and applies its patches, producing the
//!   [`ItemEdit`](wrapt_boards_api::ItemEdit) records the revert needs;
//! - [`arrange`]: the layout helpers (`arrange_items`, `place_item`, `fit_frame`) as update patches;
//! - [`arrange`]: the layout helpers (`arrange_items`, `place_item`, `fit_frame`) as update
//!   patches, computed from the caller's arguments and the board when the call is applied;
//! - [`layout`]: places items that came without coordinates;
//! - [`call`]: the calls the actor serves and what it answers;
//! - [`ledger`], [`tool_request`], [`rate`]: the exactly-once fence, idempotent replay and the
//!   per-source rate limit, all run in the actor's transaction;
//! - [`revert`]: plans the undo of a stored batch against the board's current items.
//!
//! The document actor loads the board's items, calls these functions inside its
//! transaction and writes the result; the same functions serve the review preview and the
//! apply handlers.

// The callers arrive with the actor, service and MCP tasks of the same package.
#![allow(dead_code)]

pub(crate) mod api;
pub(crate) mod arrange;
pub(crate) mod batch;
pub(crate) mod call;
pub(crate) mod comments;
pub(crate) mod create;
pub(crate) mod gate;
pub(crate) mod layout;
pub(crate) mod ledger;
pub(crate) mod ops;
pub(crate) mod policy;
pub(crate) mod preview;
pub(crate) mod rate;
pub(crate) mod read;
pub(crate) mod revert;
pub(crate) mod tool_request;

pub use call::{
    AgentApplied, AgentCall, AgentWrite, HandlerApplyCall, HandlerRevertCall, RevertApplied,
    RevertCall, SeedCall, Seeded,
};
pub use comments::LateComments;
pub use gate::{CREATE_KIND, EDIT_KIND, EditGate, LateGate, ProposalGate};
pub use rate::admit;
pub use tool_request::{ToolRequest, purge_before, record_gated};

use wrapt_core::actor::Actor;
use wrapt_core::principal::Principal;

/// The source (`TH-7`) an agent's writes are recorded under, or `None` for a person.
#[must_use]
pub(crate) fn agent_source(principal: &Principal, actor: &Actor) -> Option<String> {
    if let Some(scope) = &principal.agent {
        return Some(scope.subject.to_string());
    }
    match actor {
        Actor::Agent { agent, .. } => Some(agent.reference.to_string()),
        _ => None,
    }
}
