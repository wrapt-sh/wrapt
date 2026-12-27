//! The A/B tests contract (DT10, PRD-08, ADR-0070 to ADR-0072): DTOs, enums, bounded events
//! and the service trait.
//!
//! Other modules depend on this crate without importing the A/B tests database or HTTP stack
//! (ADR-0002). Service methods authorize their caller and use the clock in their context.
#![warn(missing_docs)]

mod commands;
mod dto;
mod enums;
mod error;
mod events;
mod flags;
mod results;
mod service;

pub use commands::*;
pub use dto::*;
pub use enums::*;
pub use error::AbError;
pub use events::*;
pub use flags::*;
pub use results::*;
pub use service::AbService;

use wrapt_core::refs::Prefix;

wrapt_core::id!(
    /// Id of an experiment (`experiments.experiment`), allocated before its first write.
    pub ExperimentId
);
wrapt_core::id!(
    /// Id of a variant (`experiments.variant`).
    pub VariantId
);
wrapt_core::id!(
    /// Id of a feature flag (`experiments.flag`).
    pub FlagId
);
wrapt_core::id!(
    /// Id of a saved audience (`experiments.audience`).
    pub AudienceId
);
wrapt_core::id!(
    /// Id of a layer (`experiments.layer`).
    pub LayerId
);
wrapt_core::id!(
    /// Id of an SDK client (`experiments.sdk_client`).
    pub SdkClientId
);
wrapt_core::id!(
    /// Id of a result snapshot (`experiments.result_snapshot`).
    pub SnapshotId
);
wrapt_core::id!(
    /// Id of a decision (`experiments.decision`).
    pub DecisionId
);
wrapt_core::id!(
    /// Id of an alert (`experiments.alert`).
    pub AlertId
);

/// The experiment key prefix, `AB-1`.
pub const EXPERIMENT: Prefix = Prefix::new("AB");
/// The feature flag key prefix, `FF-1`.
pub const FLAG: Prefix = Prefix::new("FF");
/// The module id and first segment of event types and scopes.
pub const MODULE: &str = "ab";
/// The experiment REST and realtime collection name.
pub const EXPERIMENTS: &str = "ab";
/// The flag REST collection name.
pub const FLAGS: &str = "flags";
