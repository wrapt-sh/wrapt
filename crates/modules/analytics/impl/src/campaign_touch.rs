//! [`CampaignTouchReader`] over the analytics service (plan CM3a decision 2): the consented
//! persons who converted on a campaign goal and had a touch of the campaign in the lookback
//! window. The statement is built by the same code as the C3 `attribution` answer
//! ([`crate::compile::attribution`]), so the list and the aggregate reconcile.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::Deserialize;
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, AttributionDimension, AttributionModel, AttributionQuery, CampaignTouchReader,
    GoalConversion, MetricRef, TimeRange, TouchedPerson,
};
use wrapt_core::{Ctx, Timestamp};

use crate::compile::attribution::{AttributionInput, TouchedSqlRow, compile_touched};
use crate::compile::resolve_range;
use crate::service::{Service, unavailable};
use crate::sessions::sql::ch_string_literal;

#[derive(Debug, clickhouse::Row, Deserialize)]
struct EmailRow {
    #[serde(with = "clickhouse::serde::uuid")]
    person_id: Uuid,
    email_hmac: String,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct CrmKeyRow {
    email_hmac: String,
    person_key: String,
}

fn ts_ms(ms: i64) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_millisecond(ms).unwrap_or_default())
}

#[async_trait]
impl CampaignTouchReader for Service {
    async fn persons_touched(
        &self,
        cx: &Ctx,
        goal: GoalConversion,
        slug: &str,
        range: TimeRange,
        lookback_days: u32,
    ) -> Result<Vec<TouchedPerson>, AnalyticsError> {
        self.pii(cx)?;
        let (loaded, reach) = self
            .goal_reach(cx, &goal.metric_key, goal.metric_version)
            .await?;
        let dbs = self.clickhouse_dbs()?;
        let (from, to) = resolve_range(&range, cx.now(), "/range")
            .map_err(|e| AnalyticsError::Invalid(vec![e]))?;
        let query = AttributionQuery {
            properties: Vec::new(),
            conversion: None,
            metric: Some(MetricRef {
                key: goal.metric_key.clone(),
                version: goal.metric_version,
            }),
            filters: goal.filters,
            campaign: Some(slug.to_owned()),
            model: AttributionModel::Influenced,
            dimension: AttributionDimension::Campaign,
            range,
            lookback_days: Some(lookback_days),
            explain: false,
            namespace: Some(loaded.spec.namespace.clone()),
        };
        let compiled = compile_touched(&AttributionInput {
            query: &query,
            metric: Some(&loaded.spec),
            dbs: &dbs,
            namespace: &loaded.spec.namespace,
            property_ids: reach.property_ids.clone(),
            property_slugs: reach.property_slugs.clone(),
            from,
            to,
        })
        .map_err(|e| AnalyticsError::Invalid(vec![e]))?;
        let out = self
            .rows::<TouchedSqlRow>(self.exec.caller(cx), "campaign_touch", &compiled.compiled)
            .await?;
        let keys = self
            .crm_keys(
                &loaded.spec.namespace,
                &out.rows.iter().map(|r| r.person_id).collect::<Vec<_>>(),
            )
            .await?;
        Ok(out
            .rows
            .into_iter()
            .map(|r| TouchedPerson {
                crm_person_key: keys.get(&r.person_id).cloned(),
                person_id: r.person_id,
                converted_at: ts_ms(r.converted_ms),
                first_touch_at: ts_ms(r.first_ms),
                last_touch_at: ts_ms(r.last_ms),
                touch_count: r.touches,
                sourced: r.sourced != 0,
                influenced: true,
                last_non_direct: r.last_non_direct != 0,
            })
            .collect())
    }
}

impl Service {
    /// The CRM person key of each person with a known email (ADR-0082), by email HMAC.
    async fn crm_keys(
        &self,
        namespace: &str,
        ids: &[Uuid],
    ) -> Result<BTreeMap<Uuid, String>, AnalyticsError> {
        let Some(ch) = &self.deps.clickhouse else {
            return Ok(BTreeMap::new());
        };
        let (Some(db), Some(dim)) = (
            ch.databases().get("analytics").map(str::to_owned),
            ch.databases().get("dim").map(str::to_owned),
        ) else {
            return Ok(BTreeMap::new());
        };
        if ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let map = |e: clickhouse::error::Error| unavailable(ch.map_error(&e));
        let list = ids
            .iter()
            .map(|id| format!("'{id}'"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT person_id, toString(email_hmac) AS email_hmac
               FROM `{db}`.persons FINAL
              WHERE namespace = {ns} AND is_deleted = 0 AND person_id IN ({list})",
            ns = ch_string_literal(namespace),
        );
        let persons: Vec<EmailRow> = ch.client().query_raw(&sql).fetch_all().await.map_err(map)?;
        let hmacs: Vec<String> = persons
            .iter()
            .map(|p| p.email_hmac.clone())
            .filter(|h| !h.is_empty() && h.bytes().any(|b| b != b'0'))
            .collect();
        if hmacs.is_empty() {
            return Ok(BTreeMap::new());
        }
        let list = hmacs
            .iter()
            .map(|h| ch_string_literal(h))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT toString(email_hmac) AS email_hmac, person_key
               FROM `{dim}`.person_email FINAL
              WHERE is_deleted = 0 AND email_hmac IN ({list})
              ORDER BY email_hmac, person_key"
        );
        let rows: Vec<CrmKeyRow> = ch.client().query_raw(&sql).fetch_all().await.map_err(map)?;
        let mut by_hmac: BTreeMap<String, String> = BTreeMap::new();
        for r in rows {
            by_hmac.entry(r.email_hmac).or_insert(r.person_key);
        }
        Ok(persons
            .into_iter()
            .filter_map(|p| by_hmac.get(&p.email_hmac).map(|k| (p.person_id, k.clone())))
            .collect())
    }
}

/// The membership read over the analytics handles, for the composition root.
#[must_use]
pub fn campaign_touch_reader(
    deps: crate::service::AnalyticsDeps,
) -> std::sync::Arc<dyn CampaignTouchReader> {
    std::sync::Arc::new(crate::service::service(deps))
}
