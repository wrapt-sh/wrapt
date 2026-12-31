//! The product service trait.

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::{Ctx, Version};

use crate::{
    CreateDashboard, CreateInsight, Dashboard, DashboardList, InsightList, ListInsights,
    ProductError, SavedInsight, UpdateDashboard, UpdateInsight,
};

/// Dashboards and saved insights. Every method answers [`ProductError::Disabled`] while
/// `product.enabled` is off for the caller.
#[wrapt_core::contract]
#[async_trait]
pub trait ProductService: Send + Sync {
    /// Succeeds while `product.enabled` is on for the caller.
    ///
    /// # Errors
    /// [`ProductError::Disabled`] while the switch is off.
    async fn ensure_enabled(&self, cx: &Ctx) -> Result<(), ProductError>;

    /// Lists dashboards by name; archived ones only when `archived` is true.
    ///
    /// # Errors
    /// Disabled, not found (guests), forbidden or a store failure.
    async fn list_dashboards(
        &self,
        cx: &Ctx,
        archived: bool,
    ) -> Result<DashboardList, ProductError>;

    /// Creates a dashboard owned by the caller.
    ///
    /// # Errors
    /// Validation (unknown metric key, unknown or archived insight, more than 24 cards), a slug in
    /// use, agent principals, or a store failure.
    async fn create_dashboard(
        &self,
        cx: &Ctx,
        body: CreateDashboard,
    ) -> Result<Dashboard, ProductError>;

    /// Reads one dashboard (archived ones too).
    ///
    /// # Errors
    /// Disabled, not found, forbidden or a store failure.
    async fn get_dashboard(&self, cx: &Ctx, slug: &str) -> Result<Dashboard, ProductError>;

    /// Changes a dashboard (its owner or an administrator).
    ///
    /// # Errors
    /// As create, plus forbidden, a stale version and an archived dashboard (conflict).
    async fn update_dashboard(
        &self,
        cx: &Ctx,
        slug: &str,
        patch: UpdateDashboard,
        expected: Option<Version>,
    ) -> Result<Dashboard, ProductError>;

    /// Archives a dashboard (its owner or an administrator); archiving twice changes nothing.
    ///
    /// # Errors
    /// Forbidden, not found, a stale version, agent principals or a store failure.
    async fn archive_dashboard(
        &self,
        cx: &Ctx,
        slug: &str,
        expected: Option<Version>,
    ) -> Result<Dashboard, ProductError>;

    /// Lists saved insights by name.
    ///
    /// # Errors
    /// Disabled, not found (guests), forbidden or a store failure.
    async fn list_insights(
        &self,
        cx: &Ctx,
        filter: ListInsights,
    ) -> Result<InsightList, ProductError>;

    /// Creates a saved insight owned by the caller.
    ///
    /// # Errors
    /// Validation (a query that is not an `AdHocQuery` of the insight's kind, with a JSON
    /// pointer), agent principals, or a store failure.
    async fn create_insight(
        &self,
        cx: &Ctx,
        body: CreateInsight,
    ) -> Result<SavedInsight, ProductError>;

    /// Reads one insight (archived ones too).
    ///
    /// # Errors
    /// Disabled, not found, forbidden or a store failure.
    async fn get_insight(&self, cx: &Ctx, id: Uuid) -> Result<SavedInsight, ProductError>;

    /// Changes an insight (its owner or an administrator).
    ///
    /// # Errors
    /// As create, plus forbidden, a stale version and an archived insight (conflict).
    async fn update_insight(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: UpdateInsight,
        expected: Option<Version>,
    ) -> Result<SavedInsight, ProductError>;

    /// Archives an insight (its owner or an administrator); archiving twice changes nothing.
    ///
    /// # Errors
    /// Forbidden, not found, a stale version, agent principals or a store failure.
    async fn archive_insight(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<Version>,
    ) -> Result<SavedInsight, ProductError>;
}
