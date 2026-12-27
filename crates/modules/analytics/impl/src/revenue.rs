//! Revenue's side of `source: revenue` metrics (plan DT4 D20): the build watermark a revenue
//! evaluation reports in `data_through`. Revenue (DT7c) provides it; until then no provider is
//! plugged in and revenue-source metrics answer `503 revenue_unavailable`.

use async_trait::async_trait;
use wrapt_analytics_api::AnalyticsError;
use wrapt_core::{Ctx, Timestamp};

/// Revenue's published build watermark (`revenue.build.published.data_through`, PRD-09 section 10).
#[async_trait]
pub trait RevenueWatermark: Send + Sync {
    /// The time Revenue's published views are complete through, or `None` when no build has
    /// been published yet.
    ///
    /// # Errors
    /// A store failure.
    async fn data_through(&self, cx: &Ctx) -> Result<Option<Timestamp>, AnalyticsError>;
}
