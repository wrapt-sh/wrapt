//! `wrapt-notes-api`: the Notes contract (PRD-02).
//!
//! The key prefix, the DTOs of the REST API (spaces, members, pages, tree, content, edits,
//! revert), the event payloads, the error type and the [`NotesService`] trait. It depends only
//! on `wrapt-core`, `wrapt-authz`, `serde`, `utoipa`, `schemars` and `async-trait`
//! (ADR-0002).
#![warn(missing_docs)]

mod edits;
mod error;
mod events;
mod notes;
mod service;
mod shares;
mod spaces;
#[cfg(test)]
mod tests;

pub use edits::*;
pub use error::*;
pub use events::*;
pub use notes::*;
pub use service::*;
pub use shares::*;
pub use spaces::*;

use wrapt_core::refs::Prefix;

wrapt_core::id!(
    /// Id of a space (`notes.space`).
    pub SpaceId
);
wrapt_core::id!(
    /// Id of a note (`notes.note`).
    pub NoteId
);

/// The key prefix of a note: `N-12`.
pub const PREFIX: Prefix = Prefix::new("N");

/// The module name: the first segment of every event type and the module id in bootstrap.
pub const MODULE: &str = "notes";

/// The REST collection and realtime collection topic: `/api/v1/notes`, `collection:notes`.
pub const COLLECTION: &str = "notes";

/// The namespace of a space's external reference, `notes_space:<id>` (the subject of space
/// events).
pub const SPACE_NAMESPACE: &str = "notes_space";

/// The external reference of a space, `notes_space:<id>`.
#[must_use]
pub fn space_ref(id: SpaceId) -> String {
    format!("{SPACE_NAMESPACE}:{}", id.as_uuid())
}
