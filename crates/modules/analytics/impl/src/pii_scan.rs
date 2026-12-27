//! `analytics.pii_scan` (plan DT3 D22, ADR-0068): once a week a sample of the last seven days of
//! events per property goes through the edge's detectors (`wrapt-analytics-ingest::pii`): the
//! path, the query, the referrer and every string in `properties`. The edge redacts before it
//! stores, so a hit means a detector gap or a new shape of personal data. The scan only reports
//! (a log line and a counter event per property and kind, never the matched text) and never
//! changes data.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use wrapt_analytics_api::AnalyticsError;
use wrapt_analytics_ingest::pii::redact;
use wrapt_core::Ctx;
use wrapt_jobs::{JobHandler, JobSpec, StaticSchedule};

use crate::dedupe::{database, job, schedule};
use crate::service::{AnalyticsDeps, unavailable};

/// The kind of the weekly job.
pub const PII_SCAN_KIND: &str = "analytics.pii_scan";
/// Events sampled per property.
pub const SAMPLE: u64 = 10_000;
const WINDOW_DAYS: i64 = 7;

/// What the scan found in one property.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PropertyHits {
    /// The property.
    pub property_id: u16,
    /// Events sampled.
    pub sampled: u64,
    /// Detector hits by kind (`email`, `card`, `ip`, ...).
    pub hits: BTreeMap<&'static str, u64>,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct Sampled {
    property_id: u16,
    path: String,
    url_query: String,
    referrer: String,
    props: String,
}

/// Collects every string leaf of a JSON value.
fn strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(s) => out.push(s),
        Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
        Value::Object(map) => map.values().for_each(|v| strings(v, out)),
        _ => {}
    }
}

/// Counts the detector hits in the scanned fields of one event.
pub(crate) fn scan_event(
    fields: [&str; 3],
    properties: &str,
    hits: &mut BTreeMap<&'static str, u64>,
) {
    let mut texts: Vec<&str> = fields.to_vec();
    let parsed = serde_json::from_str::<Value>(properties).ok();
    if let Some(value) = &parsed {
        strings(value, &mut texts);
    }
    for text in texts {
        if text.is_empty() {
            continue;
        }
        for kind in redact(text).1 {
            *hits.entry(kind.as_str()).or_default() += 1;
        }
    }
}

/// One run.
///
/// # Errors
/// A ClickHouse failure.
pub async fn run_pii_scan(
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<Vec<PropertyHits>, AnalyticsError> {
    let Some(ch) = &deps.clickhouse else {
        return Ok(Vec::new());
    };
    let Some(db) = database(ch, "the PII scan") else {
        return Ok(Vec::new());
    };
    let since = cx.now().as_jiff().as_millisecond() - WINDOW_DAYS * 24 * 60 * 60 * 1000;
    let ids = ch
        .client()
        .query_raw(&format!(
            "SELECT DISTINCT property_id FROM `{db}`.events
              WHERE timestamp >= fromUnixTimestamp64Milli({since}, 'UTC') ORDER BY property_id"
        ))
        .fetch_all::<u16>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))?;
    let mut out = Vec::new();
    for property_id in ids {
        let rows = ch
            .client()
            .query_raw(&format!(
                "SELECT property_id, path, url_query, referrer, toString(properties) AS props
                   FROM `{db}`.events
                  WHERE property_id = {property_id}
                    AND timestamp >= fromUnixTimestamp64Milli({since}, 'UTC')
                  ORDER BY cityHash64(uuid) LIMIT {SAMPLE}"
            ))
            .fetch_all::<Sampled>()
            .await
            .map_err(|e| unavailable(ch.map_error(&e)))?;
        let mut found = PropertyHits {
            property_id,
            sampled: rows.len() as u64,
            hits: BTreeMap::new(),
        };
        for row in &rows {
            scan_event(
                [&row.path, &row.url_query, &row.referrer],
                &row.props,
                &mut found.hits,
            );
            debug_assert_eq!(row.property_id, property_id);
        }
        for (kind, count) in &found.hits {
            tracing::warn!(
                counter = "analytics.pii_scan.hits",
                property_id,
                kind = *kind,
                hits = *count,
                sampled = found.sampled,
                "the PII scan found personal data in stored events"
            );
        }
        tracing::info!(
            counter = "analytics.pii_scan.sampled",
            property_id,
            sampled = found.sampled,
            "analytics PII scan"
        );
        out.push(found);
    }
    Ok(out)
}

/// `analytics.pii_scan`.
#[must_use]
pub fn pii_scan_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(
        deps,
        PII_SCAN_KIND,
        Duration::from_secs(30 * 60),
        |d, cx| {
            Box::pin(async move {
                run_pii_scan(d, cx).await?;
                Ok(())
            })
        },
    )
}

/// Saturdays at 05:00 UTC.
#[must_use]
pub fn pii_scan_schedule() -> StaticSchedule {
    schedule(PII_SCAN_KIND, "0 5 * * 6")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_in_nested_properties_are_scanned_and_numbers_are_not() {
        let mut hits = BTreeMap::new();
        scan_event(
            ["/pricing", "", ""],
            r#"{"note":"write to jane.doe@mail.example","n":4111111111111111,"deep":{"list":["clean"]}}"#,
            &mut hits,
        );
        assert_eq!(hits.get("email"), Some(&1));
        assert_eq!(hits.get("card"), None);
    }

    #[test]
    fn a_clean_event_has_no_hits() {
        let mut hits = BTreeMap::new();
        scan_event(["/pricing", "plan=team", ""], "{}", &mut hits);
        assert!(hits.is_empty());
    }
}
