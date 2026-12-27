//! The Meetings contract: ids, errors, DTO placeholders and the service trait.
//!
//! Other modules and the SPA's client generator depend on this crate without pulling in the
//! database or the HTTP stack (ADR-0002). Meetings are imported from Granola notes (ADR-0047);
//! this crate grows with the module: DTOs in `dto`, event payloads in `events`.
#![warn(missing_docs)]

pub mod dto;
mod enums;
mod error;
pub mod events;
mod service;

pub use enums::*;
pub use error::MeetingsError;
pub use service::MeetingsService;
pub use wrapt_core::page::{Cursor, Page};

use wrapt_core::refs::Prefix;

wrapt_core::id!(
    /// Id of a meeting (`meetings.meeting`), allocated before its first write.
    pub MeetingId
);
wrapt_core::id!(
    /// Id of a capture, one imported note of a meeting (`meetings.capture`).
    pub CaptureId
);
wrapt_core::id!(
    /// Id of a transcript version (`meetings.transcript`).
    pub TranscriptId
);
wrapt_core::id!(
    /// Id of an action item extracted from a meeting (`meetings.action_item`).
    pub ActionItemId
);
wrapt_core::id!(
    /// Id of a decision recorded in a meeting (`meetings.decision`).
    pub DecisionId
);

/// The meeting key prefix, `M-1`.
pub const PREFIX: Prefix = Prefix::new("M");
/// The module id and first segment of Meetings event types and scopes.
pub const MODULE: &str = "meetings";
/// The REST collection and realtime collection topic name.
pub const COLLECTION: &str = "meetings";
