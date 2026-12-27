//! `wrapt-boards-api`: the Boards contract (PRD-11, ADR-0101).
//!
//! The key prefix, the portable board JSON types (`harness-board` v1), the converter between the
//! flat item form and the atomic `g` geometry, and the item-id grammar. It depends only on
//! `wrapt-core`, `wrapt-authz`, `serde`, `utoipa`, `schemars` and `async-trait` (ADR-0002).
#![warn(missing_docs)]

mod agent;
mod agent_service;
#[cfg(test)]
mod agent_tests;
mod board;
#[cfg(test)]
mod board_tests;
mod error;
mod events;
#[cfg(feature = "fake")]
mod fake;
mod folder;
#[cfg(all(test, feature = "fake"))]
mod folder_tests;
mod item;
mod item_data;
#[cfg(test)]
mod item_data_tests;
#[cfg(all(test, feature = "fake"))]
mod polish_tests;
mod service;
mod shortcuts;
#[cfg(test)]
mod shortcuts_tests;
#[cfg(test)]
mod tests;
mod viewers;
#[cfg(test)]
mod viewers_tests;

pub use agent::*;
pub use agent_service::*;
pub use board::*;
pub use error::*;
pub use events::*;
#[cfg(feature = "fake")]
pub use fake::FakeBoards;
pub use folder::*;
pub use item::*;
pub use item_data::*;
pub use service::*;
pub use shortcuts::*;
pub use viewers::*;

use wrapt_core::refs::Prefix;

wrapt_core::id!(
    /// Id of a board (`boards.board`).
    pub BoardId
);

/// The key prefix of a board: `B-12`.
pub const PREFIX: Prefix = Prefix::new("B");

/// The module name: the first segment of every event type and the module id in bootstrap.
pub const MODULE: &str = "boards";

/// The REST collection and realtime collection topic: `/api/v1/boards`, `collection:boards`.
pub const COLLECTION: &str = "boards";
