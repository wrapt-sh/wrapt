//! The application cache of shaped responses (plan DT4 D16): a `moka` future cache per server
//! instance, at most 64 MB by weight, keyed by a SHA-256 of the normalised query, the resolved
//! metric versions, the caller's effective data classes and the minute-rounded bounds. A new
//! metric version changes the key, which is ADR-0065's invalidation. Entries expire on their own
//! schedule: a minute when the range includes today, six hours for a closed range, a quarter of
//! an hour for an evaluation.
//!
//! The cache holds the response as JSON text (its weight is the text's length) and deserializes
//! it on a hit; a hit therefore carries the `query_id` of the query that produced it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use moka::Expiry;
use moka::future::Cache;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};
use wrapt_core::Timestamp;
use wrapt_core::principal::DataClassSet;

/// The cache's capacity in bytes of cached JSON.
pub const MAX_WEIGHT: u64 = 64 * 1024 * 1024;

/// TTL of a series whose range includes today.
pub const TTL_TODAY: Duration = Duration::from_secs(60);
/// TTL of a series over a closed range.
pub const TTL_CLOSED: Duration = Duration::from_secs(6 * 3600);
/// TTL of an experiment evaluation.
pub const TTL_EVALUATION: Duration = Duration::from_secs(15 * 60);

/// What a cached response is, for its TTL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A metric series or an ad hoc query.
    Series,
    /// An experiment evaluation.
    Evaluation,
}

/// The time to live of a response: `range_end` is the exclusive end of the queried range.
#[must_use]
pub fn ttl(kind: Kind, range_end: Timestamp, now: Timestamp) -> Duration {
    match kind {
        Kind::Evaluation => TTL_EVALUATION,
        Kind::Series => {
            let day_ms = 86_400_000_i64;
            let now_ms = now.as_jiff().as_millisecond();
            let today_start = now_ms - now_ms.rem_euclid(day_ms);
            let end_ms = range_end.as_jiff().as_millisecond();
            // A range that ends at the floored "now" (a minute-bounded `last`) is live even when
            // that instant is the start of today.
            let live_ms = i64::try_from(TTL_TODAY.as_millis()).unwrap_or(60_000);
            if end_ms > today_start || end_ms >= now_ms - live_ms {
                TTL_TODAY
            } else {
                TTL_CLOSED
            }
        }
    }
}

/// Everything a cached response depends on.
#[derive(Debug, Clone)]
pub struct KeyParts<'a> {
    /// What is queried (`metric`, `trend`, `evaluate`, ...).
    pub kind: &'a str,
    /// The normalised query with its range resolved (the metric key included).
    pub query: &'a Value,
    /// The metrics read and the versions they resolved to.
    pub versions: &'a [(String, u32)],
    /// The caller's effective data classes.
    pub classes: DataClassSet,
    /// Inclusive start, the exact resolved bound (milliseconds, not rounded). Relative ranges are
    /// minute-stable because `resolve_range` floors `now` to the minute.
    pub from: Timestamp,
    /// Exclusive end, the exact resolved bound (milliseconds, not rounded).
    pub to: Timestamp,
}

/// A cache key.
pub type CacheKey = [u8; 32];

/// The SHA-256 key of `parts`.
#[must_use]
pub fn key(parts: &KeyParts<'_>) -> CacheKey {
    let classes: Vec<&str> = parts
        .classes
        .iter()
        .map(wrapt_core::principal::DataClass::as_str)
        .collect();
    let body = serde_json::json!({
        "kind": parts.kind,
        "query": parts.query,
        "versions": parts.versions,
        "classes": classes,
        "from": parts.from.as_jiff().as_millisecond(),
        "to": parts.to.as_jiff().as_millisecond(),
    });
    Sha256::digest(body.to_string().as_bytes()).into()
}

#[derive(Clone)]
struct Entry {
    json: Arc<str>,
    ttl: Duration,
}

struct PerEntry;

impl Expiry<CacheKey, Entry> for PerEntry {
    fn expire_after_create(
        &self,
        _key: &CacheKey,
        value: &Entry,
        _created: Instant,
    ) -> Option<Duration> {
        Some(value.ttl)
    }

    fn expire_after_update(
        &self,
        _key: &CacheKey,
        value: &Entry,
        _updated: Instant,
        _remaining: Option<Duration>,
    ) -> Option<Duration> {
        Some(value.ttl)
    }
}

/// The response cache.
#[derive(Clone)]
pub struct ResponseCache {
    inner: Cache<CacheKey, Entry>,
}

impl ResponseCache {
    /// A cache of at most `max_weight` bytes.
    #[must_use]
    pub fn new(max_weight: u64) -> Self {
        let inner = Cache::builder()
            .max_capacity(max_weight)
            .weigher(|_key: &CacheKey, entry: &Entry| {
                u32::try_from(entry.json.len()).unwrap_or(u32::MAX)
            })
            .expire_after(PerEntry)
            .build();
        Self { inner }
    }

    /// The cached response, if there is a live one.
    pub async fn get<T: DeserializeOwned>(&self, key: &CacheKey) -> Option<T> {
        let entry = self.inner.get(key).await?;
        serde_json::from_str(&entry.json).ok()
    }

    /// Stores a response for `ttl`.
    pub async fn put<T: Serialize>(&self, key: CacheKey, value: &T, ttl: Duration) {
        let Ok(json) = serde_json::to_string(value) else {
            return;
        };
        self.inner
            .insert(
                key,
                Entry {
                    json: json.into(),
                    ttl,
                },
            )
            .await;
    }
}

impl std::fmt::Debug for ResponseCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponseCache").finish_non_exhaustive()
    }
}
