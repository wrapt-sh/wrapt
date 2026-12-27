//! Channel streams (ADR-0005 "Streams", AG6a G1): `channel:<kind>:<ref>/<stream>` topics that
//! modules register, and the producer handle that publishes into them.
//!
//! # Registering a stream
//!
//! A module registers each stream of a kind separately ([`RealtimeBuilder::stream`]), so one
//! kind can mix semantics: `thread/output` is [`StreamMode::Persisted`] (the module writes the
//! chunk to its own tables first, with a dense, increasing offset, then publishes it) and
//! `thread/delta` is [`StreamMode::Ephemeral`] (never stored, coalesced, last value kept; deltas accumulate through a merge hook).
//! Every stream has a [`ChannelAuthorizer`]; a persisted one has a [`StreamSource`].
//!
//! [`RealtimeBuilder::stream`]: crate::RealtimeBuilder::stream
//!
//! # Offsets
//!
//! A subscription `from: F` asks for chunks with offset `>= F` (inclusive, like the wire
//! protocol says); without `from` a persisted subscription starts after the current
//! [`StreamSource::head`]. Offsets of a persisted stream should be dense (`n`, `n + 1`, ...): a
//! live chunk above the next expected offset is a hole, which the hub fills from the source
//! before it delivers that chunk (it never delivers out of order and never loses a chunk).
//!
//! # Producing
//!
//! [`Streams`] (from [`Realtime::streams`](crate::Realtime::streams)) publishes over the
//! cross-instance broadcaster, so a chunk reaches the subscribers of every instance:
//! [`Streams::publish`] and [`Streams::publish_now`] for persisted streams,
//! [`Streams::publish_ephemeral`] for ephemeral ones.
//!
//! A chunk whose JSON exceeds [`POINTER_ABOVE_BYTES`] reaches clients as a pointer
//! `{"channel", "offset", "len"}`; the module serves the content over REST.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::Value;
use wrapt_core::Ctx;
use wrapt_core::principal::Principal;
use wrapt_core::time::Clock;
use wrapt_db::Db;

use crate::authorize::{AuthorizeMode, AuthzError, Decision, SubscriptionAuthorizer};
use crate::broadcast::{BroadcastMessage, Broadcaster, MAX_PAYLOAD_BYTES, PublishError};
use crate::hub::SubId;
use crate::protocol::ErrorCode;
use crate::topic::Topic;

/// Chunks whose JSON is longer than this go to clients as a pointer.
pub const POINTER_ABOVE_BYTES: usize = MAX_PAYLOAD_BYTES;

/// A `channel:` topic taken apart: `channel:<kind>:<reference>[/<stream>]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ChannelTopic {
    /// The channel kind (`thread`).
    pub kind: String,
    /// What the channel belongs to (`TH-4`, `L-3/run-42`).
    pub reference: String,
    /// The stream within the kind (`output`); the last `/` segment.
    pub stream: Option<String>,
}

impl ChannelTopic {
    /// A channel of `kind` for `reference` with `stream`.
    #[must_use]
    pub fn new(kind: &str, reference: &str, stream: Option<&str>) -> Self {
        Self {
            kind: kind.to_owned(),
            reference: reference.to_owned(),
            stream: stream.map(str::to_owned),
        }
    }

    /// The channel of a parsed topic; `None` for other topic kinds.
    #[must_use]
    pub fn from_topic(topic: &Topic) -> Option<Self> {
        match topic {
            Topic::Channel {
                kind,
                reference,
                stream,
            } => Some(Self {
                kind: kind.clone(),
                reference: reference.clone(),
                stream: stream.clone(),
            }),
            _ => None,
        }
    }

    /// The stream name, `""` when the channel has none.
    #[must_use]
    pub fn stream_name(&self) -> &str {
        self.stream.as_deref().unwrap_or("")
    }
}

impl fmt::Display for ChannelTopic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.stream {
            Some(s) => write!(f, "channel:{}:{}/{}", self.kind, self.reference, s),
            None => write!(f, "channel:{}:{}", self.kind, self.reference),
        }
    }
}

impl FromStr for ChannelTopic {
    type Err = crate::error::TopicError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let topic = Topic::parse(s)?;
        Self::from_topic(&topic).ok_or_else(|| crate::error::TopicError::Malformed(s.to_owned()))
    }
}

/// One piece of a persisted stream.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    /// The position in the stream.
    pub offset: u64,
    /// The payload.
    pub data: Value,
}

impl Chunk {
    /// A chunk at `offset`.
    #[must_use]
    pub fn new(offset: u64, data: Value) -> Self {
        Self { offset, data }
    }
}

/// Why a [`StreamSource`] could not answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StreamError {
    /// The source cannot serve offsets below `first_available` any more (pruned, expired).
    /// The hub sends a `gap` for the range it asked for and continues from `first_available`.
    #[error("offsets below {first_available} cannot be served")]
    NotServable {
        /// The lowest offset the source can still serve.
        first_available: u64,
    },
    /// A transient failure; the hub retries at its next reconciliation.
    #[error("the stream source is unavailable: {0}")]
    Unavailable(String),
}

/// The module's side of a persisted stream: its own tables. The hub calls it with a system
/// context after the channel authorizer allowed the subscription.
pub trait StreamSource: Send + Sync {
    /// Chunks of `channel` with offset `>= from`, ascending, at most `limit`. A page shorter
    /// than `limit` means the source has nothing more right now.
    fn replay<'a>(
        &'a self,
        cx: &'a Ctx,
        channel: &'a ChannelTopic,
        from: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Chunk>, StreamError>>;

    /// The highest committed offset of `channel` (`0` when it has none). The hub compares it
    /// with what it delivered every couple of seconds, so a chunk that was committed but never
    /// published (or whose notification was lost) is delayed, never lost.
    fn head<'a>(
        &'a self,
        cx: &'a Ctx,
        channel: &'a ChannelTopic,
    ) -> BoxFuture<'a, Result<u64, StreamError>>;
}

/// Decides who may subscribe to a stream. Called for a new subscription and again for every
/// subscription after the principal changed.
pub trait ChannelAuthorizer: Send + Sync {
    /// `Ok(true)` allows, `Ok(false)` answers `forbidden` (nothing is sent on the channel).
    ///
    /// # Errors
    /// [`AuthzError::Unavailable`] when it cannot decide now (the connection closes `1013`).
    fn authorize<'a>(
        &'a self,
        principal: &'a Principal,
        channel: &'a ChannelTopic,
        mode: AuthorizeMode,
    ) -> BoxFuture<'a, Result<bool, AuthzError>>;
}

/// Merges `next` into `pending` (the last value still waiting to be sent on a channel) and
/// returns `true` when it did; `false` leaves `pending` untouched and `next` is queued after it.
///
/// A hook must be pure and cheap: it runs under the producer's lock. It must only merge values
/// whose concatenation means the same as sending them one after the other (for example the
/// incremental text of one message).
pub type EphemeralMerge = Arc<dyn Fn(&mut Value, &Value) -> bool + Send + Sync>;

/// What a stream is.
#[derive(Clone)]
pub enum StreamMode {
    /// Written by the module first, replayable with `from`, ordered by offset.
    Persisted(Arc<dyn StreamSource>),
    /// Never stored or replayed. The producer coalesces to `max_rate_per_sec` per channel and
    /// every instance keeps the last value for `keep_last`, which a late subscriber receives.
    Ephemeral {
        /// At most this many chunks a second per channel leave the producer.
        max_rate_per_sec: u32,
        /// How long the last value stays available to new subscribers.
        keep_last: Duration,
        /// Without a hook a value waiting for the rate limit is replaced by the next one.
        /// With a hook the producer accumulates: the pending values form an ordered list, a
        /// new value is merged into the last one when the hook says so (and the merged value
        /// still fits [`POINTER_ABOVE_BYTES`]), else appended, and every entry is delivered in
        /// order, each with its own offset. Use it for incremental streams (text deltas) where
        /// dropping a value loses data.
        merge: Option<EphemeralMerge>,
    },
}

impl fmt::Debug for StreamMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Persisted(_) => f.write_str("Persisted"),
            Self::Ephemeral {
                max_rate_per_sec,
                keep_last,
                merge,
            } => f
                .debug_struct("Ephemeral")
                .field("max_rate_per_sec", max_rate_per_sec)
                .field("keep_last", keep_last)
                .field("merge", &merge.is_some())
                .finish(),
        }
    }
}

/// A registered stream.
#[derive(Clone)]
pub struct StreamSpec {
    pub(crate) mode: StreamMode,
    pub(crate) authorizer: Arc<dyn ChannelAuthorizer>,
}

impl fmt::Debug for StreamSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamSpec")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

/// Why a stream registration was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StreamRegistryError {
    /// The kind and stream are registered twice.
    #[error("stream `{kind}/{stream}` is registered twice")]
    Duplicate {
        /// The kind.
        kind: String,
        /// The stream.
        stream: String,
    },
    /// A name is empty or contains `:` or `/`.
    #[error("`{0}` is not a valid kind or stream name")]
    BadName(String),
    /// An ephemeral stream with a rate of zero.
    #[error("stream `{kind}/{stream}` has a rate of zero")]
    ZeroRate {
        /// The kind.
        kind: String,
        /// The stream.
        stream: String,
    },
}

/// The registered streams, by kind and stream name.
#[derive(Debug, Default)]
pub struct StreamRegistry {
    specs: HashMap<(String, String), StreamSpec>,
}

impl StreamRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `stream` of `kind`. Use `""` as the stream for channels without one
    /// (`channel:operation:<id>`).
    ///
    /// # Errors
    /// [`StreamRegistryError`].
    pub fn register(
        &mut self,
        kind: &str,
        stream: &str,
        mode: StreamMode,
        authorizer: Arc<dyn ChannelAuthorizer>,
    ) -> Result<(), StreamRegistryError> {
        let bad = |s: &str| s.contains([':', '/']);
        if kind.is_empty() || bad(kind) || bad(stream) {
            return Err(StreamRegistryError::BadName(format!("{kind}/{stream}")));
        }
        if matches!(
            mode,
            StreamMode::Ephemeral {
                max_rate_per_sec: 0,
                ..
            }
        ) {
            return Err(StreamRegistryError::ZeroRate {
                kind: kind.to_owned(),
                stream: stream.to_owned(),
            });
        }
        let key = (kind.to_owned(), stream.to_owned());
        if self.specs.contains_key(&key) {
            return Err(StreamRegistryError::Duplicate {
                kind: key.0,
                stream: key.1,
            });
        }
        self.specs.insert(key, StreamSpec { mode, authorizer });
        Ok(())
    }

    pub(crate) fn get(&self, channel: &ChannelTopic) -> Option<&StreamSpec> {
        self.specs
            .get(&(channel.kind.clone(), channel.stream_name().to_owned()))
    }

    /// Whether anything is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }
}

// ------------------------------------------------------------------------ authorization

/// A [`SubscriptionAuthorizer`] that answers channel topics from the stream registry and
/// leaves every other topic to `inner`: an unregistered kind or stream is `unsupported`, a
/// refusal is `forbidden`.
pub struct StreamAuthorizer {
    inner: Arc<dyn SubscriptionAuthorizer>,
    streams: Arc<StreamRegistry>,
}

impl fmt::Debug for StreamAuthorizer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamAuthorizer").finish_non_exhaustive()
    }
}

impl StreamAuthorizer {
    /// Wraps `inner`.
    #[must_use]
    pub fn new(inner: Arc<dyn SubscriptionAuthorizer>, streams: Arc<StreamRegistry>) -> Self {
        Self { inner, streams }
    }

    async fn decide(
        &self,
        principal: &Principal,
        topics: &[(SubId, Topic)],
        mode: AuthorizeMode,
    ) -> Result<Vec<Decision>, AuthzError> {
        let mut out: Vec<Option<Decision>> = vec![None; topics.len()];
        let mut rest: Vec<(usize, (SubId, Topic))> = Vec::new();
        for (i, entry) in topics.iter().enumerate() {
            let Some(channel) = ChannelTopic::from_topic(&entry.1) else {
                rest.push((i, entry.clone()));
                continue;
            };
            out[i] = Some(match self.streams.get(&channel) {
                None => Decision::Reject {
                    code: ErrorCode::Unsupported,
                    message: None,
                },
                Some(spec) => match spec.authorizer.authorize(principal, &channel, mode).await? {
                    true => Decision::Allow,
                    false => Decision::Reject {
                        code: ErrorCode::Forbidden,
                        message: None,
                    },
                },
            });
        }
        if !rest.is_empty() {
            let batch: Vec<(SubId, Topic)> = rest.iter().map(|(_, e)| e.clone()).collect();
            let decisions = self.inner.authorize(principal, &batch, mode).await?;
            if decisions.len() != batch.len() {
                return Err(AuthzError::Unavailable(
                    "the authorizer answered a different number of topics".to_owned(),
                ));
            }
            for ((i, _), decision) in rest.into_iter().zip(decisions) {
                out[i] = Some(decision);
            }
        }
        Ok(out
            .into_iter()
            .map(|d| {
                d.unwrap_or(Decision::Reject {
                    code: ErrorCode::InvalidTopic,
                    message: None,
                })
            })
            .collect())
    }
}

impl SubscriptionAuthorizer for StreamAuthorizer {
    fn authorize<'a>(
        &'a self,
        principal: &'a Principal,
        topics: &'a [(SubId, Topic)],
        mode: AuthorizeMode,
    ) -> BoxFuture<'a, Result<Vec<Decision>, AuthzError>> {
        Box::pin(self.decide(principal, topics, mode))
    }
}

// ------------------------------------------------------------------------ producing

/// Why [`Streams`] did not publish.
#[derive(Debug, thiserror::Error)]
pub enum StreamsError {
    /// No such stream is registered.
    #[error("channel `{0}` is not a registered stream")]
    NotRegistered(String),
    /// A persisted publish on an ephemeral stream or the other way round.
    #[error("channel `{0}` is not of that mode")]
    WrongMode(String),
    /// An ephemeral chunk is over [`POINTER_ABOVE_BYTES`] (it has no REST fallback).
    #[error("an ephemeral chunk of {0} bytes is over the limit")]
    TooLarge(usize),
    /// The data could not be encoded.
    #[error("the chunk could not be encoded: {0}")]
    Encode(String),
    /// The notification statement failed.
    #[error(transparent)]
    Publish(#[from] PublishError),
}

#[derive(Debug, Default)]
struct EphemeralState {
    last_sent: Option<i128>,
    /// Values waiting for the rate limit, oldest first (one entry unless the stream merges).
    pending: Vec<Value>,
    last_offset: u64,
}

struct StreamsInner {
    registry: Arc<StreamRegistry>,
    broadcaster: Arc<dyn Broadcaster>,
    clock: Arc<dyn Clock>,
    ephemeral: Mutex<HashMap<String, EphemeralState>>,
}

/// The producer handle: publishes chunks to the subscribers on every instance. Cheap to
/// clone.
#[derive(Clone)]
pub struct Streams {
    inner: Arc<StreamsInner>,
}

impl fmt::Debug for Streams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Streams").finish_non_exhaustive()
    }
}

const NANOS: i128 = 1_000_000_000;

impl Streams {
    /// A producer handle publishing through `broadcaster` (the realtime handle makes one; tests
    /// build their own).
    #[must_use]
    pub fn new(
        registry: Arc<StreamRegistry>,
        broadcaster: Arc<dyn Broadcaster>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            inner: Arc::new(StreamsInner {
                registry,
                broadcaster,
                clock,
                ephemeral: Mutex::new(HashMap::new()),
            }),
        }
    }

    fn ephemeral_states(&self) -> MutexGuard<'_, HashMap<String, EphemeralState>> {
        self.inner
            .ephemeral
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn persisted_message(
        &self,
        channel: &ChannelTopic,
        offset: u64,
        data: &Value,
    ) -> Result<BroadcastMessage, StreamsError> {
        match self.inner.registry.get(channel) {
            None => return Err(StreamsError::NotRegistered(channel.to_string())),
            Some(spec) if !matches!(spec.mode, StreamMode::Persisted(_)) => {
                return Err(StreamsError::WrongMode(channel.to_string()));
            }
            Some(_) => {}
        }
        let len = serde_json::to_vec(data)
            .map_err(|e| StreamsError::Encode(e.to_string()))?
            .len();
        let channel_text = channel.to_string();
        let inline = BroadcastMessage::Chunk {
            channel: channel_text.clone(),
            offset,
            data: Some(data.clone()),
            len: None,
        };
        let fits = len <= POINTER_ABOVE_BYTES
            && serde_json::to_string(&inline).is_ok_and(|t| t.len() <= MAX_PAYLOAD_BYTES);
        Ok(if fits {
            inline
        } else {
            BroadcastMessage::Chunk {
                channel: channel_text,
                offset,
                data: None,
                len: Some(len as u64),
            }
        })
    }

    /// Publishes a chunk of a persisted stream that the module has committed at `offset`.
    /// Never blocks; the notification goes out with the broadcaster's next batch. If it is
    /// lost, the head reconciliation delivers the chunk later.
    ///
    /// # Errors
    /// [`StreamsError`] for an unregistered or ephemeral channel.
    pub fn publish(
        &self,
        channel: &ChannelTopic,
        offset: u64,
        data: &Value,
    ) -> Result<(), StreamsError> {
        let message = self.persisted_message(channel, offset, data)?;
        self.inner.broadcaster.publish(message);
        Ok(())
    }

    /// Like [`publish`](Self::publish), but returns after Postgres has accepted the
    /// notification (`wrapt_realtime::broadcast::publish_now`). Never call it inside a
    /// domain transaction: publish after the commit.
    ///
    /// # Errors
    /// [`StreamsError`].
    pub async fn publish_now(
        &self,
        db: &Db,
        channel: &ChannelTopic,
        offset: u64,
        data: &Value,
    ) -> Result<(), StreamsError> {
        let message = self.persisted_message(channel, offset, data)?;
        crate::broadcast::publish_now(db, &[message]).await?;
        Ok(())
    }

    fn ephemeral_spec(
        &self,
        channel: &ChannelTopic,
    ) -> Result<(u32, Option<EphemeralMerge>), StreamsError> {
        match self.inner.registry.get(channel) {
            None => Err(StreamsError::NotRegistered(channel.to_string())),
            Some(StreamSpec {
                mode:
                    StreamMode::Ephemeral {
                        max_rate_per_sec,
                        merge,
                        ..
                    },
                ..
            }) => Ok((*max_rate_per_sec, merge.clone())),
            Some(_) => Err(StreamsError::WrongMode(channel.to_string())),
        }
    }

    /// Queues `data` after the values still waiting: merged into the last one when the
    /// stream's hook says so and the result still fits, else appended. Without a hook the
    /// value replaces whatever waits.
    fn queue_pending(pending: &mut Vec<Value>, data: Value, merge: Option<&EphemeralMerge>) {
        let Some(merge) = merge else {
            pending.clear();
            pending.push(data);
            return;
        };
        if let Some(last) = pending.last_mut() {
            let mut candidate = last.clone();
            let fits =
                |v: &Value| serde_json::to_vec(v).is_ok_and(|b| b.len() <= POINTER_ABOVE_BYTES);
            if merge(&mut candidate, &data) && fits(&candidate) {
                *last = candidate;
                return;
            }
        }
        pending.push(data);
    }

    /// Publishes a value of an ephemeral stream, coalesced to the stream's rate: when the
    /// last chunk of the channel went out less than `1 / max_rate_per_sec` ago, `data` waits
    /// and goes out from [`flush_due`](Self::flush_due) (the realtime background task calls it
    /// every few milliseconds). A stream without a merge hook keeps only the newest waiting
    /// value; a stream with one accumulates (see [`StreamMode::Ephemeral`]).
    ///
    /// # Errors
    /// [`StreamsError`].
    pub fn publish_ephemeral(
        &self,
        channel: &ChannelTopic,
        data: Value,
    ) -> Result<(), StreamsError> {
        let (rate, merge) = self.ephemeral_spec(channel)?;
        let len = serde_json::to_vec(&data)
            .map_err(|e| StreamsError::Encode(e.to_string()))?
            .len();
        if len > POINTER_ABOVE_BYTES {
            return Err(StreamsError::TooLarge(len));
        }
        let now = self.inner.clock.now().as_nanosecond();
        let interval = NANOS / i128::from(rate);
        let key = channel.to_string();
        let send: Vec<(u64, Value)> = {
            let mut states = self.ephemeral_states();
            let state = states.entry(key.clone()).or_default();
            Self::queue_pending(&mut state.pending, data, merge.as_ref());
            if state.last_sent.is_none_or(|at| now - at >= interval) {
                state.last_sent = Some(now);
                std::mem::take(&mut state.pending)
                    .into_iter()
                    .map(|v| (Self::next_offset(state, now), v))
                    .collect()
            } else {
                Vec::new()
            }
        };
        for (offset, data) in send {
            self.send_ephemeral(&key, offset, data);
        }
        Ok(())
    }

    /// Sends the coalesced values that are due, in order. Returns how many channels sent.
    pub fn flush_due(&self) -> usize {
        let now = self.inner.clock.now().as_nanosecond();
        let mut due: Vec<(String, u64, Value)> = Vec::new();
        let mut channels = 0;
        {
            let mut states = self.ephemeral_states();
            for (key, state) in states.iter_mut() {
                if state.pending.is_empty() {
                    continue;
                }
                let Ok(channel) = key.parse::<ChannelTopic>() else {
                    continue;
                };
                let Ok((rate, _)) = self.ephemeral_spec(&channel) else {
                    continue;
                };
                let interval = NANOS / i128::from(rate);
                if state.last_sent.is_none_or(|at| now - at >= interval) {
                    state.last_sent = Some(now);
                    channels += 1;
                    for data in std::mem::take(&mut state.pending) {
                        due.push((key.clone(), Self::next_offset(state, now), data));
                    }
                }
            }
            // forget channels that were quiet for a long time
            states.retain(|_, s| {
                !s.pending.is_empty() || s.last_sent.is_some_and(|at| now - at < 600 * NANOS)
            });
        }
        for (key, offset, data) in due {
            self.send_ephemeral(&key, offset, data);
        }
        channels
    }

    /// Ephemeral offsets are strictly increasing per channel and follow the clock, so they
    /// stay ordered across a producer restart.
    fn next_offset(state: &mut EphemeralState, now_nanos: i128) -> u64 {
        let micros = u64::try_from((now_nanos / 1_000).max(0)).unwrap_or(0);
        state.last_offset = micros.max(state.last_offset + 1);
        state.last_offset
    }

    fn send_ephemeral(&self, channel: &str, offset: u64, data: Value) {
        self.inner.broadcaster.publish(BroadcastMessage::Chunk {
            channel: channel.to_owned(),
            offset,
            data: Some(data),
            len: None,
        });
    }
}

/// The payload of a chunk as the hub receives it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Payload {
    Data(Value),
    /// Too large to travel; the client fetches it over REST.
    Pointer(u64),
}

impl Payload {
    pub(crate) fn from_message(data: Option<Value>, len: Option<u64>) -> Option<Self> {
        match (data, len) {
            (Some(v), _) => Some(Self::Data(v)),
            (None, Some(len)) => Some(Self::Pointer(len)),
            (None, None) => None,
        }
    }

    /// What the `chunk` frame carries.
    pub(crate) fn wire(&self, channel: &str, offset: u64) -> Value {
        let pointer =
            |len: u64| serde_json::json!({"channel": channel, "offset": offset, "len": len});
        match self {
            Self::Pointer(len) => pointer(*len),
            Self::Data(v) => match serde_json::to_vec(v) {
                Ok(bytes) if bytes.len() > POINTER_ABOVE_BYTES => pointer(bytes.len() as u64),
                _ => v.clone(),
            },
        }
    }
}

/// Whether the serialized `Chunk` this process sends fits one notification; exposed for tests.
#[doc(hidden)]
#[must_use]
pub fn fits_inline(data: &Value) -> bool {
    serde_json::to_vec(data).is_ok_and(|b| b.len() <= POINTER_ABOVE_BYTES)
}
