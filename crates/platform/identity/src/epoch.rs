//! The agent epoch cache (ADR-0012 plan D6, ADR-0057): `(epoch, frozen)` with the time it was
//! read, never older than [`MAX_AGE_SECS`] when used. It is apart from the 30-second credential
//! cache so that a freeze through another instance stops every agent within 5 seconds, cache hits
//! included. This process's own `freeze` and `unfreeze` set it at once.

use std::sync::{Mutex, PoisonError};

use sqlx::query;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::secrets::plus;
use crate::{Identity, IdentityError, SCHEMA};

/// How old a cached epoch may be.
pub(crate) const MAX_AGE_SECS: i64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EpochState {
    pub epoch: i64,
    pub frozen: bool,
}

#[derive(Debug, Default)]
struct Inner {
    slot: Option<(EpochState, Timestamp)>,
    /// Bumped by every local `set`, so a refresh that read before it does not overwrite it.
    generation: u64,
}

#[derive(Debug, Default)]
pub(crate) struct EpochCache {
    inner: Mutex<Inner>,
}

impl EpochCache {
    /// The cached state if it was read at most [`MAX_AGE_SECS`] before `now` (and not after it).
    fn fresh(&self, now: Timestamp) -> Result<EpochState, u64> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        match inner.slot {
            Some((state, read_at)) if now >= read_at && now < plus(read_at, MAX_AGE_SECS) => {
                Ok(state)
            }
            _ => Err(inner.generation),
        }
    }

    /// Sets the state after a local change.
    pub fn set(&self, state: EpochState, now: Timestamp) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.generation += 1;
        inner.slot = Some((state, now));
    }

    fn store_read(&self, state: EpochState, now: Timestamp, generation: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.generation == generation {
            inner.slot = Some((state, now));
        }
    }
}

/// Reads the epoch row inside `tx`.
pub(crate) async fn read(tx: &mut Tx) -> Result<EpochState, IdentityError> {
    let row = query!("SELECT epoch, frozen FROM identity.agent_epoch")
        .fetch_one(&mut **tx)
        .await?;
    Ok(EpochState {
        epoch: row.epoch,
        frozen: row.frozen,
    })
}

impl Identity {
    /// The current agent epoch from the cache (at most 5 seconds old), refreshed with one
    /// single-row read when it is older.
    pub(crate) async fn agent_epoch(&self) -> Result<EpochState, IdentityError> {
        let cx = self.system_cx();
        let now = cx.now();
        let generation = match self.epoch_cache().fresh(now) {
            Ok(state) => return Ok(state),
            Err(generation) => generation,
        };
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let state = read(&mut tx).await?;
        tx.rollback().await?;
        self.epoch_cache().store_read(state, now, generation);
        Ok(state)
    }
}
