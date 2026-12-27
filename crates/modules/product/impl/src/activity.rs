//! Per-account activity from the C3 query layer (DT6b I3, plan D1: every number comes from the
//! catalog and query API). One breakdown by account per read; an account the query does not
//! list had no matching events.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_analytics_api::{AdHocQuery, AdHocResult, AnalyticsError, QueryService};
use wrapt_core::{Ctx, Timestamp};

/// The most account keys one filter holds (`in` takes at most 100 values).
const IN_MAX: usize = 100;
/// The most rows a breakdown returns.
const ROWS: u32 = 1000;

/// A count read as a float, as a whole number: negatives and NaN are zero, huge values saturate.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn count_of(value: f64) -> u64 {
    value.max(0.0).round() as u64
}

/// The range of a read.
#[derive(Clone)]
pub(crate) enum Span {
    /// The last `n` days up to now.
    Last(u32),
    /// `[from, to)`.
    Between(Timestamp, Timestamp),
}

impl Span {
    fn json(&self) -> Value {
        match self {
            Self::Last(days) => json!({"last": format!("{days}d")}),
            Self::Between(from, to) => json!({"from": from, "to": to}),
        }
    }
}

/// How a read counts its events.
#[derive(Clone, Copy)]
pub(crate) enum Count {
    /// Events.
    Events,
    /// Distinct users.
    Users,
}

/// Reads per-account numbers through [`QueryService`].
#[derive(Clone)]
pub(crate) struct Activity {
    query: Arc<dyn QueryService>,
}

impl Activity {
    pub(crate) fn new(query: Arc<dyn QueryService>) -> Self {
        Self { query }
    }

    /// `account key -> value` for the events, in `namespace`. With `accounts`, only those
    /// accounts are read (in chunks); without, the busiest 1000.
    pub(crate) async fn by_account(
        &self,
        cx: &Ctx,
        namespace: &str,
        events: &[String],
        count: Count,
        span: &Span,
        accounts: Option<&[String]>,
    ) -> Result<HashMap<String, f64>, AnalyticsError> {
        let mut out = HashMap::new();
        let chunks: Vec<Option<&[String]>> = match accounts {
            None => vec![None],
            Some(list) => list.chunks(IN_MAX).map(Some).collect(),
        };
        for chunk in chunks {
            let measure = match count {
                Count::Events => json!({"type": "count"}),
                Count::Users => json!({"type": "unique", "unit": "user"}),
            };
            let filters = chunk.map_or_else(Vec::new, |keys| {
                vec![json!({"field": "account_id", "op": "in", "value": keys})]
            });
            let body = json!({
                "kind": "breakdown",
                "measure": {"id": "A", "event": {"any_of": events}, "measure": measure},
                "fields": ["account_id"],
                "range": span.json(),
                "limit": ROWS,
                "namespace": namespace,
                "filters": filters,
            });
            let query: AdHocQuery = serde_json::from_value(body).map_err(|e| {
                tracing::error!(error = %e, "the account activity query cannot be built");
                AnalyticsError::Internal
            })?;
            let AdHocResult::Breakdown { rows, .. } = self.query.query(cx, query).await? else {
                return Err(AnalyticsError::Internal);
            };
            for row in rows {
                if let (Some(key), Some(v)) = (row.values.get("account_id"), row.value)
                    && !key.is_empty()
                {
                    out.insert(key.clone(), v);
                }
            }
        }
        Ok(out)
    }

    /// Distinct users per day, `(UTC day, users)` oldest first, of one account.
    pub(crate) async fn daily_users(
        &self,
        cx: &Ctx,
        namespace: &str,
        events: &[String],
        account_id: &str,
        days: u32,
    ) -> Result<Vec<(String, u64)>, AnalyticsError> {
        let body = json!({
            "kind": "trend",
            "series": [{"id": "A", "event": {"any_of": events},
                        "measure": {"type": "unique", "unit": "user"}}],
            "range": {"last": format!("{days}d")},
            "grain": "day",
            "namespace": namespace,
            "filters": [{"field": "account_id", "op": "eq", "value": account_id}],
        });
        let query: AdHocQuery = serde_json::from_value(body).map_err(|e| {
            tracing::error!(error = %e, "the account activity query cannot be built");
            AnalyticsError::Internal
        })?;
        let AdHocResult::Trend { series, .. } = self.query.query(cx, query).await? else {
            return Err(AnalyticsError::Internal);
        };
        let Some(first) = series.into_iter().next() else {
            return Ok(Vec::new());
        };
        Ok(first
            .points
            .into_iter()
            .map(|p| {
                let day = p.t.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date();
                (day.to_string(), p.value.map_or(0, count_of))
            })
            .collect())
    }
}
