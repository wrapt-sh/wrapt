//! The port for data other modules derive from Analytics rows (PL7 Analytics, ADR-0115, ADR-0002).
//!
//! A module may keep tables that a view fills from Analytics data: A/B's `experiments.exposures_first`
//! is built from `analytics.experiment_exposures`. When Analytics is purged those copies must go
//! too, but they are not Analytics' tables, so the purge never touches them itself: the owning
//! module implements this port, and the composition root hands it to the Analytics purge.

use async_trait::async_trait;

use crate::AnalyticsError;

/// Data a module derived from Analytics rows, cleaned by its owner when Analytics is purged.
#[wrapt_core::contract]
#[async_trait]
pub trait DerivedDataPurge: Send + Sync {
    /// The module that owns the data (for the failure text).
    fn owner(&self) -> &'static str;

    /// Physically removes the derived rows. Idempotent: success when nothing is left or when the
    /// store is not configured.
    ///
    /// # Errors
    /// [`AnalyticsError::Unavailable`] when a store does not answer; the purge is retried.
    async fn purge_derived(&self) -> Result<(), AnalyticsError>;

    /// How many derived rows remain; the purge fails its final check while any does.
    ///
    /// # Errors
    /// [`AnalyticsError::Unavailable`] when a store does not answer.
    async fn derived_rows(&self) -> Result<u64, AnalyticsError>;
}
