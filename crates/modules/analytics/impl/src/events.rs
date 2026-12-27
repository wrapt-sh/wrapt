//! The activity describer for metric events (ADR-0006): one timeline entry per event, naming the
//! metric by its `[[MET-n]]` mention, never its definition.

use serde_json::json;
use wrapt_analytics_api::{
    MetricCertifiedV1, MetricCreatedV1, MetricDeprecatedV1, MetricVersionedV1,
};
use wrapt_events::{ActivityDescriber, ActivityDraft, Event};

pub(crate) const METRIC_CREATED: &str = "analytics.metric.created";
/// A display-only change (name, description, tags, owner): no new version, no timeline entry; it
/// re-indexes the metric for search.
pub(crate) const METRIC_UPDATED: &str = "analytics.metric.updated";
pub(crate) const METRIC_VERSIONED: &str = "analytics.metric.versioned";
pub(crate) const METRIC_CERTIFIED: &str = "analytics.metric.certified";
pub(crate) const METRIC_DEPRECATED: &str = "analytics.metric.deprecated";

pub(crate) struct MetricDescriber;

impl ActivityDescriber for MetricDescriber {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        let reference = &event.subject.reference;
        let payload = event.payload.clone();
        let (kind, summary, version) = match event.event_type.as_str() {
            METRIC_CREATED => match serde_json::from_value::<MetricCreatedV1>(payload) {
                Ok(p) => (
                    "created",
                    format!("Created metric [[{reference}]]"),
                    p.version,
                ),
                Err(_) => return Vec::new(),
            },
            METRIC_VERSIONED => match serde_json::from_value::<MetricVersionedV1>(payload) {
                Ok(p) => (
                    "versioned",
                    format!(
                        "Changed the computation of [[{reference}]] (version {})",
                        p.version
                    ),
                    p.version,
                ),
                Err(_) => return Vec::new(),
            },
            METRIC_CERTIFIED => match serde_json::from_value::<MetricCertifiedV1>(payload) {
                Ok(p) => (
                    "certified",
                    format!("Certified version {} of [[{reference}]]", p.version),
                    p.version,
                ),
                Err(_) => return Vec::new(),
            },
            METRIC_DEPRECATED => match serde_json::from_value::<MetricDeprecatedV1>(payload) {
                Ok(p) => (
                    "deprecated",
                    format!("Deprecated [[{reference}]]"),
                    p.version,
                ),
                Err(_) => return Vec::new(),
            },
            _ => return Vec::new(),
        };
        vec![ActivityDraft::new(
            kind,
            summary,
            json!({ "version": version }),
        )]
    }
}
