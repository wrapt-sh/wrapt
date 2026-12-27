//! [`CatalogReads`] over the analytics service (plan DT5 B3): delegates to the methods behind
//! the catalog routes, so the authorization is theirs.

use async_trait::async_trait;
use wrapt_analytics_api::{AnalyticsError, CatalogReads, MetricUsages, SeenEvent};
use wrapt_core::Ctx;

use crate::service::Service;

#[async_trait]
impl CatalogReads for Service {
    fn store_configured(&self) -> bool {
        self.deps.clickhouse.is_some()
    }

    async fn seen_events(
        &self,
        cx: &Ctx,
        property: &str,
    ) -> Result<Vec<SeenEvent>, AnalyticsError> {
        Service::seen_events(self, cx, None, Some(property)).await
    }

    async fn metric_usages(&self, cx: &Ctx, key: &str) -> Result<MetricUsages, AnalyticsError> {
        Service::usages(self, cx, key).await
    }
}
