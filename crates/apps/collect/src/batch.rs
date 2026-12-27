//! Batching, sinks, acknowledgements and back-pressure (plan DT3 D4 to D6, ADR-0060).
//!
//! The HTTP routes hand the rows of a request to an [`Ingestor`]:
//!
//! - [`Ingestor::submit_server`] waits until the request's batch is durable (archived, or every
//!   ClickHouse insert succeeded) and answers [`ServerAck`];
//! - [`Ingestor::submit_browser`] answers at once ([`BrowserAdmission`]); the batch is retried
//!   for up to the retry window and then dropped and counted;
//! - [`Ingestor::pressure`] and [`Ingestor::check_rate`] drive the 429 answers and the per-key
//!   limiter.
//!
//! A batch seals after `max_age_ms`, at `max_rows` rows or at `max_bytes` bytes. Every row is
//! stamped with the batch's id when it seals. A sealed batch is written to ClickHouse (one
//! insert per table) and to the archive concurrently; a retry repeats only what is not yet done.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use tokio::sync::{Notify, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_analytics_ingest::archive::new_pod_id;
use wrapt_analytics_ingest::rows::{ConsentRecordRow, EventRow, ForwardContextRow, IdentifyPiiRow};

use crate::clock::{Clock, floor_minute};
use crate::config::BatchConfig;
use crate::limits::{KeyLimiters, LimiterClock, allowed_rate};
use crate::manifest::{ArchiveProgress, Archiver};
use crate::pipeline::Outcome;
use crate::sinks::{ArchiveStore, EventSink, Table};

/// `Retry-After` of a server request refused for back-pressure, in seconds.
pub const OVERLOAD_RETRY_AFTER_SECS: u32 = 5;

/// The rows a request produced, ready to be batched.
#[derive(Debug, Default, Clone)]
pub struct Rows {
    /// `analytics.events`.
    pub events: Vec<EventRow>,
    /// `analytics.consent_records`.
    pub consent_records: Vec<ConsentRecordRow>,
    /// `analytics.identify_pii_queue`.
    pub identify_rows: Vec<IdentifyPiiRow>,
    /// `analytics.forward_context`.
    pub forward_rows: Vec<ForwardContextRow>,
}

impl Rows {
    /// Moves the rows out of a pipeline outcome.
    #[must_use]
    pub fn from_outcome(outcome: &mut Outcome) -> Self {
        Self {
            events: std::mem::take(&mut outcome.events),
            consent_records: std::mem::take(&mut outcome.consent_records),
            identify_rows: std::mem::take(&mut outcome.identify_rows),
            forward_rows: std::mem::take(&mut outcome.forward_rows),
        }
    }

    /// The number of rows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
            + self.consent_records.len()
            + self.identify_rows.len()
            + self.forward_rows.len()
    }

    /// No rows at all?
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A cheap estimate of the in-memory and archive size: the string fields plus a fixed part.
    #[must_use]
    pub fn approx_bytes(&self) -> u64 {
        let events: usize = self
            .events
            .iter()
            .map(|e| {
                300 + [
                    &e.namespace,
                    &e.event,
                    &e.environment,
                    &e.anonymous_id,
                    &e.user_id,
                    &e.account_id,
                    &e.session_id,
                    &e.host,
                    &e.path,
                    &e.url_query,
                    &e.referrer,
                    &e.referrer_domain,
                    &e.referrer_class,
                    &e.utm_source,
                    &e.utm_medium,
                    &e.utm_campaign,
                    &e.utm_term,
                    &e.utm_content,
                    &e.click_id_type,
                    &e.click_id,
                    &e.region,
                    &e.city,
                    &e.browser,
                    &e.browser_version,
                    &e.os,
                    &e.device_type,
                    &e.locale,
                    &e.app_version,
                    &e.lib,
                    &e.lib_version,
                    &e.bot_reason,
                    &e.properties,
                ]
                .iter()
                .map(|s| s.len())
                .sum::<usize>()
            })
            .sum();
        let consent: usize = self
            .consent_records
            .iter()
            .map(|c| {
                150 + c.anonymous_id.len()
                    + c.region.len()
                    + c.mode.len()
                    + c.signals_before.len()
                    + c.signals_after.len()
                    + c.source.len()
                    + c.banner_version.len()
            })
            .sum();
        let identify: usize = self
            .identify_rows
            .iter()
            .map(|p| {
                100 + p.namespace.len() + p.user_id.len() + p.anonymous_id.len() + p.traits.len()
            })
            .sum();
        let forward: usize = self
            .forward_rows
            .iter()
            .map(|f| 60 + f.user_agent.len())
            .sum();
        (events + consent + identify + forward) as u64
    }

    fn append(&mut self, mut other: Rows) {
        self.events.append(&mut other.events);
        self.consent_records.append(&mut other.consent_records);
        self.identify_rows.append(&mut other.identify_rows);
        self.forward_rows.append(&mut other.forward_rows);
    }

    /// The oldest receive time per property among the event and consent rows.
    fn min_received(&self) -> BTreeMap<u16, Timestamp> {
        let mut out: BTreeMap<u16, i64> = BTreeMap::new();
        let times = self
            .events
            .iter()
            .map(|e| (e.property_id, e.received_at))
            .chain(
                self.consent_records
                    .iter()
                    .map(|c| (c.property_id, c.timestamp)),
            );
        for (property, ms) in times {
            out.entry(property)
                .and_modify(|m| *m = (*m).min(ms))
                .or_insert(ms);
        }
        out.into_iter()
            .filter_map(|(p, ms)| Timestamp::from_millisecond(ms).ok().map(|t| (p, t)))
            .collect()
    }
}

/// A sealed batch: every row carries `id` as its `batch_id`.
#[derive(Debug)]
pub struct SealedBatch {
    /// The batch id.
    pub id: Uuid,
    /// When it sealed (the archive key uses its UTC hour).
    pub sealed_at: Timestamp,
    /// The rows.
    pub rows: Rows,
    /// The size estimate that was charged to the queue.
    pub bytes: u64,
}

impl SealedBatch {
    /// The tables that have rows, in insert order.
    #[must_use]
    pub fn tables(&self) -> Vec<Table> {
        let mut tables = Vec::new();
        if !self.rows.events.is_empty() {
            tables.push(Table::Events);
        }
        if !self.rows.consent_records.is_empty() {
            tables.push(Table::ConsentRecords);
        }
        if !self.rows.identify_rows.is_empty() {
            tables.push(Table::IdentifyPiiQueue);
        }
        if !self.rows.forward_rows.is_empty() {
            tables.push(Table::ForwardContext);
        }
        tables
    }
}

/// The answer to a server request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerAck {
    /// The rows are durable: archived, or every ClickHouse insert succeeded (HTTP 200).
    Durable,
    /// Neither sink took the batch (HTTP 503 with `Retry-After`).
    Unavailable,
    /// The queue is above 80 % (HTTP 429 with `Retry-After`).
    Overloaded {
        /// The `Retry-After` value, seconds.
        retry_after_secs: u32,
    },
}

/// The answer to a browser request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserAdmission {
    /// Queued (HTTP 202).
    Accepted,
    /// The queue is full; the rows were dropped and counted (still HTTP 202: a beacon cannot
    /// retry).
    Dropped,
}

/// How full the queue is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PressureLevel {
    /// Below 50 %: nothing is limited.
    Normal,
    /// 50 % and above: the per-key limiter is active.
    Limiting,
    /// 80 % and above: server requests are refused with 429.
    RefuseServer,
    /// 100 %: browser rows are dropped too.
    Full,
}

/// A reading of the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pressure {
    /// Bytes in open, sealed and retrying batches.
    pub queued_bytes: u64,
    /// The bound (`queue_bytes`).
    pub capacity_bytes: u64,
}

impl Pressure {
    /// The level the reading falls in.
    #[must_use]
    pub fn level(&self) -> PressureLevel {
        let used = u128::from(self.queued_bytes) * 100;
        let cap = u128::from(self.capacity_bytes);
        if used >= cap * 100 {
            PressureLevel::Full
        } else if used >= cap * 80 {
            PressureLevel::RefuseServer
        } else if used >= cap * 50 {
            PressureLevel::Limiting
        } else {
            PressureLevel::Normal
        }
    }
}

/// Counters of the edge's batching (plan DT3 D17). Cheap atomics; read with
/// [`Ingestor::counters`].
#[derive(Debug, Default)]
struct Counters {
    batches_sealed: AtomicU64,
    clickhouse_batches_ok: AtomicU64,
    clickhouse_failures: AtomicU64,
    archive_batches_ok: AtomicU64,
    archive_failures: AtomicU64,
    batches_dropped: AtomicU64,
    rows_dropped: AtomicU64,
    browser_rows_overflowed: AtomicU64,
    server_requests_overloaded: AtomicU64,
    requests_rate_limited: AtomicU64,
    rows_accepted: AtomicU64,
}

/// A copy of the counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CounterValues {
    /// Batches sealed.
    pub batches_sealed: u64,
    /// Batches whose ClickHouse inserts all succeeded.
    pub clickhouse_batches_ok: u64,
    /// Failed ClickHouse attempts.
    pub clickhouse_failures: u64,
    /// Batches archived.
    pub archive_batches_ok: u64,
    /// Failed archive attempts.
    pub archive_failures: u64,
    /// Batches given up on (not durable after the retry window, or on shutdown).
    pub batches_dropped: u64,
    /// Rows in those batches.
    pub rows_dropped: u64,
    /// Browser rows refused at a full queue.
    pub browser_rows_overflowed: u64,
    /// Server requests answered 429.
    pub server_requests_overloaded: u64,
    /// Requests refused by the per-key limiter.
    pub requests_rate_limited: u64,
    /// Rows queued.
    pub rows_accepted: u64,
}

struct OpenBatch {
    id: Uuid,
    rows: Rows,
    bytes: u64,
    waiters: Vec<oneshot::Sender<ServerAck>>,
    has_browser: bool,
}

#[derive(Default)]
struct State {
    open: Option<OpenBatch>,
    /// Oldest receive time per property of every sealed batch that is not finished.
    sealed: HashMap<Uuid, BTreeMap<u16, Timestamp>>,
    shutting_down: bool,
}

struct Shared {
    cfg: BatchConfig,
    clock: Clock,
    sink: Arc<dyn EventSink>,
    archiver: Arc<Archiver>,
    state: Mutex<State>,
    queued: AtomicU64,
    inflight: AtomicUsize,
    idle: Notify,
    abort: AtomicBool,
    /// Set by [`Ingestor::quiesce`]: the edge acknowledged quiescence, so nothing more is written
    /// to the archive (no minute manifest, no final manifest, no closed marker) until
    /// [`Ingestor::resume`].
    quiescent: AtomicBool,
    counters: Counters,
    limiters: KeyLimiters,
    stats: crate::counters::PropertyStats,
}

/// The edge's batcher and sinks.
pub struct Ingestor {
    shared: Arc<Shared>,
    /// The manifest loop's cancellation and task; replaced when [`Ingestor::resume`] restarts it.
    manifest: Mutex<ManifestLoop>,
}

struct ManifestLoop {
    cancel: CancellationToken,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl std::fmt::Debug for Ingestor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ingestor")
            .field("pod", &self.shared.archiver.pod())
            .finish_non_exhaustive()
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Ingestor {
    /// Starts the batcher and the manifest loop. Must run inside a tokio runtime. The pod name
    /// gets a random incarnation id appended ([`new_pod_id`]).
    #[must_use]
    pub fn start(
        cfg: BatchConfig,
        pod_name: &str,
        clock: Clock,
        sink: Arc<dyn EventSink>,
        store: Arc<dyn ArchiveStore>,
    ) -> Self {
        Self::start_with_limiter_clock(cfg, pod_name, clock, sink, store, LimiterClock::real())
    }

    /// As [`Ingestor::start`], with the per-key limiters on `limiter_clock` (tests hold it still).
    #[must_use]
    pub fn start_with_limiter_clock(
        cfg: BatchConfig,
        pod_name: &str,
        clock: Clock,
        sink: Arc<dyn EventSink>,
        store: Arc<dyn ArchiveStore>,
        limiter_clock: LimiterClock,
    ) -> Self {
        let timeout = Duration::from_secs(cfg.sink_timeout_secs);
        let archiver = Arc::new(Archiver::new(store, new_pod_id(pod_name), clock, timeout));
        let shared = Arc::new(Shared {
            cfg,
            clock,
            sink,
            archiver,
            state: Mutex::new(State::default()),
            queued: AtomicU64::new(0),
            inflight: AtomicUsize::new(0),
            idle: Notify::new(),
            abort: AtomicBool::new(false),
            quiescent: AtomicBool::new(false),
            counters: Counters::default(),
            limiters: KeyLimiters::with_clock(limiter_clock),
            stats: crate::counters::PropertyStats::default(),
        });
        let cancel = CancellationToken::new();
        let task = tokio::spawn(manifest_loop(Arc::clone(&shared), cancel.clone()));
        Self {
            shared,
            manifest: Mutex::new(ManifestLoop {
                cancel,
                task: Some(task),
            }),
        }
    }

    /// The pod incarnation id the archive uses.
    #[must_use]
    pub fn pod(&self) -> &str {
        self.shared.archiver.pod()
    }

    /// The queue's fill.
    #[must_use]
    pub fn pressure(&self) -> Pressure {
        Pressure {
            queued_bytes: self.shared.queued.load(Ordering::Acquire),
            capacity_bytes: self.shared.cfg.queue_bytes,
        }
    }

    /// The per-property counters of the routes (D17).
    #[must_use]
    pub fn stats(&self) -> &crate::counters::PropertyStats {
        &self.shared.stats
    }

    /// The counters.
    #[must_use]
    pub fn counters(&self) -> CounterValues {
        let c = &self.shared.counters;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        CounterValues {
            batches_sealed: get(&c.batches_sealed),
            clickhouse_batches_ok: get(&c.clickhouse_batches_ok),
            clickhouse_failures: get(&c.clickhouse_failures),
            archive_batches_ok: get(&c.archive_batches_ok),
            archive_failures: get(&c.archive_failures),
            batches_dropped: get(&c.batches_dropped),
            rows_dropped: get(&c.rows_dropped),
            browser_rows_overflowed: get(&c.browser_rows_overflowed),
            server_requests_overloaded: get(&c.server_requests_overloaded),
            requests_rate_limited: get(&c.requests_rate_limited),
            rows_accepted: get(&c.rows_accepted),
        }
    }

    /// The per-key limiter: true when the request may proceed. Always true below 50 % queue
    /// fill; above it `key` may send `max(2,000/s, 3 x peak)` events per second, where
    /// `peak_events_per_second` is the property's trailing peak from the snapshot.
    #[must_use]
    pub fn check_rate(&self, key: &str, peak_events_per_second: f64, events: u32) -> bool {
        if self.pressure().level() < PressureLevel::Limiting {
            return true;
        }
        let allowed = self
            .shared
            .limiters
            .check(key, allowed_rate(peak_events_per_second), events);
        if !allowed {
            self.shared
                .counters
                .requests_rate_limited
                .fetch_add(1, Ordering::Relaxed);
        }
        allowed
    }

    /// Queues a server request's rows and waits until their batch is durable.
    pub async fn submit_server(&self, rows: Rows) -> ServerAck {
        if rows.is_empty() {
            return ServerAck::Durable;
        }
        let size = rows.approx_bytes();
        let queued = self.shared.queued.load(Ordering::Acquire);
        let pressure = Pressure {
            queued_bytes: queued,
            capacity_bytes: self.shared.cfg.queue_bytes,
        };
        if pressure.level() >= PressureLevel::RefuseServer
            || queued.saturating_add(size) > self.shared.cfg.queue_bytes
        {
            self.shared
                .counters
                .server_requests_overloaded
                .fetch_add(1, Ordering::Relaxed);
            return ServerAck::Overloaded {
                retry_after_secs: OVERLOAD_RETRY_AFTER_SECS,
            };
        }
        let (tx, rx) = oneshot::channel();
        if !Shared::enqueue(&self.shared, rows, size, Some(tx), false) {
            return ServerAck::Unavailable;
        }
        rx.await.unwrap_or(ServerAck::Unavailable)
    }

    /// Queues a browser request's rows. They are dropped (and counted) when the queue is full.
    #[must_use]
    pub fn submit_browser(&self, rows: Rows) -> BrowserAdmission {
        if rows.is_empty() {
            return BrowserAdmission::Accepted;
        }
        let size = rows.approx_bytes();
        let count = rows.len() as u64;
        let queued = self.shared.queued.load(Ordering::Acquire);
        if queued.saturating_add(size) > self.shared.cfg.queue_bytes
            || !Shared::enqueue(&self.shared, rows, size, None, true)
        {
            self.shared
                .counters
                .browser_rows_overflowed
                .fetch_add(count, Ordering::Relaxed);
            tracing::warn!(rows = count, "browser rows dropped: the queue is full");
            return BrowserAdmission::Dropped;
        }
        BrowserAdmission::Accepted
    }

    /// Stops accepting new rows, seals the open batch and waits (up to the shutdown grace period)
    /// for the batches in flight to reach ClickHouse and the archive. True when nothing is
    /// outstanding any more. The purge quiescence protocol (PL7): the edge calls it when the
    /// snapshot says `accepting: false` and reports `quiesced` afterwards. Idempotent; the manifest
    /// loop keeps running, so a later [`Ingestor::resume`] needs no restart.
    pub async fn quiesce(&self) -> bool {
        let sealed = {
            let mut state = lock(&self.shared.state);
            state.shutting_down = true;
            Shared::take_open(&self.shared, &mut state)
        };
        if let Some(job) = sealed {
            Shared::spawn_delivery(&self.shared, job);
        }
        let deadline = Instant::now() + Duration::from_secs(self.shared.cfg.shutdown_grace_secs);
        let drained = loop {
            let notified = self.shared.idle.notified();
            if self.shared.inflight.load(Ordering::Acquire) == 0 {
                break true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                tracing::warn!("quiesce grace expired with batches still in flight");
                break false;
            }
        };
        // The minute manifests are archive writes too: stop the loop and wait for a write it has
        // in flight, so nothing reaches the buckets after this returns.
        self.shared.quiescent.store(true, Ordering::Release);
        self.stop_manifests().await;
        drained
    }

    /// Cancels the manifest loop and waits for it to end.
    async fn stop_manifests(&self) {
        let task = {
            let mut manifest = self.manifest.lock().unwrap_or_else(PoisonError::into_inner);
            manifest.cancel.cancel();
            manifest.task.take()
        };
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    /// Accepts rows again after [`Ingestor::quiesce`] (the plugin was enabled again) and restarts
    /// the manifest loop.
    pub fn resume(&self) {
        lock(&self.shared.state).shutting_down = false;
        self.shared.quiescent.store(false, Ordering::Release);
        let mut manifest = self.manifest.lock().unwrap_or_else(PoisonError::into_inner);
        if manifest.task.is_none() {
            let cancel = CancellationToken::new();
            manifest.task = Some(tokio::spawn(manifest_loop(
                Arc::clone(&self.shared),
                cancel.clone(),
            )));
            manifest.cancel = cancel;
        }
    }

    /// Graceful shutdown: refuses new rows, seals the open batch, waits (up to the grace
    /// period) for batches in flight, then writes the final manifest and, only when every delivery finished, the `closed` marker (a pod
    /// that is not closed is repaired by the reconciler from a listing).
    pub async fn shutdown(&self) {
        let sealed = {
            let mut state = lock(&self.shared.state);
            state.shutting_down = true;
            Shared::take_open(&self.shared, &mut state)
        };
        if let Some(job) = sealed {
            Shared::spawn_delivery(&self.shared, job);
        }
        let deadline = Instant::now() + Duration::from_secs(self.shared.cfg.shutdown_grace_secs);
        let mut quiesced = true;
        loop {
            let notified = self.shared.idle.notified();
            if self.shared.inflight.load(Ordering::Acquire) == 0 {
                break;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                tracing::warn!("shutdown grace expired with batches still in flight");
                quiesced = false;
                break;
            }
        }
        self.shared.abort.store(true, Ordering::Release);
        self.stop_manifests().await;
        // A quiesced edge acknowledged that it writes nothing more: a purge may have emptied
        // the buckets, and a marker now would be an object that survives it.
        if self.shared.quiescent.load(Ordering::Acquire) {
            return;
        }
        let pending = self.shared.pending_since();
        if let Err(error) = self.shared.archiver.close(pending, quiesced).await {
            tracing::warn!(%error, "the final manifest or the closed marker was not written");
        }
    }
}

/// A sealed batch on its way to the delivery task.
struct Job {
    batch: SealedBatch,
    waiters: Vec<oneshot::Sender<ServerAck>>,
    has_browser: bool,
}

impl Shared {
    /// Adds rows to the open batch; false after shutdown began.
    fn enqueue(
        this: &Arc<Self>,
        rows: Rows,
        size: u64,
        waiter: Option<oneshot::Sender<ServerAck>>,
        browser: bool,
    ) -> bool {
        let count = rows.len() as u64;
        let (job, opened) = {
            let mut state = lock(&this.state);
            if state.shutting_down {
                return false;
            }
            let opened = if state.open.is_none() {
                let id = Uuid::now_v7();
                state.open = Some(OpenBatch {
                    id,
                    rows: Rows::default(),
                    bytes: 0,
                    waiters: Vec::new(),
                    has_browser: false,
                });
                Some(id)
            } else {
                None
            };
            this.queued.fetch_add(size, Ordering::AcqRel);
            let Some(open) = state.open.as_mut() else {
                return false;
            };
            open.rows.append(rows);
            open.bytes += size;
            open.has_browser |= browser;
            if let Some(waiter) = waiter {
                open.waiters.push(waiter);
            }
            let full = open.rows.len() >= this.cfg.max_rows || open.bytes >= this.cfg.max_bytes;
            let job = if full {
                Self::take_open(this, &mut state)
            } else {
                None
            };
            (job, opened)
        };
        this.counters
            .rows_accepted
            .fetch_add(count, Ordering::Relaxed);
        if let Some(id) = opened {
            let this = Arc::clone(this);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(this.cfg.max_age_ms)).await;
                let job = {
                    let mut state = lock(&this.state);
                    if state.open.as_ref().is_some_and(|o| o.id == id) {
                        Self::take_open(&this, &mut state)
                    } else {
                        None
                    }
                };
                if let Some(job) = job {
                    Self::spawn_delivery(&this, job);
                }
            });
        }
        if let Some(job) = job {
            Self::spawn_delivery(this, job);
        }
        true
    }

    /// Seals the open batch (stamping `batch_id`) and registers it as pending.
    fn take_open(this: &Arc<Self>, state: &mut State) -> Option<Job> {
        let open = state.open.take()?;
        let OpenBatch {
            id,
            mut rows,
            bytes,
            waiters,
            has_browser,
        } = open;
        for e in &mut rows.events {
            e.batch_id = id;
        }
        for c in &mut rows.consent_records {
            c.batch_id = id;
        }
        for p in &mut rows.identify_rows {
            p.batch_id = id;
        }
        state.sealed.insert(id, rows.min_received());
        this.counters.batches_sealed.fetch_add(1, Ordering::Relaxed);
        // The in-flight count covers the batch from here, so a shutdown that follows waits for it.
        this.inflight.fetch_add(1, Ordering::AcqRel);
        Some(Job {
            batch: SealedBatch {
                id,
                sealed_at: this.clock.now(),
                rows,
                bytes,
            },
            waiters,
            has_browser,
        })
    }

    fn spawn_delivery(this: &Arc<Self>, job: Job) {
        let this = Arc::clone(this);
        tokio::spawn(async move {
            let id = job.batch.id;
            let bytes = job.batch.bytes;
            this.deliver(job).await;
            this.queued.fetch_sub(bytes, Ordering::AcqRel);
            lock(&this.state).sealed.remove(&id);
            this.inflight.fetch_sub(1, Ordering::AcqRel);
            this.idle.notify_waiters();
        });
    }

    /// The oldest receive time per property among open and unfinished sealed batches.
    fn pending_since(&self) -> BTreeMap<u16, Timestamp> {
        let state = lock(&self.state);
        let mut out: BTreeMap<u16, Timestamp> = BTreeMap::new();
        let open = state.open.as_ref().map(|o| o.rows.min_received());
        for map in state.sealed.values().cloned().chain(open) {
            for (property, at) in map {
                out.entry(property)
                    .and_modify(|m| *m = (*m).min(at))
                    .or_insert(at);
            }
        }
        out
    }

    async fn deliver(&self, job: Job) {
        let Job {
            batch,
            waiters,
            has_browser,
        } = job;
        let tables = batch.tables();
        let sink_timeout = Duration::from_secs(self.cfg.sink_timeout_secs);
        let deadline = Instant::now() + Duration::from_secs(self.cfg.retry_window_secs);
        let mut ch_done: HashSet<Table> = HashSet::new();
        let mut progress = ArchiveProgress::default();
        let mut archived = false;
        let mut waiters = Some(waiters);
        let mut ch_complete_counted = false;
        let mut delay = Duration::from_millis(self.cfg.retry_initial_ms);
        loop {
            let ch = async {
                for table in &tables {
                    if ch_done.contains(table) {
                        continue;
                    }
                    let result =
                        tokio::time::timeout(sink_timeout, self.sink.insert(*table, &batch)).await;
                    match result {
                        Ok(Ok(())) => {
                            ch_done.insert(*table);
                        }
                        Ok(Err(error)) => {
                            tracing::warn!(%error, table = table.name(), "ClickHouse insert failed");
                            return false;
                        }
                        Err(_) => {
                            tracing::warn!(table = table.name(), "ClickHouse insert timed out");
                            return false;
                        }
                    }
                }
                true
            };
            let archive = async {
                if archived {
                    return true;
                }
                match self.archiver.archive(&batch, &mut progress).await {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!(%error, "archive write failed");
                        false
                    }
                }
            };
            let (ch_ok, archive_ok) = tokio::join!(ch, archive);
            if !ch_ok {
                self.counters
                    .clickhouse_failures
                    .fetch_add(1, Ordering::Relaxed);
            }
            if ch_ok && !ch_complete_counted {
                ch_complete_counted = true;
                self.counters
                    .clickhouse_batches_ok
                    .fetch_add(1, Ordering::Relaxed);
            }
            if archive_ok && !archived {
                archived = true;
                self.counters
                    .archive_batches_ok
                    .fetch_add(1, Ordering::Relaxed);
            } else if !archive_ok {
                self.counters
                    .archive_failures
                    .fetch_add(1, Ordering::Relaxed);
            }
            let durable = archived || ch_ok;
            if let Some(waiters) = waiters.take() {
                let ack = if durable {
                    ServerAck::Durable
                } else {
                    ServerAck::Unavailable
                };
                for waiter in waiters {
                    let _ = waiter.send(ack);
                }
            }
            if archived {
                // Anything missing from ClickHouse is repaired from the archive.
                return;
            }
            // Not archived. Keep retrying the archive write (a batch that is already in
            // ClickHouse still needs its archive object for the reconciler's books), and the
            // inserts, until the window closes; a server-only batch where nothing landed was
            // refused with a 503 and its sender resends.
            let progressed = !ch_done.is_empty() || progress.pii_done;
            let give_up = Instant::now() + delay >= deadline
                || self.abort.load(Ordering::Acquire)
                || (!has_browser && !progressed);
            if give_up {
                if !ch_ok {
                    self.counters
                        .batches_dropped
                        .fetch_add(1, Ordering::Relaxed);
                    self.counters
                        .rows_dropped
                        .fetch_add(batch.rows.len() as u64, Ordering::Relaxed);
                    tracing::warn!(batch_id = %batch.id, rows = batch.rows.len(), "batch dropped: not durable");
                } else {
                    tracing::warn!(batch_id = %batch.id, "batch not archived; the rows are in ClickHouse");
                }
                return;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_millis(self.cfg.retry_max_ms));
        }
    }
}

async fn manifest_loop(shared: Arc<Shared>, cancel: CancellationToken) {
    // Register early so a pod that never archives is still known; a failure is retried by the
    // first manifest and by the first archive write.
    if let Err(error) = shared.archiver.ensure_registered().await {
        tracing::warn!(%error, "the registration manifest was not written");
    }
    loop {
        let now = shared.clock.now();
        let next = floor_minute(now).as_millisecond() + 60_000;
        let wait = u64::try_from(next - now.as_millisecond()).unwrap_or(0);
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(Duration::from_millis(wait)) => {}
        }
        // The minute that just ended.
        let minute =
            Timestamp::from_millisecond(floor_minute(shared.clock.now()).as_millisecond() - 60_000)
                .unwrap_or(now);
        let pending = shared.pending_since();
        if let Err(error) = shared.archiver.write_manifest(minute, pending).await {
            tracing::warn!(%error, "the minute manifest was not written");
        }
    }
}
