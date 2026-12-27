//! The Revenue contract (DT7c, PRD-09, ADR-0073 to ADR-0075): DTOs, commands, bounded events,
//! the service traits and the stable errors.
//!
//! Other modules depend on this crate without importing the Revenue database or HTTP stack
//! (ADR-0002). Every response with a revenue number needs `dc:revenue`; customer emails and
//! addresses additionally need `dc:crm.pii` (PRD-09 section 11). No event payload carries a name,
//! an email or an address.
#![warn(missing_docs)]

mod access;
mod catalog;
mod commands;
mod config;
mod dto;
mod error;
mod events;
mod mapping;
mod read;
mod service;

pub use access::*;
pub use catalog::*;
pub use commands::*;
pub use config::*;
pub use dto::*;
pub use error::RevenueError;
pub use events::*;
pub use mapping::*;
pub use read::*;
pub use service::{
    RevenueAdmin, RevenueBuilds, RevenueConfig, RevenueMapping, RevenueReads, RevenueService,
};

wrapt_core::id!(
    /// Id of a revenue source (`revenue.source`), one connected Stripe account.
    pub SourceId
);
wrapt_core::id!(
    /// Id of a build (`revenue.build`).
    pub BuildId
);

/// The module id and first segment of Revenue event types and scopes.
pub const MODULE: &str = "revenue";
/// The data class that guards every revenue number (PRD-09 section 11).
pub const DATA_CLASS: &str = "revenue";
/// The data class that additionally guards customer emails and addresses.
pub const PII_CLASS: &str = "crm.pii";
