//! In-process metrics (plan D12). No metrics crate exists yet (ADR-0017 follow-up), so the values
//! live here, are readable through [`Metrics::snapshot`] and every update is also emitted as a
//! `tracing` event with target `wrapt_events::metrics` and the fields `metric`, `value` and,
//! where it applies, `consumer`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Gauge: `published_at - occurred_at` in seconds of the oldest row of the last batch.
pub const PUBLISH_LAG_SECONDS: &str = "events_publish_lag_seconds";
/// Gauge per consumer: head `feed_seq` minus the consumer's cursor.
pub const CONSUMER_LAG: &str = "events_consumer_lag";
/// Counter per consumer: events parked as dead letters.
pub const DEAD_LETTERS_TOTAL: &str = "events_dead_letters_total";
/// Counter: audit records an asynchronous writer had to drop.
pub const AUDIT_ASYNC_DROPPED_TOTAL: &str = "audit_async_dropped_total";

/// The tracing target of every metric update.
pub const TARGET: &str = "wrapt_events::metrics";

/// The metrics of this crate. The [`Events`](crate::Events) handle holds one behind an `Arc`;
/// read it with [`Events::metrics`](crate::Events::metrics).
#[derive(Debug, Default)]
pub struct Metrics {
    /// `f64` bits.
    publish_lag_seconds: AtomicU64,
    consumer_lag: Mutex<BTreeMap<String, i64>>,
    dead_letters: Mutex<BTreeMap<String, u64>>,
    audit_dropped: AtomicU64,
}

/// A copy of every metric at one moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetricsSnapshot {
    /// `events_publish_lag_seconds`; 0 before the first batch.
    pub publish_lag_seconds: f64,
    /// `events_consumer_lag{consumer}`, by consumer name.
    pub consumer_lag: BTreeMap<String, i64>,
    /// `events_dead_letters_total{consumer}`, by consumer name.
    pub dead_letters_total: BTreeMap<String, u64>,
    /// `audit_async_dropped_total`.
    pub audit_async_dropped_total: u64,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Metrics {
    /// A copy of every metric.
    #[must_use]
    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            publish_lag_seconds: f64::from_bits(self.publish_lag_seconds.load(Ordering::Relaxed)),
            consumer_lag: locked(&self.consumer_lag).clone(),
            dead_letters_total: locked(&self.dead_letters).clone(),
            audit_async_dropped_total: self.audit_dropped.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn set_publish_lag_seconds(&self, seconds: f64) {
        self.publish_lag_seconds
            .store(seconds.to_bits(), Ordering::Relaxed);
        tracing::debug!(target: "wrapt_events::metrics", metric = PUBLISH_LAG_SECONDS, value = seconds);
    }

    pub(crate) fn set_consumer_lag(&self, consumer: &str, lag: i64) {
        locked(&self.consumer_lag).insert(consumer.to_owned(), lag);
        tracing::debug!(target: "wrapt_events::metrics", metric = CONSUMER_LAG, value = lag, consumer);
    }

    pub(crate) fn inc_dead_letters(&self, consumer: &str) {
        let value = {
            let mut map = locked(&self.dead_letters);
            let slot = map.entry(consumer.to_owned()).or_insert(0);
            *slot += 1;
            *slot
        };
        tracing::debug!(target: "wrapt_events::metrics", metric = DEAD_LETTERS_TOTAL, value, consumer);
    }

    #[allow(dead_code)] // The audit writer calls it.
    pub(crate) fn inc_audit_async_dropped(&self) {
        let value = self.audit_dropped.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::debug!(target: "wrapt_events::metrics", metric = AUDIT_ASYNC_DROPPED_TOTAL, value);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    #[test]
    fn a_new_snapshot_is_empty() {
        assert_eq!(Metrics::default().snapshot(), MetricsSnapshot::default());
    }

    #[test]
    fn gauges_overwrite_and_counters_add() {
        let m = Metrics::default();
        m.set_publish_lag_seconds(1.5);
        m.set_publish_lag_seconds(0.25);
        m.set_consumer_lag("a", 10);
        m.set_consumer_lag("a", 3);
        m.set_consumer_lag("b", -1);
        m.inc_dead_letters("a");
        m.inc_dead_letters("a");
        m.inc_dead_letters("b");
        m.inc_audit_async_dropped();
        let s = m.snapshot();
        assert!((s.publish_lag_seconds - 0.25).abs() < f64::EPSILON);
        assert_eq!(s.consumer_lag["a"], 3);
        assert_eq!(s.consumer_lag["b"], -1);
        assert_eq!(s.dead_letters_total["a"], 2);
        assert_eq!(s.dead_letters_total["b"], 1);
        assert_eq!(s.audit_async_dropped_total, 1);
    }

    #[test]
    fn names_are_the_documented_ones() {
        assert_eq!(PUBLISH_LAG_SECONDS, "events_publish_lag_seconds");
        assert_eq!(CONSUMER_LAG, "events_consumer_lag");
        assert_eq!(DEAD_LETTERS_TOTAL, "events_dead_letters_total");
        assert_eq!(AUDIT_ASYNC_DROPPED_TOTAL, "audit_async_dropped_total");
    }

    /// `(target, metric, value, consumer)`.
    type Update = (String, String, String, Option<String>);

    #[derive(Default)]
    struct Seen(Mutex<Vec<Update>>);

    struct Collect(Arc<Seen>);

    #[derive(Default)]
    struct Fields {
        metric: String,
        value: String,
        consumer: Option<String>,
    }

    impl Visit for Fields {
        fn record_str(&mut self, field: &Field, value: &str) {
            match field.name() {
                "metric" => self.metric = value.to_owned(),
                "consumer" => self.consumer = Some(value.to_owned()),
                _ => {}
            }
        }
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            let text = format!("{value:?}");
            match field.name() {
                "metric" => self.metric = text,
                "value" => self.value = text,
                "consumer" => self.consumer = Some(text),
                _ => {}
            }
        }
    }

    impl Subscriber for Collect {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            let mut f = Fields::default();
            event.record(&mut f);
            locked(&self.0.0).push((
                event.metadata().target().to_owned(),
                f.metric,
                f.value,
                f.consumer,
            ));
        }
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    #[test]
    fn every_update_is_a_tracing_event() {
        // The scoped subscriber is thread-local, but a callsite's cached interest is global: a
        // test on another thread that hits the callsite while no subscriber is installed can
        // make it `never` for a moment. Rebuild the cache and retry until the run is complete.
        let mut got = Vec::new();
        for _ in 0..100 {
            let seen = Arc::new(Seen::default());
            let m = Metrics::default();
            tracing::subscriber::with_default(Collect(seen.clone()), || {
                tracing::callsite::rebuild_interest_cache();
                m.set_publish_lag_seconds(2.0);
                m.set_consumer_lag("c1", 7);
                m.inc_dead_letters("c1");
                m.inc_audit_async_dropped();
            });
            got = locked(&seen.0).clone();
            if got.len() == 4 {
                break;
            }
            std::thread::yield_now();
        }
        let t = TARGET.to_owned();
        assert_eq!(
            got,
            vec![
                (t.clone(), PUBLISH_LAG_SECONDS.into(), "2.0".into(), None),
                (
                    t.clone(),
                    CONSUMER_LAG.into(),
                    "7".into(),
                    Some("c1".into())
                ),
                (
                    t.clone(),
                    DEAD_LETTERS_TOTAL.into(),
                    "1".into(),
                    Some("c1".into())
                ),
                (t, AUDIT_ASYNC_DROPPED_TOTAL.into(), "1".into(), None),
            ]
        );
    }
}
