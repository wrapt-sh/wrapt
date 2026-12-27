//! In-process metrics (plan D13). No metrics crate exists yet (ADR-0017 follow-up), so the values
//! live here, are readable through [`Metrics::snapshot`] and every update is also emitted as a
//! `tracing` event with target `wrapt_jobs::metrics` and the fields `metric`, `value` and the
//! labels that apply.
//!
//! The worker, the reaper and the scheduler (later packages) update them; this module defines
//! the names and the shape.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Gauge per queue: `available` and `retryable` jobs that are due.
pub const QUEUE_DEPTH: &str = "jobs_queue_depth";
/// Gauge per queue: age in seconds of the oldest due `available` or `retryable` job.
pub const OLDEST_AVAILABLE_AGE_SECONDS: &str = "jobs_oldest_available_age_seconds";
/// Gauge per queue: `running` jobs.
pub const RUNNING: &str = "jobs_running";
/// Gauge per workflow kind and state: `running` and `waiting` runs.
pub const WORKFLOW_RUNS: &str = "workflow_runs";
/// Gauge per workflow kind: waiting runs whose wake time is more than five minutes past.
pub const WORKFLOW_RUNS_OVERDUE: &str = "workflow_runs_overdue";
/// Counter per kind and outcome.
pub const ATTEMPTS_TOTAL: &str = "jobs_attempts_total";
/// Counter per kind: jobs of a `critical` kind that were discarded.
pub const DISCARDED_CRITICAL_TOTAL: &str = "jobs_discarded_critical_total";
/// Histogram summary per kind: count, sum and max of attempt durations in seconds.
pub const DURATION_SECONDS: &str = "jobs_duration_seconds";

/// The tracing target of every metric update.
pub const TARGET: &str = "wrapt_jobs::metrics";

/// How an attempt ended (the `outcome` label of `jobs_attempts_total`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Outcome {
    /// The handler returned `Ok`.
    Completed,
    /// The attempt failed and the job will be retried.
    Retried,
    /// The job was discarded.
    Discarded,
    /// The handler asked to be run again later without using the attempt.
    Snoozed,
    /// The job was cancelled.
    Cancelled,
    /// The job was released without using the attempt (shutdown, unknown kind).
    Released,
    /// The worker no longer held the lease when the attempt ended.
    LeaseLost,
}

impl Outcome {
    /// The label value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Retried => "retried",
            Self::Discarded => "discarded",
            Self::Snoozed => "snoozed",
            Self::Cancelled => "cancelled",
            Self::Released => "released",
            Self::LeaseLost => "lease_lost",
        }
    }
}

/// Count, sum and maximum of attempt durations.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DurationStats {
    /// How many attempts.
    pub count: u64,
    /// Their total duration in seconds.
    pub sum_seconds: f64,
    /// The longest one in seconds.
    pub max_seconds: f64,
}

/// The metrics of this crate. The [`Jobs`](crate::Jobs) handle holds one behind an `Arc`.
#[derive(Debug, Default)]
pub struct Metrics {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default, Clone)]
struct Inner {
    queue_depth: BTreeMap<String, i64>,
    oldest_available_age_seconds: BTreeMap<String, f64>,
    running: BTreeMap<String, i64>,
    workflow_runs: BTreeMap<(String, String), i64>,
    workflow_runs_overdue: BTreeMap<String, i64>,
    attempts: BTreeMap<(String, Outcome), u64>,
    discarded_critical: BTreeMap<String, u64>,
    duration: BTreeMap<String, DurationStats>,
}

/// A copy of every metric at one moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetricsSnapshot {
    /// `jobs_queue_depth{queue}`.
    pub queue_depth: BTreeMap<String, i64>,
    /// `jobs_oldest_available_age_seconds{queue}`.
    pub oldest_available_age_seconds: BTreeMap<String, f64>,
    /// `jobs_running{queue}`.
    pub running: BTreeMap<String, i64>,
    /// `workflow_runs{kind,state}`, by `(kind, state)` for `running` and `waiting`.
    pub workflow_runs: BTreeMap<(String, String), i64>,
    /// `workflow_runs_overdue{kind}`; sampled kinds remain present with zero after they finish.
    pub workflow_runs_overdue: BTreeMap<String, i64>,
    /// `jobs_attempts_total{kind,outcome}`, by `(kind, outcome)`.
    pub attempts_total: BTreeMap<(String, Outcome), u64>,
    /// `jobs_discarded_critical_total{kind}`.
    pub discarded_critical_total: BTreeMap<String, u64>,
    /// `jobs_duration_seconds{kind}`.
    pub duration_seconds: BTreeMap<String, DurationStats>,
}

/// The three workflow gauges sampled together for one kind.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WorkflowSample {
    pub(crate) running: i64,
    pub(crate) waiting: i64,
    pub(crate) overdue: i64,
}

impl Metrics {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A copy of every metric.
    #[must_use]
    pub fn snapshot(&self) -> MetricsSnapshot {
        let i = self.lock().clone();
        MetricsSnapshot {
            queue_depth: i.queue_depth,
            oldest_available_age_seconds: i.oldest_available_age_seconds,
            running: i.running,
            workflow_runs: i.workflow_runs,
            workflow_runs_overdue: i.workflow_runs_overdue,
            attempts_total: i.attempts,
            discarded_critical_total: i.discarded_critical,
            duration_seconds: i.duration,
        }
    }

    pub(crate) fn set_queue_sample(
        &self,
        queue: &str,
        depth: i64,
        oldest_age_seconds: f64,
        running: i64,
    ) {
        {
            let mut i = self.lock();
            i.queue_depth.insert(queue.to_owned(), depth);
            i.oldest_available_age_seconds
                .insert(queue.to_owned(), oldest_age_seconds);
            i.running.insert(queue.to_owned(), running);
        }
        tracing::debug!(target: "wrapt_jobs::metrics", metric = QUEUE_DEPTH, value = depth, queue);
        tracing::debug!(target: "wrapt_jobs::metrics", metric = OLDEST_AVAILABLE_AGE_SECONDS, value = oldest_age_seconds, queue);
        tracing::debug!(target: "wrapt_jobs::metrics", metric = RUNNING, value = running, queue);
    }

    pub(crate) fn inc_attempt(&self, kind: &str, outcome: Outcome) {
        let value = {
            let mut i = self.lock();
            let slot = i.attempts.entry((kind.to_owned(), outcome)).or_insert(0);
            *slot += 1;
            *slot
        };
        tracing::debug!(target: "wrapt_jobs::metrics", metric = ATTEMPTS_TOTAL, value, kind, outcome = outcome.as_str());
    }

    pub(crate) fn set_workflow_samples(&self, mut samples: BTreeMap<String, WorkflowSample>) {
        {
            let mut i = self.lock();
            // An unregistered kind can disappear from the live rows after its final run.
            // Keep emitting its zero sample so neither snapshots nor exporters go stale.
            for kind in i.workflow_runs_overdue.keys() {
                samples.entry(kind.clone()).or_default();
            }
            for (kind, sample) in &samples {
                i.workflow_runs
                    .insert((kind.clone(), "running".into()), sample.running);
                i.workflow_runs
                    .insert((kind.clone(), "waiting".into()), sample.waiting);
                i.workflow_runs_overdue.insert(kind.clone(), sample.overdue);
            }
        }
        for (kind, sample) in samples {
            for (state, value) in [("running", sample.running), ("waiting", sample.waiting)] {
                tracing::debug!(target: "wrapt_jobs::metrics", metric = WORKFLOW_RUNS, value, kind, state);
            }
            tracing::debug!(target: "wrapt_jobs::metrics", metric = WORKFLOW_RUNS_OVERDUE, value = sample.overdue, kind);
        }
    }

    pub(crate) fn inc_discarded_critical(&self, kind: &str) {
        let value = {
            let mut i = self.lock();
            let slot = i.discarded_critical.entry(kind.to_owned()).or_insert(0);
            *slot += 1;
            *slot
        };
        tracing::debug!(target: "wrapt_jobs::metrics", metric = DISCARDED_CRITICAL_TOTAL, value, kind);
    }

    pub(crate) fn observe_duration(&self, kind: &str, seconds: f64) {
        {
            let mut i = self.lock();
            let slot = i.duration.entry(kind.to_owned()).or_default();
            slot.count += 1;
            slot.sum_seconds += seconds;
            if seconds > slot.max_seconds {
                slot.max_seconds = seconds;
            }
        }
        tracing::debug!(target: "wrapt_jobs::metrics", metric = DURATION_SECONDS, value = seconds, kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_snapshot_is_empty() {
        assert_eq!(Metrics::default().snapshot(), MetricsSnapshot::default());
    }

    #[test]
    fn gauges_overwrite_counters_add_and_durations_summarise() {
        let m = Metrics::default();
        m.set_queue_sample("default", 5, 1.5, 2);
        m.set_queue_sample("default", 3, 0.5, 1);
        m.inc_attempt("a.b", Outcome::Completed);
        m.inc_attempt("a.b", Outcome::Completed);
        m.inc_attempt("a.b", Outcome::Retried);
        m.inc_discarded_critical("a.b");
        m.observe_duration("a.b", 2.0);
        m.observe_duration("a.b", 4.0);
        let s = m.snapshot();
        assert_eq!(s.queue_depth["default"], 3);
        assert!((s.oldest_available_age_seconds["default"] - 0.5).abs() < f64::EPSILON);
        assert_eq!(s.running["default"], 1);
        assert_eq!(s.attempts_total[&("a.b".to_owned(), Outcome::Completed)], 2);
        assert_eq!(s.attempts_total[&("a.b".to_owned(), Outcome::Retried)], 1);
        assert_eq!(s.discarded_critical_total["a.b"], 1);
        let d = s.duration_seconds["a.b"];
        assert_eq!(d.count, 2);
        assert!((d.sum_seconds - 6.0).abs() < f64::EPSILON);
        assert!((d.max_seconds - 4.0).abs() < f64::EPSILON);
    }

    #[test]
    fn names_and_labels_are_the_documented_ones() {
        assert_eq!(QUEUE_DEPTH, "jobs_queue_depth");
        assert_eq!(
            OLDEST_AVAILABLE_AGE_SECONDS,
            "jobs_oldest_available_age_seconds"
        );
        assert_eq!(RUNNING, "jobs_running");
        assert_eq!(ATTEMPTS_TOTAL, "jobs_attempts_total");
        assert_eq!(DISCARDED_CRITICAL_TOTAL, "jobs_discarded_critical_total");
        assert_eq!(DURATION_SECONDS, "jobs_duration_seconds");
        let labels: Vec<&str> = [
            Outcome::Completed,
            Outcome::Retried,
            Outcome::Discarded,
            Outcome::Snoozed,
            Outcome::Cancelled,
            Outcome::Released,
            Outcome::LeaseLost,
        ]
        .into_iter()
        .map(Outcome::as_str)
        .collect();
        assert_eq!(
            labels,
            [
                "completed",
                "retried",
                "discarded",
                "snoozed",
                "cancelled",
                "released",
                "lease_lost"
            ]
        );
    }
}
