//! The effective time-zone contract uses the notification email fallback rule.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use wrapt_core::id::UserId;
use wrapt_db::Db;
use wrapt_identity::Identity;
use wrapt_shell_api::{ShellError, TimeZones};

use crate::{email::zone_and_name_of, prefs::preferences_for};

/// How long a resolved zone is reused. Preference updates evict at once; a change to the zone on
/// the identity profile is picked up within this time.
const TTL: Duration = Duration::from_secs(30);

#[derive(Default)]
struct CacheState {
    /// Bumped by every eviction, so a lookup that started before one does not store its answer.
    epoch: u64,
    zones: HashMap<UserId, (Instant, String)>,
}

/// The per-person effective zone, kept for a short time (performance plan PF-06). Shared by the
/// resolver and the preferences write path, which evicts the person's entry.
#[derive(Clone)]
pub struct ZoneCache {
    ttl: Duration,
    state: Arc<Mutex<CacheState>>,
}

impl Default for ZoneCache {
    fn default() -> Self {
        Self::with_ttl(TTL)
    }
}

impl std::fmt::Debug for ZoneCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZoneCache").finish_non_exhaustive()
    }
}

impl ZoneCache {
    /// A cache that keeps an entry for `ttl`.
    #[must_use]
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            state: Arc::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The fresh zone of `user`, and the epoch to pass to [`put`](Self::put) if it is a miss.
    fn get(&self, user: UserId) -> (Option<String>, u64) {
        let state = self.state();
        let fresh = state
            .zones
            .get(&user)
            .filter(|(at, _)| at.elapsed() < self.ttl)
            .map(|(_, zone)| zone.clone());
        (fresh, state.epoch)
    }

    fn put(&self, user: UserId, zone: &str, epoch: u64) {
        let mut state = self.state();
        if state.epoch == epoch {
            state.zones.retain(|_, (at, _)| at.elapsed() < self.ttl);
            state.zones.insert(user, (Instant::now(), zone.to_owned()));
        }
    }

    /// Forgets the zone of `user`: their preferences changed.
    pub fn evict(&self, user: UserId) {
        let mut state = self.state();
        state.epoch += 1;
        state.zones.remove(&user);
    }
}

/// Resolves each person's preference, then identity time zone, then UTC, through `cache`.
#[must_use]
pub fn time_zones(db: Db, identity: Identity, cache: ZoneCache) -> Arc<dyn TimeZones> {
    Arc::new(Zones {
        db,
        identity,
        cache,
    })
}

struct Zones {
    db: Db,
    identity: Identity,
    cache: ZoneCache,
}

#[async_trait::async_trait]
impl TimeZones for Zones {
    async fn time_zone(&self, user: UserId) -> Result<String, ShellError> {
        let (cached, epoch) = self.cache.get(user);
        if let Some(zone) = cached {
            return Ok(zone);
        }
        let prefs = preferences_for(&self.db, user)
            .await
            .map_err(|_| ShellError::Unavailable("the preferences store is unavailable".into()))?;
        let person = self
            .identity
            .user(user)
            .await
            .map_err(|_| ShellError::Unavailable("the identity store is unavailable".into()))?;
        let Some(person) = person else {
            return Ok("UTC".to_owned());
        };
        let zone = zone_and_name_of(prefs.time_zone.as_deref(), &person.timezone)
            .1
            .to_owned();
        self.cache.put(user, &zone, epoch);
        Ok(zone)
    }
}
