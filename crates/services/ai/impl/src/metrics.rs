//! In-process counters with one tracing event per update (plan D10).

use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
};

/// Calls by route, requested model and outcome.
pub const CALLS_TOTAL: &str = "ai_calls_total";
/// Tokens by route, requested model and token type, including cache reads.
pub const TOKENS_TOTAL: &str = "ai_tokens_total";
/// Refusals by route and category.
pub const REFUSALS_TOTAL: &str = "ai_refusals_total";
/// Rate limits by model and lane.
pub const RATE_LIMITED_TOTAL: &str = "ai_rate_limited_total";
/// Latency in seconds by route.
pub const LATENCY_SECONDS: &str = "ai_latency_seconds";
/// Ignored runtime overrides by route.
pub const OVERRIDE_REJECTED_TOTAL: &str = "ai_override_rejected_total";
/// The tracing target used by all metric updates.
pub const TARGET: &str = "wrapt_ai::metrics";

/// Metrics shared by an AI service; snapshots contain labels and counts only.
#[derive(Debug, Default)]
pub struct Metrics {
    inner: Mutex<MetricsSnapshot>,
}

/// A copy of the in-process metrics at one instant.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct MetricsSnapshot {
    /// `ai_calls_total{route,model,outcome}`.
    pub calls_total: BTreeMap<(String, String, String), u64>,
    /// `ai_tokens_total{route,model,type}`.
    pub tokens_total: BTreeMap<(String, String, String), u64>,
    /// `ai_refusals_total{route,category}`.
    pub refusals_total: BTreeMap<(String, String), u64>,
    /// `ai_rate_limited_total{model,lane}`.
    pub rate_limited_total: BTreeMap<(String, String), u64>,
    /// `ai_latency_seconds{route}`.
    pub latency_seconds: BTreeMap<String, DurationStats>,
    /// `ai_override_rejected_total{route}`.
    pub override_rejected_total: BTreeMap<String, u64>,
}

impl Metrics {
    fn lock(&self) -> MutexGuard<'_, MetricsSnapshot> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Process-wide metrics for override evaluation outside an AI service handle.
    #[must_use]
    pub fn global() -> &'static Self {
        static METRICS: OnceLock<Metrics> = OnceLock::new();
        METRICS.get_or_init(Self::default)
    }

    /// Copies the current counts without retaining a lock.
    #[must_use]
    pub fn snapshot(&self) -> MetricsSnapshot {
        self.lock().clone()
    }

    pub(crate) fn inc_override_rejected(&self, route: &str) {
        let value = {
            let mut inner = self.lock();
            let count = inner
                .override_rejected_total
                .entry(route.to_owned())
                .or_default();
            *count += 1;
            *count
        };
        tracing::debug!(target: "wrapt_ai::metrics", metric = OVERRIDE_REJECTED_TOTAL, value, route);
    }
}

/// Count, sum and maximum for request latency in seconds.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct DurationStats {
    /// Number of requests observed.
    pub count: u64,
    /// Sum of request durations.
    pub sum_seconds: f64,
    /// Maximum request duration.
    pub max_seconds: f64,
}

impl Metrics {
    pub(crate) fn rate_limited(&self, model: &str, lane: &str) {
        let value = {
            let mut inner = self.lock();
            let slot = inner
                .rate_limited_total
                .entry((model.into(), lane.into()))
                .or_default();
            *slot += 1;
            *slot
        };
        tracing::debug!(target: "wrapt_ai::metrics", metric = RATE_LIMITED_TOTAL, value, model, lane);
    }
    pub(crate) fn completed(
        &self,
        route: &str,
        model: &str,
        outcome: &str,
        usage: wrapt_ai_api::Usage,
        category: Option<&str>,
        seconds: f64,
    ) {
        let value = {
            let mut inner = self.lock();
            let slot = inner
                .calls_total
                .entry((route.into(), model.into(), outcome.into()))
                .or_default();
            *slot += 1;
            *slot
        };
        tracing::debug!(target: "wrapt_ai::metrics", metric = CALLS_TOTAL, value, route, model, outcome);
        for (kind, amount) in [
            ("input", usage.input_tokens),
            ("output", usage.output_tokens),
            ("cache_read", usage.cache_read_tokens),
            ("cache_creation", usage.cache_creation_tokens),
        ] {
            let value = {
                let mut inner = self.lock();
                let slot = inner
                    .tokens_total
                    .entry((route.into(), model.into(), kind.into()))
                    .or_default();
                *slot = slot.saturating_add(amount);
                *slot
            };
            tracing::debug!(target: "wrapt_ai::metrics", metric = TOKENS_TOTAL, value, route, model, r#type=kind);
        }
        if outcome == "refused" {
            let category = category.unwrap_or("unknown");
            let value = {
                let mut inner = self.lock();
                let slot = inner
                    .refusals_total
                    .entry((route.into(), category.into()))
                    .or_default();
                *slot += 1;
                *slot
            };
            tracing::debug!(target: "wrapt_ai::metrics", metric = REFUSALS_TOTAL, value, route, category);
        }
        {
            let mut inner = self.lock();
            let slot = inner.latency_seconds.entry(route.into()).or_default();
            slot.count += 1;
            slot.sum_seconds += seconds;
            slot.max_seconds = slot.max_seconds.max(seconds);
        }
        tracing::debug!(target: "wrapt_ai::metrics", metric = LATENCY_SECONDS, value=seconds, route);
    }
}
