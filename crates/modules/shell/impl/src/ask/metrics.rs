//! Ask's metrics (ADR-0129 "Implementation notes"): `shell_ask_turns_total{state}`,
//! `shell_ask_tool_calls_total` and `shell_ask_turn_seconds`. In-process counters with one tracing
//! event per update, as the `ai` crate's are; they carry states and counts, never content.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// Turns by final state.
pub const TURNS_TOTAL: &str = "shell_ask_turns_total";
/// Tool calls made by Ask turns.
pub const TOOL_CALLS_TOTAL: &str = "shell_ask_tool_calls_total";
/// How long turns took, in seconds.
pub const TURN_SECONDS: &str = "shell_ask_turn_seconds";

/// A copy of the counters at one instant.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct AskMetricsSnapshot {
    /// `shell_ask_turns_total{state}`.
    pub turns_total: BTreeMap<String, u64>,
    /// `shell_ask_tool_calls_total`.
    pub tool_calls_total: u64,
    /// `shell_ask_turn_seconds`: count and sum.
    pub turn_seconds_count: u64,
    /// `shell_ask_turn_seconds`: the sum of the observations.
    pub turn_seconds_sum: f64,
}

/// The process's Ask metrics.
#[derive(Debug, Default)]
pub struct AskMetrics {
    inner: Mutex<AskMetricsSnapshot>,
}

impl AskMetrics {
    /// The process-wide counters.
    #[must_use]
    pub fn global() -> &'static Self {
        static METRICS: OnceLock<AskMetrics> = OnceLock::new();
        METRICS.get_or_init(Self::default)
    }

    /// A copy of the counters.
    #[must_use]
    pub fn snapshot(&self) -> AskMetricsSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn turn(&self, state: &str, took: Duration) {
        let mut m = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let value = {
            let n = m.turns_total.entry(state.to_owned()).or_default();
            *n += 1;
            *n
        };
        m.turn_seconds_count += 1;
        m.turn_seconds_sum += took.as_secs_f64();
        drop(m);
        tracing::debug!(target: "wrapt_shell::metrics", metric = TURNS_TOTAL, value, state);
        tracing::debug!(
            target: "wrapt_shell::metrics",
            metric = TURN_SECONDS,
            value = took.as_secs_f64()
        );
    }

    pub(crate) fn tool_call(&self) {
        let mut m = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        m.tool_calls_total += 1;
        let value = m.tool_calls_total;
        drop(m);
        tracing::debug!(target: "wrapt_shell::metrics", metric = TOOL_CALLS_TOTAL, value);
    }
}
