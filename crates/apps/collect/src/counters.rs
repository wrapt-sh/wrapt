//! Per-property edge counters (plan DT3 D17, ADR-0017, ADR-0060): messages received, accepted,
//! refused by reason, dropped by reason (consent and the other drops), bot-flagged events,
//! personal-data removals by kind and rate-limited requests.
//!
//! `wrapt-telemetry` has no meter API yet (the OpenTelemetry export is an ADR-0017 follow-up),
//! so [`run_reporter`] emits the change of every property's counters since the last report as one
//! structured `tracing` info event per property per minute. Batches by sink outcome, dropped
//! batches and queue bytes are the ingestor's own [`crate::batch::CounterValues`].
//!
//! The same change is also written, one row per property, counter and reason, to
//! `analytics.ingest_counters` by a [`Flusher`] (DT6b I4), which is where the
//! ingestion health page (PA-FR-55) and the tracking-health job read it back: the counters live
//! in the edge's memory, and the app has no other way to see them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_analytics_ingest::rows::IngestCounterRow;

use crate::clock::{Clock, floor_minute};
use crate::pipeline::Outcome;
use crate::registry::PiiAction;
use crate::sinks::CounterSink;
use crate::snapshot::SnapshotHandle;

/// How often [`run_reporter`] emits.
pub const REPORT_INTERVAL: Duration = Duration::from_secs(60);

/// One property's counters.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PropertyCounts {
    /// Messages in requests that resolved to the property.
    pub received: u64,
    /// Messages that were not refused (a dropped message counts: the sender cannot act on it).
    pub accepted: u64,
    /// Refused messages by reason.
    pub rejected: BTreeMap<&'static str, u64>,
    /// Messages dropped without being stored, by reason (the consent reasons among them).
    pub dropped: BTreeMap<&'static str, u64>,
    /// Stored events flagged as bots.
    pub bots: u64,
    /// Personal-data removals by kind.
    pub pii_removals: BTreeMap<&'static str, u64>,
    /// Requests answered 429.
    pub rate_limited: u64,
    /// Checked events stamped `planned` (events dropped in strict mode included).
    pub schema_planned: u64,
    /// Checked events stamped `unplanned` (events dropped in strict mode included).
    pub schema_unplanned: u64,
    /// Checked events stamped `violation` by the rule they broke (dropped ones included).
    pub schema_violations: BTreeMap<&'static str, u64>,
    /// Registry `pii` properties removed or hashed, per event, property and action (PA-FR-10).
    pub registry_pii: BTreeMap<PiiAction, u64>,
}

impl PropertyCounts {
    /// Messages dropped for a consent reason.
    #[must_use]
    pub fn dropped_by_consent(&self) -> u64 {
        [
            "consent_not_granted",
            "consent_denied",
            "identity_not_allowed",
        ]
        .iter()
        .map(|r| self.dropped.get(r).copied().unwrap_or(0))
        .sum()
    }

    /// Every counter of `self` less the same counter of `base` (counters only grow).
    fn since(&self, base: &Self) -> Self {
        fn diff<K: Ord + Clone>(
            now: &BTreeMap<K, u64>,
            base: &BTreeMap<K, u64>,
        ) -> BTreeMap<K, u64> {
            now.iter()
                .filter_map(|(k, v)| {
                    let d = v - base.get(k).copied().unwrap_or(0);
                    (d > 0).then_some((k.clone(), d))
                })
                .collect()
        }
        Self {
            received: self.received - base.received,
            accepted: self.accepted - base.accepted,
            rejected: diff(&self.rejected, &base.rejected),
            dropped: diff(&self.dropped, &base.dropped),
            bots: self.bots - base.bots,
            pii_removals: diff(&self.pii_removals, &base.pii_removals),
            rate_limited: self.rate_limited - base.rate_limited,
            schema_planned: self.schema_planned - base.schema_planned,
            schema_unplanned: self.schema_unplanned - base.schema_unplanned,
            schema_violations: diff(&self.schema_violations, &base.schema_violations),
            registry_pii: diff(&self.registry_pii, &base.registry_pii),
        }
    }

    fn is_zero(&self) -> bool {
        *self == Self::default()
    }

    /// The `analytics.ingest_counters` rows of these counts (zero counters are left out).
    #[must_use]
    pub fn counter_rows(&self, minute: u32, pod: &str, property_id: u16) -> Vec<IngestCounterRow> {
        let mut rows = Vec::new();
        let mut push = |counter: &str, reason: &str, value: u64| {
            if value > 0 {
                rows.push(IngestCounterRow {
                    minute,
                    pod: pod.to_owned(),
                    property_id,
                    counter: counter.to_owned(),
                    reason: reason.to_owned(),
                    value,
                });
            }
        };
        push("received", "", self.received);
        push("accepted", "", self.accepted);
        for (reason, n) in &self.rejected {
            push("rejected", reason, *n);
        }
        for (reason, n) in &self.dropped {
            push("dropped", reason, *n);
        }
        push("bot", "", self.bots);
        for (kind, n) in &self.pii_removals {
            push("pii_removed", kind, *n);
        }
        push("rate_limited", "", self.rate_limited);
        push("schema_planned", "", self.schema_planned);
        push("schema_unplanned", "", self.schema_unplanned);
        for (rule, n) in &self.schema_violations {
            push("schema_violation", rule, *n);
        }
        for (action, n) in &self.registry_pii {
            push(
                "registry_pii",
                &format!("{}.{}:{}", action.event, action.property, action.action),
                *n,
            );
        }
        rows
    }
}

fn merge<K: Ord>(into: &mut BTreeMap<K, u64>, from: impl IntoIterator<Item = (K, u64)>) {
    for (k, v) in from {
        *into.entry(k).or_insert(0) += v;
    }
}

#[derive(Default)]
struct Inner {
    totals: BTreeMap<u16, PropertyCounts>,
    reported: BTreeMap<u16, PropertyCounts>,
}

/// The registry of per-property counters.
#[derive(Default)]
pub struct PropertyStats {
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for PropertyStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PropertyStats").finish_non_exhaustive()
    }
}

impl PropertyStats {
    fn with<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        f(&mut self.inner.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Counts what the pipeline made of one request. Call it before the rows are moved out.
    pub fn record_outcome(&self, property_id: u16, outcome: &Outcome) {
        self.with(|inner| {
            let c = inner.totals.entry(property_id).or_default();
            c.received += outcome.received as u64;
            c.accepted += outcome.accepted() as u64;
            merge(&mut c.rejected, outcome.rejection_counts());
            merge(
                &mut c.dropped,
                outcome.dropped.iter().map(|(r, n)| (r.as_str(), *n)),
            );
            c.bots += outcome.events.iter().filter(|e| e.is_bot != 0).count() as u64;
            merge(
                &mut c.pii_removals,
                outcome.pii_redactions.iter().map(|(k, n)| (*k, *n)),
            );
            c.schema_planned += outcome.schema.planned;
            c.schema_unplanned += outcome.schema.unplanned;
            merge(
                &mut c.schema_violations,
                outcome.schema.violations.iter().map(|(k, n)| (*k, *n)),
            );
            merge(
                &mut c.registry_pii,
                outcome.schema.pii.iter().map(|(k, n)| (k.clone(), *n)),
            );
        });
    }

    /// Counts a request answered 429.
    pub fn record_rate_limited(&self, property_id: u16) {
        self.with(|inner| inner.totals.entry(property_id).or_default().rate_limited += 1);
    }

    /// The counters since the start, per property id.
    #[must_use]
    pub fn totals(&self) -> BTreeMap<u16, PropertyCounts> {
        self.with(|inner| inner.totals.clone())
    }

    /// What changed since the previous call, per property id; properties without a change are
    /// left out.
    #[must_use]
    pub fn take_report(&self) -> BTreeMap<u16, PropertyCounts> {
        self.with(|inner| {
            let mut out = BTreeMap::new();
            for (id, now) in &inner.totals {
                let delta = match inner.reported.get(id) {
                    Some(base) => now.since(base),
                    None => now.clone(),
                };
                if !delta.is_zero() {
                    out.insert(*id, delta);
                }
            }
            inner.reported = inner.totals.clone();
            out
        })
    }

    /// Emits one `tracing` info event per property that changed since the last report; `slug`
    /// names a property id.
    pub fn emit(&self, slug: impl Fn(u16) -> String) {
        Self::emit_report(&self.take_report(), slug);
    }

    /// Logs a report already taken with [`PropertyStats::take_report`], so one delta can go to the
    /// log and to the store (a second `take_report` would consume what the first left).
    pub fn emit_report(report: &BTreeMap<u16, PropertyCounts>, slug: impl Fn(u16) -> String) {
        for (id, c) in report {
            let (id, c) = (*id, c);
            tracing::info!(
                target: "wrapt_collect::counters",
                property_id = id,
                property = %slug(id),
                received = c.received,
                accepted = c.accepted,
                rejected = c.rejected.values().sum::<u64>(),
                rejected_by_reason = ?c.rejected,
                dropped_by_consent = c.dropped_by_consent(),
                dropped_by_reason = ?c.dropped,
                bots = c.bots,
                pii_removals = ?c.pii_removals,
                schema_planned = c.schema_planned,
                schema_unplanned = c.schema_unplanned,
                schema_violations = ?c.schema_violations,
                registry_pii = ?c.registry_pii,
                rate_limited = c.rate_limited,
                "edge counters for the last minute"
            );
        }
    }
}

/// The most unwritten minutes a [`Flusher`] holds while its sink fails (two hours); older ones
/// are dropped and counted in the log.
pub const MAX_PENDING: usize = 120;

/// Writes the change of the counters to a [`CounterSink`], one set of rows per flush. A set that
/// the sink refused is kept, with the same id, and sent again at the next flush, so an outage of
/// the store delays the counters and does not lose them (up to [`MAX_PENDING`] sets).
pub struct Flusher {
    sink: Arc<dyn CounterSink>,
    pod: String,
    clock: Clock,
    pending: Vec<(Uuid, Vec<IngestCounterRow>)>,
}

impl std::fmt::Debug for Flusher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Flusher")
            .field("pod", &self.pod)
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl Flusher {
    /// A flusher that stamps its rows with `pod` and the minute of `clock`.
    #[must_use]
    pub fn new(sink: Arc<dyn CounterSink>, pod: impl Into<String>, clock: Clock) -> Self {
        Self {
            sink,
            pod: pod.into(),
            clock,
            pending: Vec::new(),
        }
    }

    /// Takes what changed in `stats` since the previous flush and writes it, with anything that
    /// failed before. Returns the number of sets still waiting.
    pub async fn flush(&mut self, stats: &PropertyStats) -> usize {
        self.flush_report(&stats.take_report()).await
    }

    /// [`Flusher::flush`] for a report the caller already took.
    pub async fn flush_report(&mut self, report: &BTreeMap<u16, PropertyCounts>) -> usize {
        let minute = floor_minute(self.clock.now()).as_second();
        let minute = u32::try_from(minute).unwrap_or(0);
        let mut rows = Vec::new();
        for (id, counts) in report {
            let (id, counts) = (*id, counts);
            rows.extend(counts.counter_rows(minute, &self.pod, id));
        }
        if !rows.is_empty() {
            self.pending.push((Uuid::now_v7(), rows));
        }
        if self.pending.len() > MAX_PENDING {
            let dropped = self.pending.len() - MAX_PENDING;
            self.pending.drain(..dropped);
            tracing::warn!(
                target: "wrapt_collect::counters",
                dropped,
                "the counter store was unavailable for too long; the oldest counter rows are dropped"
            );
        }
        let mut kept = Vec::new();
        for (id, rows) in std::mem::take(&mut self.pending) {
            // After one failure the rest wait too: the store is likely down.
            if !kept.is_empty() {
                kept.push((id, rows));
                continue;
            }
            if let Err(error) = self.sink.insert_counters(id, &rows).await {
                tracing::warn!(
                    target: "wrapt_collect::counters",
                    %error,
                    "the counter rows could not be written; they are retried at the next flush"
                );
                kept.push((id, rows));
            }
        }
        self.pending = kept;
        self.pending.len()
    }
}

/// Emits [`PropertyStats::emit`] and flushes `flusher` every [`REPORT_INTERVAL`] until `cancel`,
/// then once more.
pub async fn run_reporter(
    stats: &PropertyStats,
    snapshot: SnapshotHandle,
    cancel: CancellationToken,
    mut flusher: Option<Flusher>,
) {
    let slug = |id: u16| {
        snapshot
            .current()
            .and_then(|s| {
                s.properties
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| p.slug.clone())
            })
            .unwrap_or_else(|| id.to_string())
    };
    let mut tick = tokio::time::interval(REPORT_INTERVAL);
    tick.tick().await;
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            _ = tick.tick() => {
                // One delta for both destinations: the store and the log each reading the
                // report would split it, and what the log took the store would never see.
                let report = stats.take_report();
                if let Some(flusher) = flusher.as_mut() {
                    flusher.flush_report(&report).await;
                }
                PropertyStats::emit_report(&report, slug);
            }
        }
    }
    let report = stats.take_report();
    if let Some(flusher) = flusher.as_mut() {
        flusher.flush_report(&report).await;
    }
    PropertyStats::emit_report(&report, slug);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sinks::SinkError;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct Fake {
        down: AtomicBool,
        seen: Mutex<Vec<(Uuid, Vec<IngestCounterRow>)>>,
    }

    #[async_trait]
    impl CounterSink for Fake {
        async fn insert_counters(
            &self,
            id: Uuid,
            rows: &[IngestCounterRow],
        ) -> Result<(), SinkError> {
            if self.down.load(Ordering::SeqCst) {
                return Err(SinkError::Unavailable("down".into()));
            }
            self.seen.lock().unwrap().push((id, rows.to_vec()));
            Ok(())
        }
    }

    fn counts() -> PropertyCounts {
        PropertyCounts {
            received: 5,
            accepted: 4,
            rejected: [("missing_event", 1)].into(),
            dropped: [("consent_not_granted", 1)].into(),
            bots: 0,
            pii_removals: [("email", 2)].into(),
            schema_violations: [("type_mismatch:plan", 1)].into(),
            ..PropertyCounts::default()
        }
    }

    fn row(rows: &[IngestCounterRow], counter: &str, reason: &str) -> u64 {
        rows.iter()
            .filter(|r| r.counter == counter && r.reason == reason)
            .map(|r| r.value)
            .sum()
    }

    #[test]
    fn counts_become_one_row_per_counter_and_reason_and_zeros_are_left_out() {
        let rows = counts().counter_rows(1_790_000_000, "collect-0-x", 7);
        assert_eq!(row(&rows, "received", ""), 5);
        assert_eq!(row(&rows, "accepted", ""), 4);
        assert_eq!(row(&rows, "rejected", "missing_event"), 1);
        assert_eq!(row(&rows, "dropped", "consent_not_granted"), 1);
        assert_eq!(row(&rows, "pii_removed", "email"), 2);
        assert_eq!(row(&rows, "schema_violation", "type_mismatch:plan"), 1);
        assert!(rows.iter().all(|r| r.value > 0 && r.property_id == 7));
        assert!(
            rows.iter()
                .all(|r| r.pod == "collect-0-x" && r.minute == 1_790_000_000)
        );
        assert_eq!(rows.len(), 6);
    }

    #[tokio::test]
    async fn a_flush_writes_the_change_since_the_previous_flush_only() {
        let sink = Arc::new(Fake::default());
        let mut flusher = Flusher::new(sink.clone(), "pod", Clock::system());
        let stats = PropertyStats::default();
        stats.record_rate_limited(7);
        assert_eq!(flusher.flush(&stats).await, 0);
        assert_eq!(flusher.flush(&stats).await, 0);
        stats.record_rate_limited(7);
        stats.record_rate_limited(8);
        flusher.flush(&stats).await;
        let seen = sink.seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "an unchanged minute writes nothing");
        assert_eq!(seen[0].1.len(), 1);
        assert_eq!(seen[1].1.len(), 2);
        assert!(
            seen[1]
                .1
                .iter()
                .all(|r| r.counter == "rate_limited" && r.value == 1)
        );
    }

    #[tokio::test]
    async fn rows_the_store_refused_are_sent_again_with_the_same_id() {
        let sink = Arc::new(Fake::default());
        let mut flusher = Flusher::new(sink.clone(), "pod", Clock::system());
        let stats = PropertyStats::default();
        sink.down.store(true, Ordering::SeqCst);
        stats.record_rate_limited(7);
        assert_eq!(flusher.flush(&stats).await, 1);
        stats.record_rate_limited(7);
        assert_eq!(
            flusher.flush(&stats).await,
            2,
            "the new set waits behind the old one"
        );
        sink.down.store(false, Ordering::SeqCst);
        assert_eq!(flusher.flush(&stats).await, 0);
        let seen = sink.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen.iter().map(|(_, r)| r.len()).sum::<usize>(), 2);
        assert_ne!(seen[0].0, seen[1].0);
    }

    #[tokio::test]
    async fn an_outage_longer_than_two_hours_drops_the_oldest_rows() {
        let sink = Arc::new(Fake::default());
        sink.down.store(true, Ordering::SeqCst);
        let mut flusher = Flusher::new(sink, "pod", Clock::system());
        let stats = PropertyStats::default();
        let mut waiting = 0;
        for _ in 0..MAX_PENDING + 5 {
            stats.record_rate_limited(7);
            waiting = flusher.flush(&stats).await;
        }
        assert_eq!(waiting, MAX_PENDING);
    }

    /// A sink that holds its insert until released, so a count can arrive while it is awaited.
    struct Gate {
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
        seen: Mutex<Vec<IngestCounterRow>>,
    }

    #[async_trait]
    impl CounterSink for Gate {
        async fn insert_counters(
            &self,
            _id: Uuid,
            rows: &[IngestCounterRow],
        ) -> Result<(), SinkError> {
            self.started.notify_one();
            self.release.notified().await;
            self.seen.lock().unwrap().extend_from_slice(rows);
            Ok(())
        }
    }

    /// Review finding 5: logging used to take the same report cursor as the insert, so a count
    /// that arrived while the insert was awaited was consumed by the log line and never written.
    #[tokio::test(start_paused = true)]
    async fn a_count_that_arrives_during_the_insert_is_written_at_the_next_flush() {
        let gate = Arc::new(Gate {
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            seen: Mutex::new(Vec::new()),
        });
        let stats = Arc::new(PropertyStats::default());
        stats.record_rate_limited(7);
        let cancel = CancellationToken::new();
        let task = tokio::spawn({
            let (stats, cancel, sink) = (stats.clone(), cancel.clone(), gate.clone());
            async move {
                let flusher = Flusher::new(sink, "pod", Clock::system());
                run_reporter(&stats, SnapshotHandle::default(), cancel, Some(flusher)).await;
            }
        });
        tokio::time::advance(REPORT_INTERVAL + Duration::from_millis(1)).await;
        gate.started.notified().await;
        // Arrives while the insert is awaited.
        stats.record_rate_limited(7);
        gate.release.notify_one();
        // The final flush after cancel writes what the first one did not.
        cancel.cancel();
        let second = tokio::time::timeout(Duration::from_secs(5), gate.started.notified()).await;
        assert!(second.is_ok(), "the final flush found nothing to write");
        gate.release.notify_one();
        task.await.unwrap();
        let seen = gate.seen.lock().unwrap();
        let written: u64 = seen
            .iter()
            .filter(|r| r.counter == "rate_limited")
            .map(|r| r.value)
            .sum();
        assert_eq!(written, 2, "both counts reach the store: {seen:?}");
    }
}
