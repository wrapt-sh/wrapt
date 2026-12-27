//! In-process metrics (KR8 plan D18, T14). No metrics crate exists yet (ADR-0017 follow-up), so
//! the values live here, are readable through [`Metrics::snapshot`] and every update is also
//! emitted as a `tracing` event with target `wrapt_realtime::metrics` and the fields `metric`
//! and `value`.

use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::hub::HubStats;

/// Gauge: open connections.
pub const WS_CONNECTIONS: &str = "ws_connections";
/// Gauge: active subscriptions of all connections.
pub const WS_SUBSCRIPTIONS: &str = "ws_subscriptions";
/// Gauge: now minus the `occurred_at` of the newest feed item, in seconds.
pub const FEED_LAG_SECONDS: &str = "realtime_feed_lag_seconds";
/// Gauge: notifications sent over the last second.
pub const NOTIFY_PER_SECOND: &str = "realtime_notify_per_second";
/// Counter: connections closed because their outbound queue overflowed (`4008`).
pub const SLOW_CONSUMER_CLOSES_TOTAL: &str = "ws_slow_consumer_closes_total";
/// Counter: broadcast messages dropped (oversized, or lost from a full send buffer).
pub const BROADCAST_DROPPED_TOTAL: &str = "realtime_broadcast_dropped_total";
/// Summary: serialized bytes queued for a connection, sampled at each write.
pub const OUTBOUND_QUEUE_BYTES: &str = "ws_outbound_queue_bytes";
/// Summary: seconds from an event's `occurred_at` to its `change` frame being written.
pub const CHANGE_DELIVERY_SECONDS: &str = "realtime_change_delivery_seconds";

/// The tracing target of every metric update.
pub const TARGET: &str = "wrapt_realtime::metrics";

/// Count, sum and maximum of observed values.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Summary {
    /// How many values.
    pub count: u64,
    /// Their sum.
    pub sum: f64,
    /// The largest one.
    pub max: f64,
}

impl Summary {
    fn observe(&mut self, value: f64) {
        self.count += 1;
        self.sum += value;
        if value > self.max {
            self.max = value;
        }
    }
}

/// The metrics of this crate. The realtime handle holds one behind an `Arc`.
#[derive(Debug, Default)]
pub struct Metrics {
    inner: Mutex<MetricsSnapshot>,
}

/// A copy of every metric at one moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetricsSnapshot {
    /// `ws_connections`.
    pub ws_connections: usize,
    /// `ws_subscriptions`.
    pub ws_subscriptions: usize,
    /// `realtime_feed_lag_seconds`; 0 before the first sample.
    pub realtime_feed_lag_seconds: f64,
    /// `realtime_notify_per_second`.
    pub realtime_notify_per_second: f64,
    /// `ws_slow_consumer_closes_total`.
    pub ws_slow_consumer_closes_total: u64,
    /// `realtime_broadcast_dropped_total`.
    pub realtime_broadcast_dropped_total: u64,
    /// `ws_outbound_queue_bytes`.
    pub ws_outbound_queue_bytes: Summary,
    /// `realtime_change_delivery_seconds`.
    pub realtime_change_delivery_seconds: Summary,
}

impl Metrics {
    fn lock(&self) -> MutexGuard<'_, MetricsSnapshot> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A copy of every metric.
    #[must_use]
    pub fn snapshot(&self) -> MetricsSnapshot {
        self.lock().clone()
    }

    pub(crate) fn set_connections(&self, value: usize) {
        self.lock().ws_connections = value;
        tracing::debug!(target: "wrapt_realtime::metrics", metric = WS_CONNECTIONS, value);
    }

    pub(crate) fn set_subscriptions(&self, value: usize) {
        self.lock().ws_subscriptions = value;
        tracing::debug!(target: "wrapt_realtime::metrics", metric = WS_SUBSCRIPTIONS, value);
    }

    /// Sets the connection and subscription gauges from the hub's counters, and raises the
    /// slow-consumer counter to the hub's (the hub counts every overflow once).
    pub fn observe_hub(&self, stats: &HubStats) {
        self.set_connections(stats.connections);
        self.set_subscriptions(stats.subscriptions);
        let value = {
            let mut i = self.lock();
            if stats.slow_consumer_closes <= i.ws_slow_consumer_closes_total {
                return;
            }
            i.ws_slow_consumer_closes_total = stats.slow_consumer_closes;
            i.ws_slow_consumer_closes_total
        };
        tracing::debug!(target: "wrapt_realtime::metrics", metric = SLOW_CONSUMER_CLOSES_TOTAL, value);
    }

    /// Sets `realtime_feed_lag_seconds`.
    pub fn set_feed_lag_seconds(&self, value: f64) {
        self.lock().realtime_feed_lag_seconds = value;
        tracing::debug!(target: "wrapt_realtime::metrics", metric = FEED_LAG_SECONDS, value);
    }

    /// Sets `realtime_notify_per_second`. The broadcaster calls it (G3b).
    pub(crate) fn set_notify_per_second(&self, value: f64) {
        self.lock().realtime_notify_per_second = value;
        tracing::debug!(target: "wrapt_realtime::metrics", metric = NOTIFY_PER_SECOND, value);
    }

    /// Counts dropped broadcast messages. The broadcaster calls it (G3b).
    pub(crate) fn add_broadcast_dropped(&self, count: u64) {
        let value = {
            let mut i = self.lock();
            i.realtime_broadcast_dropped_total += count;
            i.realtime_broadcast_dropped_total
        };
        tracing::debug!(target: "wrapt_realtime::metrics", metric = BROADCAST_DROPPED_TOTAL, value);
    }

    /// Samples the bytes queued for a connection (at each write).
    pub(crate) fn observe_queue_bytes(&self, bytes: usize) {
        #[allow(clippy::cast_precision_loss)] // A queue holds at most a few MiB.
        let value = bytes as f64;
        self.lock().ws_outbound_queue_bytes.observe(value);
        tracing::debug!(target: "wrapt_realtime::metrics", metric = OUTBOUND_QUEUE_BYTES, value = bytes);
    }

    /// Records how long a `change` frame took from its event to the socket.
    pub(crate) fn observe_change_delivery_seconds(&self, seconds: f64) {
        self.lock()
            .realtime_change_delivery_seconds
            .observe(seconds);
        tracing::debug!(target: "wrapt_realtime::metrics", metric = CHANGE_DELIVERY_SECONDS, value = seconds);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::Mutex;

    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    use super::*;

    #[test]
    fn a_new_snapshot_is_empty() {
        assert_eq!(Metrics::default().snapshot(), MetricsSnapshot::default());
    }

    #[test]
    fn gauges_overwrite_counters_add_and_summaries_summarise() {
        let m = Metrics::default();
        m.set_connections(3);
        m.set_connections(2);
        m.set_subscriptions(9);
        m.set_feed_lag_seconds(1.5);
        m.set_feed_lag_seconds(0.25);
        m.set_notify_per_second(40.0);
        m.observe_hub(&HubStats {
            connections: 2,
            subscriptions: 9,
            slow_consumer_closes: 2,
        });
        m.add_broadcast_dropped(3);
        m.observe_queue_bytes(100);
        m.observe_queue_bytes(700);
        m.observe_queue_bytes(400);
        m.observe_change_delivery_seconds(0.5);
        m.observe_change_delivery_seconds(1.5);
        let s = m.snapshot();
        assert_eq!(s.ws_connections, 2);
        assert_eq!(s.ws_subscriptions, 9);
        assert!((s.realtime_feed_lag_seconds - 0.25).abs() < f64::EPSILON);
        assert!((s.realtime_notify_per_second - 40.0).abs() < f64::EPSILON);
        assert_eq!(s.ws_slow_consumer_closes_total, 2);
        assert_eq!(s.realtime_broadcast_dropped_total, 3);
        assert_eq!(s.ws_outbound_queue_bytes.count, 3);
        assert!((s.ws_outbound_queue_bytes.sum - 1200.0).abs() < f64::EPSILON);
        assert!((s.ws_outbound_queue_bytes.max - 700.0).abs() < f64::EPSILON);
        assert_eq!(s.realtime_change_delivery_seconds.count, 2);
        assert!((s.realtime_change_delivery_seconds.sum - 2.0).abs() < f64::EPSILON);
        assert!((s.realtime_change_delivery_seconds.max - 1.5).abs() < f64::EPSILON);
    }

    #[test]
    fn names_are_the_documented_ones() {
        assert_eq!(WS_CONNECTIONS, "ws_connections");
        assert_eq!(WS_SUBSCRIPTIONS, "ws_subscriptions");
        assert_eq!(FEED_LAG_SECONDS, "realtime_feed_lag_seconds");
        assert_eq!(NOTIFY_PER_SECOND, "realtime_notify_per_second");
        assert_eq!(SLOW_CONSUMER_CLOSES_TOTAL, "ws_slow_consumer_closes_total");
        assert_eq!(BROADCAST_DROPPED_TOTAL, "realtime_broadcast_dropped_total");
        assert_eq!(OUTBOUND_QUEUE_BYTES, "ws_outbound_queue_bytes");
        assert_eq!(CHANGE_DELIVERY_SECONDS, "realtime_change_delivery_seconds");
        assert_eq!(TARGET, "wrapt_realtime::metrics");
    }

    #[test]
    fn hub_stats_set_the_gauges_and_never_lower_the_counter() {
        use crate::hub::HubStats;
        let m = Metrics::default();
        m.observe_hub(&HubStats {
            connections: 4,
            subscriptions: 11,
            slow_consumer_closes: 2,
        });
        m.observe_hub(&HubStats {
            connections: 1,
            subscriptions: 2,
            slow_consumer_closes: 1,
        });
        let s = m.snapshot();
        assert_eq!((s.ws_connections, s.ws_subscriptions), (1, 2));
        assert_eq!(s.ws_slow_consumer_closes_total, 2);
    }

    /// `(target, metric, value)`.
    type Update = (String, String, String);

    #[derive(Default)]
    struct Fields {
        metric: String,
        value: String,
    }

    impl Visit for Fields {
        fn record_str(&mut self, field: &Field, value: &str) {
            if field.name() == "metric" {
                value.clone_into(&mut self.metric);
            }
        }
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            match field.name() {
                "metric" => self.metric = format!("{value:?}").trim_matches('"').to_owned(),
                "value" => self.value = format!("{value:?}"),
                _ => {}
            }
        }
        fn record_i64(&mut self, field: &Field, value: i64) {
            if field.name() == "value" {
                self.value = value.to_string();
            }
        }
        fn record_u64(&mut self, field: &Field, value: u64) {
            if field.name() == "value" {
                self.value = value.to_string();
            }
        }
        fn record_f64(&mut self, field: &Field, value: f64) {
            if field.name() == "value" {
                self.value = value.to_string();
            }
        }
    }

    struct Collect(Arc<Mutex<Vec<Update>>>);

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
            self.0
                .lock()
                .unwrap()
                .push((event.metadata().target().to_owned(), f.metric, f.value));
        }
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    #[test]
    fn every_update_is_also_a_tracing_event_with_the_metrics_target() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let m = Metrics::default();
        tracing::subscriber::with_default(Collect(Arc::clone(&seen)), || {
            m.set_connections(5);
            m.add_broadcast_dropped(1);
            m.observe_queue_bytes(12);
            m.set_feed_lag_seconds(2.5);
        });
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                (TARGET.to_owned(), WS_CONNECTIONS.to_owned(), "5".to_owned()),
                (
                    TARGET.to_owned(),
                    BROADCAST_DROPPED_TOTAL.to_owned(),
                    "1".to_owned()
                ),
                (
                    TARGET.to_owned(),
                    OUTBOUND_QUEUE_BYTES.to_owned(),
                    "12".to_owned()
                ),
                (
                    TARGET.to_owned(),
                    FEED_LAG_SECONDS.to_owned(),
                    "2.5".to_owned()
                ),
            ]
        );
    }
}
