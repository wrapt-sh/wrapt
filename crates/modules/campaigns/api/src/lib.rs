//! `wrapt-campaigns-api`: the Campaigns contract (PRD-12, ADR-0104): enums, DTOs, commands, bounded events, the error
//! type and the service trait. It depends only on `wrapt-core`, `wrapt-authz`, `serde`,
//! `utoipa`, `schemars` and `async-trait` (ADR-0002).
#![warn(missing_docs)]

mod commands;
mod dto;
mod enums;
mod error;
mod events;
mod import;
mod measurement;
mod partners;
mod patch;
mod reads;
mod service;
mod v1;

pub use commands::*;
pub use dto::*;
pub use enums::*;
pub use error::CampaignsError;
pub use events::*;
pub use import::*;
pub use measurement::*;
pub use partners::*;
pub use reads::{CampaignSummary, CampaignsReads, Touch};
pub use service::{CampaignsService, ProposalRef, WriteOutcome};
pub use v1::*;

use wrapt_core::refs::Prefix;

wrapt_core::id!(
    /// Id of a campaign (`campaigns.campaign`).
    pub CampaignId
);

/// The key prefix of a campaign: `MC-12`.
pub const PREFIX: Prefix = Prefix::new("MC");

/// The module name: the first segment of every event type and the module id in bootstrap.
pub const MODULE: &str = "campaigns";

/// The REST collection and realtime collection topic: `/api/v1/campaigns`.
pub const COLLECTION: &str = "campaigns";
