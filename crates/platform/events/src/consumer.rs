//! Consumer types (ADR-0006, plan D9): the spec a module registers and the handler trait. The
//! runtime that runs them arrives with the consumer runner.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_db::Db;

use crate::envelope::{Event, EventId};
use crate::registry::Events;

/// Which events a consumer receives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventFilter {
    /// Every event.
    All,
    /// Events of these types.
    Types(Vec<&'static str>),
    /// Events of these modules.
    Modules(Vec<&'static str>),
}

/// What happens when a handler keeps failing for one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnFailure {
    /// Write a dead letter and go on with the next event.
    Park,
    /// Stop the consumer at that event until someone unblocks it.
    Block,
}

/// Where a consumer without a cursor starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartFrom {
    /// At the oldest event still in the log.
    Beginning,
    /// After the newest published event.
    Head,
}

/// Retry delays: `initial`, doubling up to `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    /// The first delay.
    pub initial: Duration,
    /// The longest delay.
    pub max: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(30),
        }
    }
}

impl Backoff {
    /// The delay before retry number `attempt` (1 is the first retry): doubles from `initial`,
    /// never above `max`.
    #[must_use]
    pub fn delay(&self, attempt: u32) -> Duration {
        let doublings = attempt.saturating_sub(1).min(32);
        self.initial
            .saturating_mul(2u32.saturating_pow(doublings))
            .min(self.max)
    }
}

/// A consumer registered with [`Events::builder`](crate::Events::builder).
#[derive(Clone)]
pub struct ConsumerSpec {
    /// The unique name (`activity`, `audit.domain_writes`, `tasks.inbox`).
    pub name: &'static str,
    /// The events it receives.
    pub filter: EventFilter,
    /// What to do when an event keeps failing.
    pub on_failure: OnFailure,
    /// Attempts before parking or blocking.
    pub max_attempts: u32,
    /// Delays between attempts.
    pub backoff: Backoff,
    /// Where a new consumer starts.
    pub start: StartFrom,
    /// Events read per batch.
    pub batch_size: u32,
    /// Deliver events as stored: no upcasting, so a failing upcaster cannot park them. The
    /// handler sees the stored `schema_version` and payload and `known` tells whether this
    /// binary knows the type and version. For consumers that need only the envelope.
    pub envelope_only: bool,
    /// The handler.
    pub handler: Arc<dyn EventHandler>,
}

impl ConsumerSpec {
    /// A spec with the defaults of plan D9: `Park`, 5 attempts, backoff 1 s doubling to 30 s,
    /// start at the beginning, batches of 200.
    #[must_use]
    pub fn new(name: &'static str, filter: EventFilter, handler: Arc<dyn EventHandler>) -> Self {
        Self {
            name,
            filter,
            on_failure: OnFailure::Park,
            max_attempts: 5,
            backoff: Backoff::default(),
            start: StartFrom::Beginning,
            batch_size: 200,
            envelope_only: false,
            handler,
        }
    }

    /// Sets what happens when an event keeps failing.
    #[must_use]
    pub const fn on_failure(mut self, on_failure: OnFailure) -> Self {
        self.on_failure = on_failure;
        self
    }

    /// Sets where a new consumer starts.
    #[must_use]
    pub const fn start(mut self, start: StartFrom) -> Self {
        self.start = start;
        self
    }

    /// Sets the number of attempts.
    #[must_use]
    pub const fn max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts;
        self
    }

    /// Sets the retry delays.
    #[must_use]
    pub const fn backoff(mut self, backoff: Backoff) -> Self {
        self.backoff = backoff;
        self
    }

    /// Delivers events as stored, never upcast (see [`envelope_only`](Self::envelope_only)).
    #[must_use]
    pub const fn envelope_only(mut self) -> Self {
        self.envelope_only = true;
        self
    }

    /// Sets the batch size.
    #[must_use]
    pub const fn batch_size(mut self, batch_size: u32) -> Self {
        self.batch_size = batch_size;
        self
    }
}

impl std::fmt::Debug for ConsumerSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsumerSpec")
            .field("name", &self.name)
            .field("filter", &self.filter)
            .field("on_failure", &self.on_failure)
            .field("max_attempts", &self.max_attempts)
            .field("backoff", &self.backoff)
            .field("start", &self.start)
            .field("batch_size", &self.batch_size)
            .field("envelope_only", &self.envelope_only)
            .finish_non_exhaustive()
    }
}

/// Handles one event at a time. Handlers must be idempotent or use
/// [`dedupe`](crate::dedupe): delivery is at least once.
pub trait EventHandler: Send + Sync {
    /// Handles `event`, upcast to the newest version this binary knows.
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>>;
}

/// What a handler gets besides the event.
#[derive(Debug, Clone)]
pub struct HandlerCtx {
    db: Db,
    ctx: Ctx,
    consumer: String,
    attempt: u32,
    causation_id: EventId,
    events: Events,
}

impl HandlerCtx {
    /// Builds the context for one delivery. `base` carries the consumer's system actor; the
    /// correlation id becomes the event's, so what the handler causes groups with the action.
    pub(crate) fn new(
        events: &Events,
        db: Db,
        base: &Ctx,
        event: &Event,
        consumer: &str,
        attempt: u32,
    ) -> Self {
        let ctx = Ctx::builder(
            base.actor().clone(),
            base.principal().clone(),
            base.clock().clone(),
        )
        .correlation_id(event.correlation_id)
        .build()
        .unwrap_or_else(|_| unreachable!("the actor and the principal come from one context"));
        Self {
            db,
            ctx,
            consumer: consumer.to_owned(),
            attempt,
            causation_id: event.id,
            events: events.clone(),
        }
    }

    /// The registry the delivering runner belongs to (describers, specs, the notifier).
    pub(crate) fn events(&self) -> &Events {
        &self.events
    }

    /// The database.
    #[must_use]
    pub fn db(&self) -> &Db {
        &self.db
    }

    /// The request context: the consumer's actor and the event's correlation id.
    #[must_use]
    pub fn ctx(&self) -> &Ctx {
        &self.ctx
    }

    /// The consumer's name.
    #[must_use]
    pub fn consumer(&self) -> &str {
        &self.consumer
    }

    /// The attempt number, starting at 1.
    #[must_use]
    pub const fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The id to pass as `causation_id` to events the handler emits (the event's own id).
    #[must_use]
    pub const fn causation_id(&self) -> EventId {
        self.causation_id
    }
}

/// Why a handler failed. Messages must not contain payload values.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HandlerError {
    /// A temporary failure; retried with backoff.
    #[error("retryable: {0}")]
    Retryable(String),
    /// A failure retrying cannot fix (an undecodable payload); no retries.
    #[error("permanent: {0}")]
    Permanent(String),
    /// The event's type or version is unknown to this binary (plan D6); never retried.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// The consumer cannot work right now for a reason that is not the event's (a neighbour
    /// plugin is not enabled, a plugin purge holds a fence): the event is neither failed nor
    /// parked. No attempt is counted, the cursor stays before the event, the batch ends and the
    /// event is offered again at the next poll.
    #[error("deferred: {0}")]
    Defer(String),
}

impl HandlerError {
    /// Classifies a failure of a platform consumer's own work: a data exception (SQLSTATE class
    /// 22, such as a value the database cannot store) will not heal by retrying, so it is
    /// permanent; anything else is retried.
    pub(crate) fn from_events_error(error: &crate::error::EventsError) -> Self {
        use crate::error::EventsError;
        if let EventsError::Db(wrapt_db::DbError::Internal {
            sqlstate: Some(code),
            ..
        }) = error
            && code.starts_with("22")
        {
            return Self::Permanent(error.to_string());
        }
        Self::Retryable(error.to_string())
    }

    /// A retryable failure.
    #[must_use]
    pub fn retryable(message: impl Into<String>) -> Self {
        Self::Retryable(message.into())
    }

    /// Defers the event: see [`HandlerError::Defer`].
    #[must_use]
    pub fn defer(message: impl Into<String>) -> Self {
        Self::Defer(message.into())
    }

    /// A permanent failure.
    #[must_use]
    pub fn permanent(message: impl Into<String>) -> Self {
        Self::Permanent(message.into())
    }

    /// An unsupported event.
    #[must_use]
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::Unsupported(message.into())
    }

    /// Whether the runtime retries after this error.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::Retryable(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Nop;
    impl EventHandler for Nop {
        fn handle<'a>(
            &'a self,
            _cx: &'a HandlerCtx,
            _event: &'a Event,
        ) -> BoxFuture<'a, Result<(), HandlerError>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn the_constructor_applies_the_defaults() {
        let s = ConsumerSpec::new("x.y", EventFilter::All, Arc::new(Nop));
        assert_eq!(s.on_failure, OnFailure::Park);
        assert_eq!(s.max_attempts, 5);
        assert_eq!(s.backoff.initial, Duration::from_secs(1));
        assert_eq!(s.backoff.max, Duration::from_secs(30));
        assert_eq!(s.start, StartFrom::Beginning);
        assert_eq!(s.batch_size, 200);
        let s = s.on_failure(OnFailure::Block).start(StartFrom::Head);
        assert_eq!((s.on_failure, s.start), (OnFailure::Block, StartFrom::Head));
    }

    #[test]
    fn the_backoff_doubles_up_to_the_maximum() {
        let b = Backoff::default();
        let secs: Vec<u64> = (1..=8).map(|n| b.delay(n).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(b.delay(u32::MAX), Duration::from_secs(30));
    }

    #[test]
    fn only_retryable_errors_are_retried() {
        assert!(HandlerError::retryable("x").is_retryable());
        assert!(!HandlerError::permanent("x").is_retryable());
        assert!(!HandlerError::unsupported("x").is_retryable());
    }
}
