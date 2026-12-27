//! Client metrics (DT7a D15; ADR-0074 "Observability": 429 rate by reason), in the style of
//! `harness_integrations`' ingress metrics: no metrics crate exists yet (ADR-0017 follow-up), so
//! the values live here, are readable through [`ClientMetrics::snapshot`], and every update is
//! also a `tracing` event on target `wrapt_integrations::metrics`. Labels are fixed or
//! validated; nothing here ever holds a body, a key or Stripe's message.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Counter per status class (`2xx`, `3xx`, `4xx`, `5xx`, `error` for no answer).
pub const REQUESTS_TOTAL: &str = "integrations_stripe_requests_total";
/// Counter per `Stripe-Rate-Limited-Reason` (`unknown` when absent or malformed).
pub const RATE_LIMITED_TOTAL: &str = "integrations_stripe_rate_limited_total";
/// Counter of retried attempts.
pub const RETRIES_TOTAL: &str = "integrations_stripe_retries_total";

/// The tracing target of every metric update.
pub const TARGET: &str = "wrapt_integrations::metrics";

/// The client's counters; share one per process with an `Arc`.
#[derive(Debug, Default)]
pub struct ClientMetrics {
    inner: Mutex<MetricsSnapshot>,
}

/// A copy of the counters at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MetricsSnapshot {
    /// `integrations_stripe_requests_total{status_class}`.
    pub requests: BTreeMap<String, u64>,
    /// `integrations_stripe_rate_limited_total{reason}`.
    pub rate_limited: BTreeMap<String, u64>,
    /// `integrations_stripe_retries_total`.
    pub retries: u64,
}

impl ClientMetrics {
    fn lock(&self) -> MutexGuard<'_, MetricsSnapshot> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A copy of every counter.
    #[must_use]
    pub fn snapshot(&self) -> MetricsSnapshot {
        self.lock().clone()
    }

    /// One answer (`Some(status)`) or one attempt without an answer (`None`).
    pub(crate) fn inc_request(&self, status: Option<u16>) {
        let class = match status {
            Some(200..=299) => "2xx",
            Some(300..=399) => "3xx",
            Some(400..=499) => "4xx",
            Some(500..=599) => "5xx",
            Some(_) => "other",
            None => "error",
        };
        let value = bump(&mut self.lock().requests, class);
        tracing::debug!(target: "wrapt_integrations::metrics", metric = REQUESTS_TOTAL, value, status_class = class);
    }

    /// One 429; `reason` is already validated.
    pub(crate) fn inc_rate_limited(&self, reason: Option<&str>) {
        let reason = reason.unwrap_or("unknown");
        let value = bump(&mut self.lock().rate_limited, reason);
        tracing::debug!(target: "wrapt_integrations::metrics", metric = RATE_LIMITED_TOTAL, value, reason);
    }

    pub(crate) fn inc_retry(&self) {
        let value = {
            let mut s = self.lock();
            s.retries += 1;
            s.retries
        };
        tracing::debug!(target: "wrapt_integrations::metrics", metric = RETRIES_TOTAL, value);
    }
}

fn bump(map: &mut BTreeMap<String, u64>, label: &str) -> u64 {
    let slot = map.entry(label.to_owned()).or_insert(0);
    *slot += 1;
    *slot
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_count() {
        let m = ClientMetrics::default();
        m.inc_request(Some(200));
        m.inc_request(Some(204));
        m.inc_request(Some(429));
        m.inc_request(Some(503));
        m.inc_request(None);
        m.inc_rate_limited(Some("global-rate"));
        m.inc_rate_limited(None);
        m.inc_retry();
        let s = m.snapshot();
        assert_eq!(s.requests["2xx"], 2);
        assert_eq!(s.requests["4xx"], 1);
        assert_eq!(s.requests["5xx"], 1);
        assert_eq!(s.requests["error"], 1);
        assert_eq!(s.rate_limited["global-rate"], 1);
        assert_eq!(s.rate_limited["unknown"], 1);
        assert_eq!(s.retries, 1);
    }
}
