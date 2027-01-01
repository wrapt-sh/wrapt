//! The feed tailer (KR8 plan D7): reads the published feed into the ring and the hub.
//!
//! The tailer starts at [`feed::head`](wrapt_events::feed::head) and then loops: wait for the
//! [`FeedListener`]'s watch to pass its position, a [`wake`](FeedTailer::wake) or the poll
//! interval, whichever comes first; read pages of 200 events (with payloads) until caught up;
//! reduce each event to a [`FeedItem`], push it into the ring, and dispatch it through the hub.
//! A gap the ring reports is announced to the hub *before* the item that follows it. A
//! database error is logged and retried after a backoff without moving the position. A row that
//! cannot be decoded is a gap at its `feed_seq`: the page it came with is re-read one row at a
//! time so that the rows before it are still delivered.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_events::feed::{self, FeedListener, Payloads};
use wrapt_events::{Event, EventsError};

use crate::config::RealtimeConfig;
use crate::feed::{FeedItem, FeedRing};
use crate::hub::WsHub;
use crate::metrics::Metrics;

/// Events read per page.
const PAGE: u32 = 200;
/// The first retry delay after a database error.
const BACKOFF_START: Duration = Duration::from_millis(200);
/// The longest retry delay.
const BACKOFF_MAX: Duration = Duration::from_secs(5);

/// The shared ring.
pub type SharedRing = Arc<Mutex<FeedRing>>;

/// Locks the ring, ignoring poison (the ring holds plain data).
pub fn lock_ring(ring: &SharedRing) -> MutexGuard<'_, FeedRing> {
    ring.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug)]
struct Inner {
    db: Db,
    hub: Arc<WsHub>,
    ring: SharedRing,
    cx: Ctx,
    clock: Arc<dyn Clock>,
    poll: Duration,
    ring_items: usize,
    ring_age: Duration,
    listen: AtomicBool,
    ready: watch::Sender<bool>,
    wake: Notify,
    metrics: OnceLock<Arc<Metrics>>,
}

/// The tailer. Cheap to clone; clones share one state.
#[derive(Debug, Clone)]
pub struct FeedTailer {
    inner: Arc<Inner>,
}

impl FeedTailer {
    /// A tailer that feeds `hub`. Nothing runs until [`spawn`](Self::spawn).
    #[must_use]
    pub fn new(db: Db, hub: Arc<WsHub>, config: &RealtimeConfig, clock: Arc<dyn Clock>) -> Self {
        let ring = FeedRing::new(config.limits.ring_items, config.timings.ring_age, 0);
        Self {
            inner: Arc::new(Inner {
                cx: Ctx::system("realtime", Arc::clone(&clock)),
                db,
                hub,
                ring: Arc::new(Mutex::new(ring)),
                clock,
                poll: config.timings.poll_interval,
                ring_items: config.limits.ring_items,
                ring_age: config.timings.ring_age,
                listen: AtomicBool::new(true),
                ready: watch::channel(false).0,
                wake: Notify::new(),
                metrics: OnceLock::new(),
            }),
        }
    }

    /// Does not start a [`FeedListener`]: the tailer only polls (and obeys
    /// [`wake`](Self::wake)). For tests.
    #[must_use]
    pub fn polling_only(self) -> Self {
        self.inner.listen.store(false, Ordering::Relaxed);
        self
    }

    /// Makes the tailer report `realtime_feed_lag_seconds` to `metrics` on every pass of its
    /// loop. Call it before [`spawn`](Self::spawn); a second call is ignored.
    pub fn set_metrics(&self, metrics: Arc<Metrics>) {
        let _ = self.inner.metrics.set(metrics);
    }

    /// The ring the tailer fills, shared with the replay.
    #[must_use]
    pub fn ring(&self) -> SharedRing {
        Arc::clone(&self.inner.ring)
    }

    /// Whether the tailer has read the head and started (the router answers `503` until then).
    #[must_use]
    pub fn is_ready(&self) -> bool {
        *self.inner.ready.borrow()
    }

    /// Resolves when the tailer is ready.
    pub async fn wait_ready(&self) {
        let mut rx = self.inner.ready.subscribe();
        let _ = rx.wait_for(|ready| *ready).await;
    }

    /// Makes the tailer read the feed now instead of waiting for the next poll.
    pub fn wake(&self) {
        self.inner.wake.notify_one();
    }

    /// `realtime_feed_lag_seconds`: now minus the newest item's `occurred_at`; 0 with no item.
    #[must_use]
    pub fn feed_lag_seconds(&self) -> f64 {
        let newest = lock_ring(&self.inner.ring)
            .newest()
            .map(|item| item.occurred_at);
        newest.map_or(0.0, |at| {
            let now = self.inner.clock.now();
            now.as_jiff()
                .duration_since(at.as_jiff())
                .as_secs_f64()
                .max(0.0)
        })
    }

    /// Starts the tailer (and the listener). The task ends when `shutdown` resolves.
    pub fn spawn(&self, shutdown: impl Future<Output = ()> + Send + 'static) -> JoinHandle<()> {
        let me = self.clone();
        tokio::spawn(async move { me.run(shutdown).await })
    }

    async fn run(self, shutdown: impl Future<Output = ()> + Send + 'static) {
        tokio::pin!(shutdown);
        let (stop_tx, stop_rx) = watch::channel(false);
        let listener = if self.inner.listen.load(Ordering::Relaxed) {
            let mut stop = stop_rx.clone();
            Some(FeedListener::spawn(
                &self.inner.db,
                self.inner.cx.clone(),
                async move {
                    let _ = stop.wait_for(|stopped| *stopped).await;
                },
            ))
        } else {
            None
        };
        let (mut wakeups, listener_task) = match listener {
            Some((rx, task)) => (Some(rx), Some(task)),
            None => (None, None),
        };

        let mut position = tokio::select! {
            () = &mut shutdown => None,
            head = self.start() => Some(head),
        };
        if let Some(start) = position.as_mut() {
            let mut last_tick = Instant::now();
            let mut backoff = BACKOFF_START;
            loop {
                let mut delay = self.inner.poll;
                match self.catch_up(start).await {
                    Ok(()) => backoff = BACKOFF_START,
                    Err(error) => {
                        tracing::warn!(%error, position = *start, "reading the feed failed; retrying");
                        delay = backoff;
                        backoff = (backoff * 2).min(BACKOFF_MAX);
                    }
                }
                if let Some(metrics) = self.inner.metrics.get() {
                    metrics.set_feed_lag_seconds(self.feed_lag_seconds());
                }
                if last_tick.elapsed() >= self.inner.poll {
                    last_tick = Instant::now();
                    lock_ring(&self.inner.ring).evict(last_tick);
                    self.inner.hub.tick();
                }
                tokio::select! {
                    () = &mut shutdown => break,
                    () = self.inner.wake.notified() => {}
                    () = tokio::time::sleep(delay) => {}
                    () = async {
                        match wakeups.as_mut() {
                            Some(rx) => {
                                if rx.changed().await.is_err() {
                                    std::future::pending::<()>().await;
                                }
                            }
                            None => std::future::pending::<()>().await,
                        }
                    } => {}
                }
            }
        }
        let _ = stop_tx.send(true);
        if let Some(task) = listener_task {
            let _ = task.await;
        }
    }

    /// Reads the head (retrying), resets the ring and the hub position to it, and becomes
    /// ready. Returns the position to read after.
    async fn start(&self) -> u64 {
        let mut backoff = BACKOFF_START;
        let head = loop {
            match feed::head(&self.inner.db, &self.inner.cx).await {
                Ok(head) => break head.and_then(|h| u64::try_from(h).ok()).unwrap_or(0),
                Err(error) => {
                    tracing::warn!(%error, "reading the feed head failed; retrying");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(BACKOFF_MAX);
                }
            }
        };
        *lock_ring(&self.inner.ring) =
            FeedRing::new(self.inner.ring_items, self.inner.ring_age, head);
        self.inner.hub.advance_to(head);
        self.inner.ready.send_replace(true);
        head
    }

    /// Reads and dispatches until the feed has nothing above `position`.
    async fn catch_up(&self, position: &mut u64) -> Result<(), EventsError> {
        let mut limit = PAGE;
        loop {
            let after = i64::try_from(*position).unwrap_or(i64::MAX);
            match feed::read_after(&self.inner.db, &self.inner.cx, after, limit, Payloads::With)
                .await
            {
                Ok(events) => {
                    let count = events.len();
                    for event in events {
                        self.process(&event, position);
                    }
                    if count == 0 || (limit == PAGE && count < PAGE as usize) {
                        return Ok(());
                    }
                }
                Err(EventsError::Decode { feed_seq, what }) => {
                    if limit > 1 {
                        // Re-read one row at a time so the rows before the bad one arrive.
                        limit = 1;
                        continue;
                    }
                    tracing::warn!(feed_seq, column = what, "skipping an undecodable feed row");
                    if let Ok(seq) = u64::try_from(feed_seq) {
                        // The hub position moves to the skipped row with the gap, so a client
                        // resuming from below it is told (R < P, and the ring knows the hole).
                        // The hub goes first: whoever sees the ring's `max_missing` sees `P`.
                        self.inner.hub.dispatch_gap_at(seq);
                        lock_ring(&self.inner.ring).note_missing(seq);
                        *position = (*position).max(seq);
                    }
                    limit = PAGE;
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn process(&self, event: &Event, position: &mut u64) {
        let item = Arc::new(FeedItem::from_event(event, &self.inner.hub.registry()));
        let gap = lock_ring(&self.inner.ring).push(Arc::clone(&item), Instant::now());
        if gap.is_some() {
            self.inner.hub.dispatch_gap();
        }
        self.inner.hub.dispatch(&item);
        *position = (*position).max(item.feed_seq);
    }
}
