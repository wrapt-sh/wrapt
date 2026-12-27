//! In-process metrics (plan D8), in the style of the integrations ingress counters: the values
//! live here, are readable through [`PrivacyMetrics::snapshot`], and every update is a
//! `tracing` event with target `wrapt_privacy::metrics`.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Gauge: requests that still need attention.
pub const OPEN_REQUESTS: &str = "privacy_requests_open";
/// Gauge: whole days until the nearest deadline of an open request (negative when overdue).
pub const DAYS_TO_DUE_MIN: &str = "privacy_requests_days_to_due_min";
/// Counter per module: handler attempts that failed.
pub const HANDLER_FAILURES_TOTAL: &str = "privacy_handler_failures_total";
/// Counter per category: rows the sweeper deleted.
pub const SWEEP_DELETED_TOTAL: &str = "privacy_sweep_deleted_total";

/// The tracing target of every metric update.
pub const TARGET: &str = "wrapt_privacy::metrics";

/// The service's counters and gauges.
#[derive(Debug, Default)]
pub struct PrivacyMetrics {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default, Clone)]
struct Inner {
    open_requests: u64,
    days_to_due_min: Option<i64>,
    handler_failures: BTreeMap<String, u64>,
    sweep_deleted: BTreeMap<String, u64>,
}

/// A copy of the metrics at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrivacySnapshot {
    /// `privacy_requests_open`.
    pub open_requests: u64,
    /// `privacy_requests_days_to_due_min`; `None` while nothing is open.
    pub days_to_due_min: Option<i64>,
    /// `privacy_handler_failures_total{module}`.
    pub handler_failures: BTreeMap<String, u64>,
    /// `privacy_sweep_deleted_total{category}`.
    pub sweep_deleted: BTreeMap<String, u64>,
}

impl PrivacyMetrics {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A copy of every value.
    #[must_use]
    pub fn snapshot(&self) -> PrivacySnapshot {
        let i = self.lock().clone();
        PrivacySnapshot {
            open_requests: i.open_requests,
            days_to_due_min: i.days_to_due_min,
            handler_failures: i.handler_failures,
            sweep_deleted: i.sweep_deleted,
        }
    }

    pub(crate) fn set_open(&self, open: u64, days_to_due_min: Option<i64>) {
        {
            let mut i = self.lock();
            i.open_requests = open;
            i.days_to_due_min = days_to_due_min;
        }
        tracing::debug!(target: "wrapt_privacy::metrics", metric = OPEN_REQUESTS, value = open);
        if let Some(days) = days_to_due_min {
            tracing::debug!(target: "wrapt_privacy::metrics", metric = DAYS_TO_DUE_MIN, value = days);
        }
    }

    pub(crate) fn inc_handler_failure(&self, module: &str) {
        let value = {
            let mut i = self.lock();
            let slot = i.handler_failures.entry(module.to_owned()).or_insert(0);
            *slot += 1;
            *slot
        };
        tracing::debug!(target: "wrapt_privacy::metrics", metric = HANDLER_FAILURES_TOTAL, value, module);
    }

    pub(crate) fn add_sweep_deleted(&self, category: &str, deleted: u64) {
        if deleted == 0 {
            return;
        }
        let value = {
            let mut i = self.lock();
            let slot = i.sweep_deleted.entry(category.to_owned()).or_insert(0);
            *slot += deleted;
            *slot
        };
        tracing::debug!(target: "wrapt_privacy::metrics", metric = SWEEP_DELETED_TOTAL, value, category);
    }
}
