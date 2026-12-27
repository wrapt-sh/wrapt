//! The 30-second credential cache (plan D10, ADR-0009).
//!
//! Keyed by the hash of the session id or token, it holds the resolved principal and what is
//! needed to re-check expiry on every hit. Freshness is judged by the injected clock (so tests
//! with a `ManualClock` can prove expiry); moka's own wall-clock TTL only bounds memory.
//!
//! Local invalidation is by user: every eviction takes a number from a counter, and an entry
//! records the counter's value from before its lookup began, so an entry loaded while an
//! eviction happened is already stale when it is stored. Other processes converge within the
//! TTL (ADR-0009: at most 60 s).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use moka::future::Cache;
use uuid::Uuid;
use wrapt_core::id::GrantId;
use wrapt_core::principal::Principal;
use wrapt_core::time::Timestamp;

use crate::authn::SessionInfo;
use crate::secrets::plus;

/// How long an entry may answer lookups.
pub(crate) const TTL_SECS: i64 = 30;
const CAPACITY: u64 = 10_000;

/// What a lookup resolved to.
#[derive(Debug, Clone)]
pub(crate) enum Resolved {
    Session {
        principal: Arc<Principal>,
        info: SessionInfo,
    },
    Pat {
        principal: Arc<Principal>,
        token_id: Uuid,
    },
    ServiceAccount {
        principal: Arc<Principal>,
        account_id: Uuid,
        token_id: Uuid,
    },
    Agent {
        principal: Arc<Principal>,
        grant_id: GrantId,
        token_id: Uuid,
        epoch: u32,
    },
}

/// One cached resolution.
#[derive(Debug)]
pub(crate) struct Entry {
    pub user: Uuid,
    /// The eviction counter before the lookup began.
    pub epoch: u64,
    pub loaded: Timestamp,
    /// The earliest of the credential's own expiries.
    pub valid_until: Timestamp,
    pub resolved: Resolved,
}

pub(crate) struct AuthCache {
    cache: Cache<[u8; 32], Arc<Entry>>,
    counter: AtomicU64,
    /// The counter value of the last eviction of each user.
    evicted: Mutex<HashMap<Uuid, u64>>,
    /// The counter value of the last eviction of everyone.
    evicted_all: AtomicU64,
}

impl AuthCache {
    pub fn new() -> Self {
        Self {
            cache: Cache::builder()
                .max_capacity(CAPACITY)
                .time_to_live(Duration::from_secs(u64::try_from(TTL_SECS).unwrap_or(30)))
                .build(),
            counter: AtomicU64::new(0),
            evicted: Mutex::new(HashMap::new()),
            evicted_all: AtomicU64::new(0),
        }
    }

    /// The counter now; take it before reading the database.
    pub fn epoch(&self) -> u64 {
        self.counter.load(Ordering::SeqCst)
    }

    /// The live entry for `key`, if there is one: within the TTL and its own expiry by `now`,
    /// and not evicted since it was loaded.
    pub async fn get(&self, key: &[u8; 32], now: Timestamp) -> Option<Arc<Entry>> {
        let entry = self.cache.get(key).await?;
        if now >= plus(entry.loaded, TTL_SECS) || now >= entry.valid_until || now < entry.loaded {
            return None;
        }
        let user_evicted = self
            .evicted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&entry.user)
            .copied()
            .unwrap_or(0);
        let floor = user_evicted.max(self.evicted_all.load(Ordering::SeqCst));
        (entry.epoch >= floor).then_some(entry)
    }

    pub async fn put(&self, key: [u8; 32], entry: Entry) {
        self.cache.insert(key, Arc::new(entry)).await;
    }

    /// Drops every entry of `user`.
    pub fn evict_user(&self, user: Uuid) {
        let n = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let mut evicted = self.evicted.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = evicted.entry(user).or_insert(0);
        *slot = (*slot).max(n);
    }

    /// Drops every entry.
    pub fn evict_all(&self) {
        let n = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        self.evicted_all.fetch_max(n, Ordering::SeqCst);
    }
}
