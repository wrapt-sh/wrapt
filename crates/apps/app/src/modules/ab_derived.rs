//! A/B's cleanup of the data it derives from Analytics rows (PL7 Analytics, ADR-0115, ADR-0002).
//!
//! `experiments.exposures_first` is A/B's table: a view fills it from
//! `analytics.experiment_exposures`. When Analytics is purged the first exposures must go too, but
//! the Analytics purge may not touch another module's table, so A/B empties its own through the
//! Analytics-defined port, which the composition root hands to the purge.

use std::sync::Arc;

use crate::Platform;
use async_trait::async_trait;
use wrapt_analytics_api::{AnalyticsError, DerivedDataPurge};
use wrapt_clickhouse::ClickHouse;

/// The database placeholder of A/B's ClickHouse tables.
const DATABASE: &str = "experiments";
/// The first-exposure table.
const TABLE: &str = "exposures_first";

struct FirstExposures {
    clickhouse: ClickHouse,
}

fn unavailable(e: impl std::fmt::Display) -> AnalyticsError {
    tracing::warn!(error = %e, "the A/B first exposures could not be cleaned");
    AnalyticsError::Unavailable
}

#[async_trait]
impl DerivedDataPurge for FirstExposures {
    fn owner(&self) -> &'static str {
        "ab-tests"
    }

    async fn purge_derived(&self) -> Result<(), AnalyticsError> {
        let Some(db) = self.clickhouse.databases().get(DATABASE) else {
            return Ok(());
        };
        self.clickhouse
            .execute(&format!("TRUNCATE TABLE IF EXISTS `{db}`.`{TABLE}`"))
            .await
            .map_err(unavailable)
    }

    async fn derived_rows(&self) -> Result<u64, AnalyticsError> {
        let Some(db) = self.clickhouse.databases().get(DATABASE) else {
            return Ok(0);
        };
        self.clickhouse
            .client()
            .query_raw(&format!("SELECT count() FROM `{db}`.`{TABLE}`"))
            .fetch_one::<u64>()
            .await
            .map_err(|e| unavailable(self.clickhouse.map_error(&e)))
    }
}

/// The cleanup ports of the modules that derive data from Analytics rows: A/B's first exposures,
/// when ClickHouse is configured.
pub(super) fn derived_purges(p: &Platform) -> Vec<Arc<dyn DerivedDataPurge>> {
    p.clickhouse
        .clone()
        .map(|clickhouse| Arc::new(FirstExposures { clickhouse }) as Arc<dyn DerivedDataPurge>)
        .into_iter()
        .collect()
}
