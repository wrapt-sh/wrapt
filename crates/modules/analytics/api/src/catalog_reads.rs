//! The in-process catalog reads for other modules (plan DT5 B3): seen events and metric usages.

use async_trait::async_trait;
use wrapt_core::Ctx;

use crate::{AnalyticsError, MetricUsages, SeenEvent};

/// Reads the event catalog and the usages of a metric for another module (the `web` module's
/// Events tab), like the REST routes `GET /analytics/catalog/events` and
/// `GET /analytics/catalog/metrics/{key}/usages` and with the same authorization: the caller
/// needs the read right on `web` or `product`; usages the caller cannot see are not listed.
#[wrapt_core::contract]
#[async_trait]
pub trait CatalogReads: Send + Sync {
    /// Whether the analytics store (ClickHouse) is configured. The analytics rule: none
    /// configured means there is no analytics data (reports are empty); one configured but
    /// unreachable is an error, as C3 answers it.
    fn store_configured(&self) -> bool;

    /// Events of one property seen in the last seven days (production, no bots, no denied
    /// consent), with counts and first and last seen.
    ///
    /// # Errors
    /// Disabled, forbidden, an unknown property, `unavailable` or a store failure.
    async fn seen_events(&self, cx: &Ctx, property: &str)
    -> Result<Vec<SeenEvent>, AnalyticsError>;

    /// The entities linked to a metric that the caller may see.
    ///
    /// # Errors
    /// Disabled, forbidden, not found or a store failure.
    async fn metric_usages(&self, cx: &Ctx, key: &str) -> Result<MetricUsages, AnalyticsError>;
}
