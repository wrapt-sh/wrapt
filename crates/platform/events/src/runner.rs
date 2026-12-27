//! The consumer runtime (plan D9): cursors, retries with backoff, `Park` and `Block`, dead
//! letters and clean shutdown.
//!
//! One [`ConsumerRunner`] drives one consumer. Its cursor is `events.consumer.last_feed_seq`; it
//! only ever moves forward through a compare-and-set, so a second runner or an admin reset that
//! wins a race makes the loser end its batch instead of moving the cursor back. No transaction
//! stays open while a handler runs or while the runner sleeps.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use sqlx::Row;
use tokio::sync::{Notify, watch};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};
use wrapt_jobs::LeaderToken;

use crate::SCHEMA;
use crate::consumer::{ConsumerSpec, EventFilter, HandlerCtx, HandlerError, OnFailure, StartFrom};
use crate::envelope::Event;
use crate::error::EventsError;
use crate::feed::{self, Payloads, RawEvent};
use crate::registry::Events;
use crate::wake::ConsumerWakes;

/// How long a caught-up or blocked `run` waits for a wake-up before it looks again.
const IDLE_POLL: Duration = Duration::from_secs(1);

/// How long a typed-mode consumer waits for a wake before it looks anyway (see
/// [`ConsumerRunner::with_wakes`]).
pub const FALLBACK_POLL: Duration = Duration::from_secs(30);

/// A typed-mode consumer that is caught up also steps once the head is this many events past its
/// cursor, so the cursor lag of a consumer of rare types stays small.
pub const LAG_STEP: i64 = 1_000;

/// Longest error text stored in `last_error` and `dead_letter.error`, in characters.
const MAX_ERROR_CHARS: usize = 2000;

/// Why an event is parked or blocks a consumer (`dead_letter.reason`, `blocked_reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    Failed,
    Unsupported,
}

impl Reason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Unsupported => "unsupported",
        }
    }
}

/// How a runner's step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    /// Everything on the feed has been seen; wait for more.
    CaughtUp,
    /// A full batch was processed (or a lost compare-and-set ended it); there may be more.
    More,
    /// The consumer is blocked and handles nothing until it is unblocked.
    Blocked,
    /// A shutdown arrived during a backoff sleep; the event was not advanced past.
    Interrupted,
}

/// The result of [`ConsumerRunner::run_once`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunOutcome {
    /// Events the handler accepted.
    pub handled: u32,
    /// Events the filter did not match (the cursor passed them).
    pub skipped: u32,
    /// Events parked as dead letters.
    pub parked: u32,
    /// The cursor (`last_feed_seq`) after the batch.
    pub cursor: i64,
    pub status: RunStatus,
}

/// What delivering one event to a handler came to.
pub(crate) enum Delivery {
    Done,
    Failed {
        reason: Reason,
        error: String,
        attempts: u32,
    },
    Interrupted,
    /// The handler deferred the event: nothing is counted and the cursor stays before it.
    Deferred(String),
    /// The singleton lease was lost; the handler call was dropped.
    Lost,
}

/// Resolves when `leader` lost its lease; never when there is no leader.
pub(crate) async fn lease_lost(leader: Option<&LeaderToken>) {
    match leader {
        Some(leader) => leader.lost().cancelled().await,
        None => std::future::pending().await,
    }
}

/// Upcasts `event` to the newest version this binary knows (unless the spec is `envelope_only`) and calls the handler with the
/// retries `spec` asks for. No transaction is open while it runs or sleeps. A shutdown during a
/// backoff sleep ends the delivery with [`Delivery::Interrupted`]. With a `leader`, a lost
/// lease drops the handler call (or the sleep) at once and ends it with [`Delivery::Lost`]: the
/// handler's transaction rolls back.
pub(crate) async fn deliver<S: Future<Output = ()>>(
    events: &Events,
    spec: &ConsumerSpec,
    db: &Db,
    base: &Ctx,
    mut event: Event,
    mut shutdown: Pin<&mut S>,
    leader: Option<&LeaderToken>,
) -> Delivery {
    if spec.envelope_only {
        event.known = events.knows(&event.event_type, event.schema_version);
    } else {
        match events.upcast(
            &event.event_type,
            event.schema_version,
            std::mem::take(&mut event.payload),
        ) {
            Ok(up) => {
                event.payload = up.payload;
                event.schema_version = up.version;
                event.known = up.known;
            }
            Err(error) => {
                return Delivery::Failed {
                    reason: Reason::Failed,
                    error: truncate(&error.to_string()),
                    attempts: 1,
                };
            }
        }
    }
    let max_attempts = spec.max_attempts.max(1);
    let mut attempt = 1;
    loop {
        let cx = HandlerCtx::new(events, db.clone(), base, &event, spec.name, attempt);
        let called = tokio::select! {
            biased;
            () = lease_lost(leader) => return Delivery::Lost,
            result = spec.handler.handle(&cx, &event) => result,
        };
        match called {
            Ok(()) => return Delivery::Done,
            Err(HandlerError::Retryable(error)) => {
                if attempt >= max_attempts {
                    return Delivery::Failed {
                        reason: Reason::Failed,
                        error: truncate(&error),
                        attempts: attempt,
                    };
                }
                tracing::warn!(consumer = spec.name, attempt, %error, "handler failed; retrying");
                tokio::select! {
                    biased;
                    () = lease_lost(leader) => return Delivery::Lost,
                    () = shutdown.as_mut() => return Delivery::Interrupted,
                    () = tokio::time::sleep(spec.backoff.delay(attempt)) => {}
                }
                attempt += 1;
            }
            Err(HandlerError::Defer(why)) => return Delivery::Deferred(why),
            Err(HandlerError::Permanent(error)) => {
                return Delivery::Failed {
                    reason: Reason::Failed,
                    error: truncate(&error),
                    attempts: attempt,
                };
            }
            Err(HandlerError::Unsupported(error)) => {
                return Delivery::Failed {
                    reason: Reason::Unsupported,
                    error: truncate(&error),
                    attempts: attempt,
                };
            }
        }
    }
}

pub(crate) fn truncate(text: &str) -> String {
    match text.char_indices().nth(MAX_ERROR_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// Runs one consumer. Make one with [`Events::consumer_runner`].
#[derive(Clone)]
pub struct ConsumerRunner {
    events: Events,
    spec: ConsumerSpec,
    db: Db,
    cx: Ctx,
    wake: Option<watch::Receiver<i64>>,
    /// The consumer's wake in typed mode ([`with_wakes`](Self::with_wakes)).
    typed: Option<Arc<Notify>>,
    fallback: Duration,
    /// Set while the runner works as a singleton's leader (see `run_as_singleton`).
    pub(crate) leader: Option<LeaderToken>,
}

impl std::fmt::Debug for ConsumerRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsumerRunner")
            .field("consumer", &self.spec.name)
            .finish_non_exhaustive()
    }
}

impl Events {
    /// The runner of the consumer registered under `name`, or `None` when there is no such
    /// consumer. `cx` is the system context; each handler gets a context with the event's
    /// correlation id.
    #[must_use]
    pub fn consumer_runner(&self, name: &str, db: Db, cx: Ctx) -> Option<ConsumerRunner> {
        let spec = self
            .registry
            .consumers
            .iter()
            .find(|c| c.name == name)?
            .clone();
        Some(ConsumerRunner {
            events: self.clone(),
            spec,
            db,
            cx,
            wake: None,
            typed: None,
            fallback: FALLBACK_POLL,
            leader: None,
        })
    }

    pub(crate) fn consumer_spec(&self, name: &str) -> Option<&ConsumerSpec> {
        self.registry.consumers.iter().find(|c| c.name == name)
    }
}

/// How a batch ended, before it is turned into a [`RunStatus`].
#[derive(Clone, Copy)]
enum End {
    Full,
    CaughtUp,
    /// Caught up because a handler deferred an event (offered again at the next poll).
    Deferred,
    Blocked,
    Interrupted,
    Lost,
}

/// What the batch statement of a step returned (see [`ConsumerRunner::scan`]).
struct Scan {
    cursor: i64,
    blocked: bool,
    reason: Option<String>,
    head: i64,
    /// `feed_seq`s of the next matching events, at most one batch.
    matches: Vec<i64>,
    /// Events in the scanned range, matching or not.
    scanned: i64,
    /// The consumer's `events.consumer_gap` row, if it has one (D8).
    gap: Option<GapRow>,
}

/// A row of `events.consumer_gap`: sequence numbers retention deleted past the cursor.
#[derive(Clone, Copy)]
struct GapRow {
    from: i64,
    through: i64,
    reported: bool,
}

/// The head and the cursor as a step last knew them, for the lag metric and the outcome.
#[derive(Default)]
struct Seen {
    head: i64,
    cursor: Option<i64>,
}

/// The one statement of an idle step. The type filter runs here, so events a consumer ignores
/// never leave the database and no payload is read; `scanned` counts the events of the range the
/// step covers (to the last match of a full batch, else to the head).
const SCAN_SQL: &str = "\
WITH c AS (SELECT last_feed_seq, state, blocked_reason FROM events.consumer WHERE name = $1), \
h AS (SELECT COALESCE(max(feed_seq), 0) AS head FROM events.outbox), \
m AS (SELECT COALESCE(array_agg(feed_seq ORDER BY feed_seq), '{}'::bigint[]) AS seqs FROM ( \
        SELECT o.feed_seq FROM events.outbox o, c \
        WHERE o.feed_seq > c.last_feed_seq \
          AND ($2::text[] IS NULL OR o.type = ANY($2)) \
          AND ($3::text[] IS NULL OR split_part(o.type, '.', 1) = ANY($3)) \
        ORDER BY o.feed_seq LIMIT $4) q) \
SELECT c.last_feed_seq, c.state, c.blocked_reason, h.head, m.seqs, \
       (SELECT count(*) FROM events.outbox o WHERE o.feed_seq > c.last_feed_seq \
          AND o.feed_seq <= CASE WHEN cardinality(m.seqs) >= $4 THEN m.seqs[cardinality(m.seqs)] \
                                 ELSE h.head END) AS scanned, \
       (SELECT ARRAY[g.from_feed_seq, g.through_feed_seq, (g.reported_at IS NOT NULL)::int::bigint] \
          FROM events.consumer_gap g WHERE g.consumer = $1) AS gap \
FROM c, h, m";

#[derive(Default)]
struct Counts {
    handled: u32,
    skipped: u32,
    parked: u32,
}

impl ConsumerRunner {
    pub(crate) fn spec_name(&self) -> &str {
        self.spec.name
    }

    /// Wakes `run` when the feed grows (the receiver of a [`FeedListener`](crate::FeedListener)).
    /// Without it `run` polls once a second.
    #[must_use]
    pub fn with_wake(mut self, wake: watch::Receiver<i64>) -> Self {
        self.wake = Some(wake);
        self
    }

    /// Switches the run loop to the typed wake: the consumer registers in `wakes` (with its name
    /// and filter) and a caught-up `run` waits for
    ///
    /// * a wake of this consumer (an event of a type it consumes was published, or it was
    ///   addressed by name), see [`FeedListener::spawn_with_wakes`](crate::FeedListener::spawn_with_wakes);
    /// * the head of the feed moving [`LAG_STEP`] events past its cursor (an in-memory check, so
    ///   the cursor of a consumer of rare types does not lag without bound; the rule fires
    ///   once per head value, so a head the database no longer has cannot make it scan
    ///   continuously);
    /// * the fallback poll ([`FALLBACK_POLL`], 30 s; see [`with_fallback_poll`](Self::with_fallback_poll)).
    ///
    /// A blocked consumer, a consumer whose handler deferred an event and a step that failed are
    /// still looked at once a second (an admin unblock and "offered again at the next poll" keep
    /// their timing). A consumer whose plugin is off checks its gate in memory every second and
    /// steps (only to record its lag) at the latest every fallback poll. Without a running
    /// listener only the fallback poll wakes a caught-up consumer.
    #[must_use]
    pub fn with_wakes(mut self, wakes: &ConsumerWakes) -> Self {
        self.typed = Some(wakes.register(self.spec.name, self.spec.filter.clone()));
        self.wake = Some(wakes.head());
        self
    }

    /// How long a typed-mode consumer ([`with_wakes`](Self::with_wakes)) waits for a wake before
    /// it looks anyway; the default is [`FALLBACK_POLL`] (30 s). For tests and tools.
    #[must_use]
    pub const fn with_fallback_poll(mut self, fallback: Duration) -> Self {
        self.fallback = fallback;
        self
    }

    /// Processes one batch (at most `batch_size` events after the cursor).
    ///
    /// # Errors
    /// A database error. The cursor is only moved in the transaction that records the outcome of
    /// an event, so a failed batch is redelivered from its last committed position.
    pub async fn run_once(&self) -> Result<RunOutcome, EventsError> {
        self.step(std::pin::pin!(std::future::pending::<()>()))
            .await
    }

    async fn step<S: Future<Output = ()>>(
        &self,
        shutdown: Pin<&mut S>,
    ) -> Result<RunOutcome, EventsError> {
        Ok(self.step_inner(shutdown).await?.0)
    }

    /// One step; the flag tells that it ended because a handler deferred an event or the batch
    /// gate held the consumer back (both are looked at again in a second).
    async fn step_inner<S: Future<Output = ()>>(
        &self,
        shutdown: Pin<&mut S>,
    ) -> Result<(RunOutcome, bool), EventsError> {
        // A consumer of a plugin that is not enabled is not delivered to; its cursor stays. The
        // batch gate (the move's barrier) is asked last, so its hold is taken only for a batch
        // that will run, and is kept until the batch has committed.
        let held_back = self
            .events
            .registry
            .consumer_gate
            .as_ref()
            .is_some_and(|gate| !gate(self.spec.name));
        let hold = if held_back {
            None
        } else {
            match &self.events.registry.batch_gate {
                Some(gate) => gate(self.spec.name).map(Some),
                None => Some(None),
            }
        };
        let Some(_hold) = hold else {
            let (_, cursor) = self.head_and_cursor().await?;
            let outcome = RunOutcome {
                handled: 0,
                skipped: 0,
                parked: 0,
                cursor,
                status: RunStatus::CaughtUp,
            };
            // A consumer the batch gate holds back (a move is freezing or moving) looks again in a
            // second, as before typed wakes; a gated-off plugin's consumer waits as `typed_turn`
            // decides.
            return Ok((outcome, !held_back));
        };
        let mut counts = Counts::default();
        let mut seen = Seen::default();
        let end = self.batch(&mut counts, &mut seen, shutdown).await?;
        // The cursor and head of the batch statement are known; only a lost compare-and-set or a
        // block (someone else's or our own write) needs the stored cursor.
        let (head, cursor) = match (end, seen.cursor) {
            (End::Lost | End::Blocked, _) | (_, None) => self.head_and_cursor().await?,
            (_, Some(cursor)) => (seen.head, cursor),
        };
        self.events
            .metrics
            .set_consumer_lag(self.spec.name, (head - cursor).max(0));
        let status = match end {
            End::CaughtUp | End::Deferred => RunStatus::CaughtUp,
            End::Full | End::Lost => RunStatus::More,
            End::Blocked => RunStatus::Blocked,
            End::Interrupted => RunStatus::Interrupted,
        };
        let outcome = RunOutcome {
            handled: counts.handled,
            skipped: counts.skipped,
            parked: counts.parked,
            cursor,
            status,
        };
        Ok((outcome, matches!(end, End::Deferred)))
    }

    async fn head_and_cursor(&self) -> Result<(i64, i64), EventsError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        let row = sqlx::query!(
            r#"SELECT (SELECT max(feed_seq) FROM events.outbox) AS head,
                      (SELECT last_feed_seq FROM events.consumer WHERE name = $1) AS cursor"#,
            self.spec.name
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((row.head.unwrap_or(0), row.cursor.unwrap_or(0)))
    }

    /// The one statement of a step: the cursor row, the head, the `feed_seq`s of the next events
    /// this consumer's filter matches (no payload column) and how many events lie in the scanned
    /// range. The row is absent when the consumer has no cursor yet.
    async fn scan(&self, limit: u32) -> Result<Option<Scan>, EventsError> {
        let (types, modules) = match &self.spec.filter {
            EventFilter::All => (None, None),
            EventFilter::Types(types) => (
                Some(types.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>()),
                None,
            ),
            EventFilter::Modules(modules) => (
                None,
                Some(modules.iter().map(|m| (*m).to_owned()).collect::<Vec<_>>()),
            ),
        };
        let limit = i64::from(limit);
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        let row = sqlx::query(SCAN_SQL)
            .bind(self.spec.name)
            .bind(types)
            .bind(modules)
            .bind(limit)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(row.map(|r| Scan {
            cursor: r.get("last_feed_seq"),
            blocked: r.get::<String, _>("state") == "blocked",
            reason: r.get("blocked_reason"),
            head: r.get("head"),
            matches: r.get("seqs"),
            scanned: r.get("scanned"),
            gap: r
                .get::<Option<Vec<i64>>, _>("gap")
                .and_then(|g| match g[..] {
                    [from, through, reported] => Some(GapRow {
                        from,
                        through,
                        reported: reported != 0,
                    }),
                    _ => None,
                }),
        }))
    }

    /// The full rows of the matching events found by [`scan`](Self::scan), in `feed_seq` order.
    async fn read_matches(&self, seqs: &[i64]) -> Result<Vec<Event>, EventsError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        let rows = sqlx::query(
            r#"SELECT id, occurred_at, type AS event_type, schema_version, actor, subject_ref,
                      subject_id, subject_version, payload, acl, causation_id, facets, client_key,
                      traceparent, correlation_id, feed_seq
               FROM events.outbox WHERE feed_seq = ANY($1) ORDER BY feed_seq"#,
        )
        .bind(seqs)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                RawEvent {
                    id: r.get("id"),
                    occurred_at: r.get("occurred_at"),
                    event_type: r.get("event_type"),
                    schema_version: r.get("schema_version"),
                    actor: r.get("actor"),
                    subject_ref: r.get("subject_ref"),
                    subject_id: r.get("subject_id"),
                    subject_version: r.get("subject_version"),
                    payload: r.get("payload"),
                    acl: r.get("acl"),
                    causation_id: r.get("causation_id"),
                    facets: r.get("facets"),
                    client_key: r.get("client_key"),
                    traceparent: r.get("traceparent"),
                    correlation_id: r.get("correlation_id"),
                    feed_seq: r.get("feed_seq"),
                }
                .into_event()
            })
            .collect()
    }

    async fn batch<S: Future<Output = ()>>(
        &self,
        counts: &mut Counts,
        seen: &mut Seen,
        mut shutdown: Pin<&mut S>,
    ) -> Result<End, EventsError> {
        let name = self.spec.name;
        let limit = self.spec.batch_size.max(1);
        let scan = match self.scan(limit).await? {
            Some(scan) => scan,
            None => {
                // First use: create the cursor row, then look again (the only time a step is
                // more than one statement).
                self.ensure_cursor().await?;
                let Some(scan) = self.scan(limit).await? else {
                    // Removed again in between (an admin): the next step starts over.
                    return Ok(End::Lost);
                };
                scan
            }
        };
        let mut committed = scan.cursor;
        seen.head = scan.head;
        seen.cursor = Some(committed);
        if let Some(gap) = scan.gap
            && !gap.reported
        {
            self.report_gap(gap).await?;
        }
        if scan.blocked {
            // Events expired while the plugin was off: the next retained event is not the one the
            // consumer blocked on, so a known event there is no proof the block is stale. Only an
            // admin unblock (which removes the gap row) lets it go on (D8).
            if scan.reason.as_deref() != Some("unsupported") || scan.gap.is_some() {
                return Ok(End::Blocked);
            }
            let Some(blocking_seq) = self.known_blocking_seq(committed).await? else {
                return Ok(End::Blocked);
            };
            // Retention may have deleted the blocking event and recorded a gap since the scan:
            // the check and the state change are one transaction.
            if !self.resume_blocked(committed, blocking_seq).await? {
                return Ok(End::Blocked);
            }
            tracing::info!(
                consumer = name,
                "the blocking event is known to this binary; resuming"
            );
        }
        let full = scan.matches.len() >= usize::try_from(limit).unwrap_or(usize::MAX);
        // The scanned range ends at the last match of a full batch, else at the head.
        let range_end = match (full, scan.matches.last()) {
            (true, Some(last)) => *last,
            _ => scan.head.max(committed),
        };
        let batch = if scan.matches.is_empty() {
            Vec::new()
        } else {
            self.read_matches(&scan.matches).await?
        };
        counts.skipped =
            u32::try_from(scan.scanned - i64::try_from(batch.len()).unwrap_or(0)).unwrap_or(0);
        let mut stopped = false;
        for event in batch {
            let seq = event.feed_seq;
            if let Some(leader) = &self.leader {
                if leader.lost().is_cancelled() {
                    return Ok(End::Lost);
                }
                if leader.stopping().is_cancelled() {
                    // Graceful stop: the current event was finished; start no other. The ignored
                    // events before this one are passed.
                    stopped = true;
                    let pos = committed.max(seq - 1);
                    if pos != committed && !self.advance(committed, pos).await? {
                        return Ok(End::Lost);
                    }
                    seen.cursor = Some(pos);
                    break;
                }
            }
            let id = event.id.as_uuid();
            let event_type = event.event_type.clone();
            match deliver(
                &self.events,
                &self.spec,
                &self.db,
                &self.cx,
                event,
                shutdown.as_mut(),
                self.leader.as_ref(),
            )
            .await
            {
                Delivery::Done => {
                    // The cursor jumps over the ignored events before this one.
                    if !self.advance(committed, seq).await? {
                        return Ok(End::Lost);
                    }
                    committed = seq;
                    seen.cursor = Some(seq);
                    counts.handled += 1;
                }
                Delivery::Interrupted => return Ok(End::Interrupted),
                Delivery::Deferred(why) => {
                    tracing::info!(consumer = name, feed_seq = seq, %why, "event deferred; the cursor stays");
                    // The events before it were advanced one by one; the rest waits for the poll.
                    return Ok(End::Deferred);
                }
                Delivery::Lost => return Ok(End::Lost),
                Delivery::Failed {
                    reason,
                    error,
                    attempts,
                } => match self.spec.on_failure {
                    OnFailure::Park => {
                        if !self
                            .park(committed, seq, id, reason, &error, attempts)
                            .await?
                        {
                            return Ok(End::Lost);
                        }
                        if reason == Reason::Unsupported {
                            tracing::warn!(consumer = name, feed_seq = seq, %event_type, %error, "event parked: unsupported by this binary");
                        } else {
                            tracing::error!(consumer = name, feed_seq = seq, %event_type, attempts, %error, "event parked after the handler failed");
                        }
                        self.events.metrics.inc_dead_letters(name);
                        committed = seq;
                        seen.cursor = Some(seq);
                        counts.parked += 1;
                    }
                    OnFailure::Block => {
                        // Left just before the failing event: nothing in between matches.
                        let pos = committed.max(seq - 1);
                        if !self.block(committed, pos, reason, &error).await? {
                            return Ok(End::Lost);
                        }
                        tracing::error!(consumer = name, feed_seq = seq, %event_type, reason = reason.as_str(), attempts, %error, "consumer blocked");
                        return Ok(End::Blocked);
                    }
                },
            }
        }
        if stopped {
            return Ok(End::Interrupted);
        }
        // One durable advance over the ignored tail (or the whole range when nothing matched).
        if range_end > committed {
            if !self.advance(committed, range_end).await? {
                return Ok(End::Lost);
            }
            seen.cursor = Some(range_end);
        }
        Ok(if full { End::Full } else { End::CaughtUp })
    }

    /// Reports the loss recorded by retention: one audit entry and `reported_at`, in one
    /// transaction. The cursor stays: the runner reads `feed_seq > cursor`, so the events that
    /// are still retained below `through_feed_seq` are handled in order. A row that changed since
    /// the scan (retention widened it) is left for the next step.
    async fn report_gap(&self, gap: GapRow) -> Result<(), EventsError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        let done = sqlx::query(
            "UPDATE events.consumer_gap SET reported_at = now() \
             WHERE consumer = $1 AND reported_at IS NULL \
               AND from_feed_seq = $2 AND through_feed_seq = $3",
        )
        .bind(self.spec.name)
        .bind(gap.from)
        .bind(gap.through)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if done == 0 {
            tx.rollback().await?;
            return Ok(());
        }
        let mut draft = crate::AuditDraft::new(
            crate::AuditCategory::Security,
            "events.consumer.gap",
            crate::AuditOutcome::Success,
        )
        .details(serde_json::json!({
            "consumer": self.spec.name,
            "from_feed_seq": gap.from,
            "through_feed_seq": gap.through,
        }));
        draft.request_id = Some(self.cx.request_id());
        crate::audit::record(&mut tx, draft).await?;
        tx.commit().await?;
        tracing::warn!(
            consumer = self.spec.name,
            from_feed_seq = gap.from,
            through_feed_seq = gap.through,
            "events expired before this consumer could handle them (its plugin was not enabled); the retained ones are replayed in order"
        );
        Ok(())
    }

    /// Creates the cursor row on first use (a consumer that starts from the head starts there).
    async fn ensure_cursor(&self) -> Result<(), EventsError> {
        let from_head = self.spec.start == StartFrom::Head;
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        sqlx::query!(
            "INSERT INTO events.consumer (name, last_feed_seq) \
             VALUES ($1, CASE WHEN $2::bool THEN COALESCE((SELECT max(feed_seq) FROM events.outbox), 0) ELSE 0 END) \
             ON CONFLICT (name) DO NOTHING",
            self.spec.name,
            from_head
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The `feed_seq` of the event after `cursor` (the one a consumer blocked as unsupported is
    /// stuck on) when it is now known to this binary.
    async fn known_blocking_seq(&self, cursor: i64) -> Result<Option<i64>, EventsError> {
        let next = feed::read_after(&self.db, &self.cx, cursor, 1, Payloads::With).await?;
        let Some(event) = next.into_iter().next() else {
            return Ok(None);
        };
        let seq = event.feed_seq;
        // A failing upcast still means the registry knows the type: the handler path reports it.
        Ok(self
            .events
            .upcast(&event.event_type, event.schema_version, event.payload)
            .map_or(true, |up| up.known)
            .then_some(seq))
    }

    /// Sets a blocked consumer active again, in one statement, only when its cursor is still
    /// `cursor`, it has no `events.consumer_gap` row (retention did not trim events past it) and
    /// the blocking event `blocking_seq` still exists. `false` leaves it blocked.
    #[doc(hidden)]
    pub async fn resume_blocked(
        &self,
        cursor: i64,
        blocking_seq: i64,
    ) -> Result<bool, EventsError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        let done = sqlx::query(
            "UPDATE events.consumer SET state = 'active', blocked_reason = NULL, last_error = NULL, \
             updated_at = now() WHERE name = $1 AND state = 'blocked' AND last_feed_seq = $2 \
             AND NOT EXISTS (SELECT 1 FROM events.consumer_gap g WHERE g.consumer = $1) \
             AND EXISTS (SELECT 1 FROM events.outbox o WHERE o.feed_seq = $3)",
        )
        .bind(self.spec.name)
        .bind(cursor)
        .bind(blocking_seq)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(done > 0)
    }

    /// Moves the cursor from `old` to `new`; `false` when someone else moved it first.
    async fn advance(&self, old: i64, new: i64) -> Result<bool, EventsError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        let done = cas(&mut tx, self.spec.name, old, new).await?;
        tx.commit().await?;
        Ok(done)
    }

    /// Moves the cursor past `feed_seq` and records the dead letter in one transaction.
    async fn park(
        &self,
        old: i64,
        feed_seq: i64,
        event_id: Uuid,
        reason: Reason,
        error: &str,
        attempts: u32,
    ) -> Result<bool, EventsError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        if !cas(&mut tx, self.spec.name, old, feed_seq).await? {
            tx.rollback().await?;
            return Ok(false);
        }
        sqlx::query!(
            "INSERT INTO events.dead_letter (id, consumer, event_id, feed_seq, reason, error, attempts) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) \
             ON CONFLICT (consumer, event_id) DO UPDATE SET feed_seq = excluded.feed_seq, \
             reason = excluded.reason, error = excluded.error, attempts = excluded.attempts, \
             parked_at = now(), resolved_at = NULL",
            Uuid::now_v7(),
            self.spec.name,
            event_id,
            feed_seq,
            reason.as_str(),
            error,
            i64::from(attempts)
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Blocks the consumer at the failing event, leaving the cursor at `pos` (before it).
    async fn block(
        &self,
        old: i64,
        pos: i64,
        reason: Reason,
        error: &str,
    ) -> Result<bool, EventsError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        let done = sqlx::query!(
            "UPDATE events.consumer SET state = 'blocked', blocked_reason = $4, last_error = $5, \
             last_feed_seq = $3, updated_at = now() \
             WHERE name = $1 AND last_feed_seq = $2 AND state = 'active'",
            self.spec.name,
            old,
            pos,
            reason.as_str(),
            error
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(done == 1)
    }

    /// Runs until `shutdown` resolves.
    ///
    /// A `Park` consumer first replays its unresolved `unsupported` dead letters (D6), so a newer
    /// binary handles what an older one could not. Then it processes batches; when caught up or
    /// blocked it waits for a wake-up or one second, so an admin `unblock` is picked up without a
    /// restart. A shutdown during a backoff sleep abandons the event without advancing; it is
    /// redelivered by the next run. A database error is logged and retried after one second.
    ///
    /// # Errors
    /// None today; the signature leaves room for fatal configuration errors.
    pub async fn run(self, shutdown: impl Future<Output = ()> + Send) -> Result<(), EventsError> {
        self.run_loop(shutdown).await;
        Ok(())
    }

    /// The body of [`run`](Self::run); with a leader it also returns when the lease is lost.
    pub(crate) async fn run_loop(&self, shutdown: impl Future<Output = ()> + Send) {
        tokio::pin!(shutdown);
        let mut wake = self.wake.clone();
        let mut replayed = self.spec.on_failure != OnFailure::Park;
        let mut gated_since: Option<tokio::time::Instant> = None;
        // The head value that last fired the head rule (typed mode).
        let mut last_head_trigger = i64::MIN;
        loop {
            if !replayed {
                match crate::consumers::replay(
                    &self.events,
                    &self.spec,
                    &self.db,
                    &self.cx,
                    Some(Reason::Unsupported),
                    shutdown.as_mut(),
                    self.leader.as_ref(),
                )
                .await
                {
                    Ok((_, true)) => return,
                    Ok((outcome, false)) => {
                        if outcome.replayed > 0 {
                            tracing::info!(
                                consumer = self.spec.name,
                                replayed = outcome.replayed,
                                resolved = outcome.resolved,
                                "replayed unsupported dead letters"
                            );
                        }
                        replayed = true;
                    }
                    Err(error) => {
                        tracing::error!(consumer = self.spec.name, %error, "replaying parked events failed; retrying");
                        if pause(None, shutdown.as_mut()).await {
                            return;
                        }
                    }
                }
                continue;
            }
            if self
                .leader
                .as_ref()
                .is_some_and(|l| l.lost().is_cancelled())
            {
                return;
            }
            if let Some(notify) = &self.typed {
                if self
                    .typed_turn(
                        notify,
                        &mut wake,
                        &mut gated_since,
                        &mut last_head_trigger,
                        shutdown.as_mut(),
                    )
                    .await
                {
                    return;
                }
                continue;
            }
            let wait = match self.step(shutdown.as_mut()).await {
                Ok(outcome) => match outcome.status {
                    RunStatus::Interrupted => return,
                    RunStatus::More => None,
                    RunStatus::CaughtUp | RunStatus::Blocked => Some(true),
                },
                Err(error) => {
                    tracing::error!(consumer = self.spec.name, %error, "consumer step failed; retrying");
                    Some(false)
                }
            };
            match wait {
                None => {
                    tokio::select! {
                        biased;
                        () = shutdown.as_mut() => return,
                        () = std::future::ready(()) => {}
                    }
                }
                Some(use_wake) => {
                    let rx = if use_wake { wake.as_mut() } else { None };
                    if pause(rx, shutdown.as_mut()).await {
                        return;
                    }
                }
            }
        }
    }
}

impl ConsumerRunner {
    /// One turn of the typed-mode run loop (see [`with_wakes`](Self::with_wakes)): a step, then
    /// the wait that fits its outcome. `true` ends the run (shutdown or an interrupted step).
    async fn typed_turn<S: Future<Output = ()>>(
        &self,
        notify: &Notify,
        wake: &mut Option<watch::Receiver<i64>>,
        gated_since: &mut Option<tokio::time::Instant>,
        last_head_trigger: &mut i64,
        mut shutdown: Pin<&mut S>,
    ) -> bool {
        let gated = self
            .events
            .registry
            .consumer_gate
            .as_ref()
            .is_some_and(|gate| !gate(self.spec.name));
        let mut gated_step = false;
        if gated {
            let since = *gated_since.get_or_insert_with(tokio::time::Instant::now);
            if since.elapsed() < self.fallback {
                // No statement: the in-memory gate is looked at again in a second.
                return tokio::select! {
                    () = shutdown.as_mut() => true,
                    () = tokio::time::sleep(IDLE_POLL) => false,
                };
            }
            // One step at the fallback poll (it records the lag); count again from now.
            *gated_since = Some(tokio::time::Instant::now());
            gated_step = true;
        } else {
            *gated_since = None;
        }
        let (outcome, deferred) = match self.step_inner(shutdown.as_mut()).await {
            Ok(done) => done,
            Err(error) => {
                tracing::error!(consumer = self.spec.name, %error, "consumer step failed; retrying");
                return pause(None, shutdown.as_mut()).await;
            }
        };
        if gated_step {
            return outcome.status == RunStatus::Interrupted;
        }
        match outcome.status {
            RunStatus::Interrupted => true,
            RunStatus::More => {
                tokio::select! {
                    biased;
                    () = shutdown.as_mut() => true,
                    () = std::future::ready(()) => false,
                }
            }
            RunStatus::Blocked => wait_for_wake_or_second(notify, shutdown.as_mut()).await,
            RunStatus::CaughtUp if deferred => {
                wait_for_wake_or_second(notify, shutdown.as_mut()).await
            }
            RunStatus::CaughtUp => {
                wait_caught_up(
                    notify,
                    wake,
                    outcome.cursor.saturating_add(LAG_STEP),
                    last_head_trigger,
                    self.fallback,
                    shutdown.as_mut(),
                )
                .await
            }
        }
    }
}

/// Waits for the consumer's wake, one second or the shutdown; `true` on shutdown.
async fn wait_for_wake_or_second<S: Future<Output = ()>>(
    notify: &Notify,
    mut shutdown: Pin<&mut S>,
) -> bool {
    tokio::select! {
        () = shutdown.as_mut() => true,
        () = notify.notified() => false,
        () = tokio::time::sleep(IDLE_POLL) => false,
    }
}

/// A caught-up consumer's wait: its wake, the head reaching `target` with a value above
/// `last_head_trigger`, the fallback poll or the shutdown (`true`). The head value that fires
/// the rule is stored in `last_head_trigger`, so a head the database no longer has (it never
/// goes down; retention can remove the newest events) fires once, not on every wait. A closed
/// head watch stops being a source.
async fn wait_caught_up<S: Future<Output = ()>>(
    notify: &Notify,
    wake: &mut Option<watch::Receiver<i64>>,
    target: i64,
    last_head_trigger: &mut i64,
    fallback: Duration,
    mut shutdown: Pin<&mut S>,
) -> bool {
    enum Ev {
        Stop,
        Woken,
        Fallback,
        Head(bool),
    }
    let fallback = tokio::time::sleep(fallback);
    tokio::pin!(fallback);
    loop {
        if let Some(rx) = wake.as_mut() {
            let head = *rx.borrow_and_update();
            if head >= target && head > *last_head_trigger {
                *last_head_trigger = head;
                return false;
            }
        }
        let event = tokio::select! {
            () = shutdown.as_mut() => Ev::Stop,
            () = notify.notified() => Ev::Woken,
            () = &mut fallback => Ev::Fallback,
            open = async {
                match wake.as_mut() {
                    Some(rx) => rx.changed().await.is_ok(),
                    None => std::future::pending().await,
                }
            } => Ev::Head(open),
        };
        match event {
            Ev::Stop => return true,
            Ev::Woken | Ev::Fallback => return false,
            Ev::Head(true) => {}
            Ev::Head(false) => *wake = None,
        }
    }
}

/// Waits for a wake-up (when given), one second or the shutdown; `true` on shutdown.
async fn pause<S: Future<Output = ()>>(
    wake: Option<&mut watch::Receiver<i64>>,
    mut shutdown: Pin<&mut S>,
) -> bool {
    match wake {
        Some(rx) => tokio::select! {
            () = shutdown.as_mut() => true,
            () = tokio::time::sleep(IDLE_POLL) => false,
            // A closed channel resolves at once; the sleep above then paces the next loop.
            changed = rx.changed() => {
                if changed.is_err() {
                    tokio::select! {
                        () = shutdown.as_mut() => return true,
                        () = tokio::time::sleep(IDLE_POLL) => {}
                    }
                }
                false
            }
        },
        None => tokio::select! {
            () = shutdown.as_mut() => true,
            () = tokio::time::sleep(IDLE_POLL) => false,
        },
    }
}

/// `UPDATE … WHERE last_feed_seq = old AND state = 'active'`; `true` when the row moved.
async fn cas(tx: &mut Tx, name: &str, old: i64, new: i64) -> Result<bool, EventsError> {
    let done = sqlx::query!(
        "UPDATE events.consumer SET last_feed_seq = $3, updated_at = now() \
         WHERE name = $1 AND last_feed_seq = $2 AND state = 'active'",
        name,
        old,
        new
    )
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(done == 1)
}
