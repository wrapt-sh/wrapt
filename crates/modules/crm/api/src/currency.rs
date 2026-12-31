//! The CRM's stored-amounts check, for the projects registry's first-project start-up check
//! (ADR-0112, ADR-0111 CP3b): whether any deal holds an amount, whatever its status and whether
//! or not the module is switched on.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::CrmError;

/// A visible pipeline's slug with the currency of its project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineCurrency {
    /// The pipeline's slug.
    pub slug: String,
    /// The ISO 4217 code of the pipeline's project.
    pub currency: String,
}

/// Whether the CRM holds any stored deal amount, read by the platform at start-up with no module
/// gate and no archive filter, so no stored amount can be relabelled unseen.
#[wrapt_core::contract]
#[async_trait]
pub trait CrmStoredAmounts: Send + Sync {
    /// `true` when any deal has a monthly or a one-time value.
    ///
    /// # Errors
    /// `Unavailable` when the database cannot be read.
    async fn holds_amounts(&self) -> Result<bool, CrmError>;

    /// How many live deals still hold a value only because the retired per-unit rate gave it:
    /// no price row, not typed, a monthly value, on a pipeline whose mode is not `manual`
    /// (ADR-0111 "CP3c"). Read by the platform at start-up, which logs a non-zero count.
    ///
    /// # Errors
    /// `Unavailable` when the database cannot be read.
    async fn fallback_priced_deals(&self) -> Result<u64, CrmError>;
}
