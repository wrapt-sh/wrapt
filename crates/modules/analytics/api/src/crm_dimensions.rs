//! The cleanup port of the CRM plugin purge (PL7 CRM, ADR-0115).
//!
//! Analytics copies CRM exports into ClickHouse `dim` tables (`analytics.crm_sync`). When the CRM
//! plugin is purged those copies, the email-HMAC person mappings included, must go too. They are
//! Analytics' own data, so Analytics owns the operation; the CRM purge calls it through this port
//! (the composition root binds it).

use async_trait::async_trait;
use wrapt_core::Ctx;

use crate::AnalyticsError;

/// Removes everything `analytics.crm_sync` derived from the CRM.
#[wrapt_core::contract]
#[async_trait]
pub trait CrmDimensionsPurge: Send + Sync {
    /// Physically deletes the CRM-derived `dim` rows (the company, domain, redirect, account,
    /// firmographics and person-email tables) and resets the sync cursor. Serialised against a
    /// running `analytics.crm_sync` (it waits for the run's cursor lock). Idempotent: success when
    /// nothing is left, or when no ClickHouse is configured.
    ///
    /// # Errors
    /// [`AnalyticsError::Unavailable`] when a store does not answer; the caller retries.
    async fn purge_crm_dimensions(&self, cx: &Ctx) -> Result<(), AnalyticsError>;
}
