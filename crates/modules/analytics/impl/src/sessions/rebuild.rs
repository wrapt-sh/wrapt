//! The session rebuild (plan DT5 D7): one reporting day of one property re-materialised under
//! the rules active now.
//!
//! The work is the nightly path's exact-range rebuild ([`super::job::rebuild_exact_day`]) for the
//! day in the property's time zone, all inside the property's
//! writer lock (D5a). The rules are read inside the lock, then the version clock, so a rebuild
//! that finishes later than another writer always carries the newer rules and a higher version.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_analytics_api::{AnalyticsError, RebuiltDay, SessionRebuild, SessionRulesSource};
use wrapt_core::{Ctx, Date};

use super::job::{database, properties, rebuild_exact_day};
use super::lock::with_property_lock;
use crate::service::AnalyticsDeps;

struct Rebuilder {
    deps: AnalyticsDeps,
    rules: Arc<dyn SessionRulesSource>,
}

/// The analytics implementation of [`SessionRebuild`], reading the property's rules from `rules`.
#[must_use]
pub fn session_rebuilder(
    deps: AnalyticsDeps,
    rules: Arc<dyn SessionRulesSource>,
) -> Arc<dyn SessionRebuild> {
    Arc::new(Rebuilder { deps, rules })
}

#[async_trait]
impl SessionRebuild for Rebuilder {
    async fn rebuild_day(
        &self,
        cx: &Ctx,
        property_id: u16,
        day: Date,
    ) -> Result<RebuiltDay, AnalyticsError> {
        let Some(ch) = &self.deps.clickhouse else {
            tracing::error!("session rebuild: ClickHouse is not configured");
            return Err(AnalyticsError::Internal);
        };
        let db = database(ch).ok_or(AnalyticsError::Internal)?;
        let property = properties(&self.deps, cx)
            .await?
            .into_iter()
            .find(|p| p.id == property_id)
            .ok_or(AnalyticsError::NotFound)?;
        // The lease's fenced claim keeps a rebuild from starting while a purge runs, and the
        // purge waits for the lease (plan D2.4). The rules are read inside the lease, then the
        // version clock, so a rebuild that finishes later always carries the newer rules.
        let (chunks, rollup_days) =
            with_property_lock(&self.deps.db, ch, property_id, |writer| async move {
                let rules = self.rules.session_rules(property_id).await?;
                rebuild_exact_day(
                    &writer,
                    &db,
                    &property,
                    &rules,
                    day.as_jiff(),
                    crate::project::isolation_on(&self.deps.settings),
                )
                .await
            })
            .await?;
        Ok(RebuiltDay {
            sessions_written: chunks,
            rollup_days,
        })
    }
}
