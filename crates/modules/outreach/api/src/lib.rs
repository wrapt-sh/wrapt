//! `wrapt-outreach-api`: the Outreach ("Mail") contract (ADR-0110, PRD-13): closed enums, the wire DTOs, the error type, the
//! [`SourceAccess`] port and the [`OutreachService`] trait. It depends only on `wrapt-core`,
//! `wrapt-authz`, `serde`, `utoipa`, `schemars` and `async-trait` (ADR-0002).
//!
//! Wrapper schema names in the OpenAPI document are all prefixed `Outreach`.
#![warn(missing_docs)]

mod dto;
mod enums;
mod error;
mod service;
mod source;

pub use dto::*;
pub use enums::*;
pub use error::{OutreachError, codes};
pub use service::{ListDrafts, ListMessages, OutreachService, SendOutcome};
pub use source::{SourceAccess, SourceError, SourceInfo};

use wrapt_core::refs::Prefix;

wrapt_core::id!(
    /// Id of a send request (`outreach.send_request`).
    pub SendRequestId
);

wrapt_core::id!(
    /// Id of a draft (`outreach.draft`, key `MD-n`).
    pub DraftId
);

/// The key prefix of an agent draft: `MD-12` ("mail draft"). Send requests have no key.
pub const PREFIX: Prefix = Prefix::new("MD");

/// The module name: the first segment of every tool name and scope, and the module id in
/// bootstrap.
pub const MODULE: &str = "outreach";

/// The REST collection and realtime collection topic: `/api/v1/outreach`.
pub const COLLECTION: &str = "outreach";

/// The graph entity type of a draft.
pub const DRAFT_ENTITY_TYPE: &str = "draft";

/// The proposal kind of an agent's mail draft (class `outbound_action`).
pub const SEND_KIND: &str = "outreach.send";

/// Most recipients (`to` plus `cc`) of one message.
pub const MAX_RECIPIENTS: usize = 20;
/// Longest subject, in characters.
pub const MAX_SUBJECT_CHARS: usize = 200;
/// Largest body, in bytes.
pub const MAX_BODY_BYTES: usize = 102_400;
