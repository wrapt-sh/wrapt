//! In-process ingress metrics (D11), in the style of `wrapt_jobs::metrics`: no metrics crate
//! exists yet (ADR-0017 follow-up), so the values live here, are readable through
//! [`IngressMetrics::snapshot`], and every update is also a `tracing` event with target
//! `wrapt_integrations::metrics`.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Counter per provider and status.
pub const DELIVERIES_TOTAL: &str = "integrations_webhook_deliveries_total";
/// Counter per provider: deliveries whose signature did not verify.
pub const VERIFICATION_FAILURES_TOTAL: &str = "integrations_webhook_verification_failures_total";

/// The tracing target of every metric update.
pub const TARGET: &str = "wrapt_integrations::metrics";

/// The ingress counters.
#[derive(Debug, Default)]
pub struct IngressMetrics {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default, Clone)]
struct Inner {
    deliveries: BTreeMap<(String, String), u64>,
    verification_failures: BTreeMap<String, u64>,
}

/// A copy of the counters at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IngressSnapshot {
    /// `integrations_webhook_deliveries_total{provider,status}`, by `(provider, status)`.
    /// Statuses: `accepted`, `duplicate`, `handshake`, `unauthorized`, `too_large`, `malformed`.
    pub deliveries: BTreeMap<(String, String), u64>,
    /// `integrations_webhook_verification_failures_total{provider}`.
    pub verification_failures: BTreeMap<String, u64>,
}

impl IngressMetrics {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A copy of every counter.
    #[must_use]
    pub fn snapshot(&self) -> IngressSnapshot {
        let i = self.lock().clone();
        IngressSnapshot {
            deliveries: i.deliveries,
            verification_failures: i.verification_failures,
        }
    }

    pub(crate) fn inc_delivery(&self, provider: &str, status: &str) {
        let value = {
            let mut i = self.lock();
            let slot = i
                .deliveries
                .entry((provider.to_owned(), status.to_owned()))
                .or_insert(0);
            *slot += 1;
            *slot
        };
        tracing::debug!(target: "wrapt_integrations::metrics", metric = DELIVERIES_TOTAL, value, provider, status);
    }

    pub(crate) fn inc_verification_failure(&self, provider: &str) {
        let value = {
            let mut i = self.lock();
            let slot = i
                .verification_failures
                .entry(provider.to_owned())
                .or_insert(0);
            *slot += 1;
            *slot
        };
        tracing::debug!(target: "wrapt_integrations::metrics", metric = VERIFICATION_FAILURES_TOTAL, value, provider);
    }
}
