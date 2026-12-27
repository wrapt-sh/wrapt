//! The CRM contract (CC4, PRD-10, ADR-0080 to ADR-0082): DTOs, commands, bounded events, the
//! service traits for people (REST, MCP), for matching (C4, C6) and for privacy (C15).
//!
//! Other modules depend on this crate without importing the CRM database or HTTP stack
//! (ADR-0002). Service methods authorize their caller and use the clock in their context.
//! Emails, phones and LinkedIn URLs are field-level `crm.pii`; no event payload carries them.
#![warn(missing_docs)]

mod commands;
mod currency;
mod dto;
mod enums;
mod error;
mod events;
mod exports;
mod mail;
mod matching;
mod meetings;
mod patch;
mod privacy;
mod seed;
mod service;
mod signals;
mod web;

pub use commands::*;
pub use currency::{CrmStoredAmounts, PipelineCurrency};
pub use dto::*;
pub use enums::*;
pub use error::CrmError;
pub use events::*;
pub use exports::*;
pub use mail::*;
pub use matching::*;
pub use meetings::*;
pub use privacy::*;
pub use seed::*;
pub use service::CrmService;
pub use signals::*;
pub use web::*;

use wrapt_core::refs::Prefix;

wrapt_core::id!(
    /// Id of a company (`crm.company`), allocated before its first write.
    pub CompanyId
);
wrapt_core::id!(
    /// Id of a person (`crm.person`).
    pub PersonId
);
wrapt_core::id!(
    /// Id of a deal (`crm.deal`).
    pub DealId
);
wrapt_core::id!(
    /// Id of a pipeline (`crm.pipeline`).
    pub PipelineId
);
wrapt_core::id!(
    /// Id of a pipeline stage (`crm.stage`).
    pub StageId
);

/// The company key prefix, `C-1`.
pub const COMPANY: Prefix = Prefix::new("C");
/// The person key prefix, `P-1`.
pub const PERSON: Prefix = Prefix::new("P");
/// The deal key prefix, `D-1`.
pub const DEAL: Prefix = Prefix::new("D");
/// The module id and first segment of CRM event types and scopes.
pub const MODULE: &str = "crm";
/// The company REST and realtime collection name.
pub const COMPANIES: &str = "companies";
/// The person REST and realtime collection name.
pub const PEOPLE: &str = "people";
/// The deal REST and realtime collection name.
pub const DEALS: &str = "deals";
/// The data class that guards emails, phones and LinkedIn URLs (PRD-10 section 11).
pub const PII_CLASS: &str = "crm.pii";
/// Maximum entries of one batch write by an agent (guide section 2).
pub const MAX_AGENT_BATCH: usize = 20;
