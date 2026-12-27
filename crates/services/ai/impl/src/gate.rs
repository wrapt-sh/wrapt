//! Per-process lane permits and the provider's shared per-model rate snapshot (D9).

use crate::{LaneConfig, SCHEMA, provider::ResponseMetadata};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use wrapt_ai_api::{AiError, Lane};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, Tx};

pub(crate) fn lane_name(lane: Lane) -> &'static str {
    match lane {
        Lane::Interactive => "interactive",
        Lane::Pipeline => "pipeline",
        Lane::Bulk => "bulk",
    }
}
pub(crate) fn after(now: Timestamp, duration: Duration) -> Timestamp {
    Timestamp::from_microsecond(
        now.as_microsecond()
            .saturating_add(i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)),
    )
    .unwrap_or(now)
}
pub(crate) fn until(now: Timestamp, end: Timestamp) -> Duration {
    Duration::from_micros(
        u64::try_from(end.as_microsecond().saturating_sub(now.as_microsecond())).unwrap_or(0),
    )
}
pub(crate) fn count(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

#[derive(Clone)]
struct Snapshot {
    blocked_until: Timestamp,
    limit: Option<i64>,
    remaining: Option<i64>,
    reset: Option<Timestamp>,
}
struct Cached {
    read_at: Timestamp,
    snapshot: Option<Snapshot>,
}

pub(crate) struct Gate {
    lanes: [Arc<Semaphore>; 3],
    cache: Mutex<BTreeMap<(String, String), Cached>>,
    ttl: Duration,
    #[cfg(feature = "testing")]
    waiting: [std::sync::atomic::AtomicUsize; 3],
}
impl Gate {
    pub(crate) fn new(lanes: LaneConfig, ttl: Duration) -> Self {
        Self {
            lanes: [lanes.interactive, lanes.pipeline, lanes.bulk]
                .map(|n| Arc::new(Semaphore::new(usize::from(n)))),
            cache: Mutex::new(BTreeMap::new()),
            ttl: ttl.min(Duration::from_secs(1)),
            #[cfg(feature = "testing")]
            waiting: std::array::from_fn(|_| std::sync::atomic::AtomicUsize::new(0)),
        }
    }
    pub(crate) async fn permit(&self, lane: Lane) -> Result<OwnedSemaphorePermit, AiError> {
        let index = match lane {
            Lane::Interactive => 0,
            Lane::Pipeline => 1,
            Lane::Bulk => 2,
        };
        #[cfg(feature = "testing")]
        let _waiting = Waiting::new(&self.waiting[index]);
        self.lanes[index]
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AiError::Internal)
    }
    #[cfg(feature = "testing")]
    pub(crate) fn waiters(&self, lane: Lane) -> usize {
        let index = match lane {
            Lane::Interactive => 0,
            Lane::Pipeline => 1,
            Lane::Bulk => 2,
        };
        self.waiting[index].load(std::sync::atomic::Ordering::SeqCst)
    }
    pub(crate) async fn delay(
        &self,
        db: &Db,
        cx: &Ctx,
        provider: &str,
        model: &str,
        lane: Lane,
    ) -> Result<Duration, AiError> {
        let key = (provider.to_owned(), model.to_owned());
        let now = cx.now();
        let mut cache = self.cache.lock().await;
        let fresh = cache
            .get(&key)
            .filter(|c| now >= c.read_at && until(c.read_at, now) < self.ttl);
        let snapshot = if let Some(c) = fresh {
            c.snapshot.clone()
        } else {
            let mut tx = Tx::begin(db, SCHEMA, cx)
                .await
                .map_err(|_| AiError::Unavailable)?;
            let row = sqlx::query!(
                r#"SELECT blocked_until AS "blocked_until: Timestamp", input_tokens_limit,
                input_tokens_remaining, input_tokens_reset AS "input_tokens_reset: Timestamp"
                FROM ai.rate_gate WHERE provider = $1 AND model = $2"#,
                provider,
                model
            )
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| AiError::Unavailable)?;
            tx.commit().await.map_err(|_| AiError::Unavailable)?;
            let snapshot = row.map(|r| Snapshot {
                blocked_until: r.blocked_until,
                limit: r.input_tokens_limit,
                remaining: r.input_tokens_remaining,
                reset: r.input_tokens_reset,
            });
            cache.insert(
                key,
                Cached {
                    read_at: now,
                    snapshot: snapshot.clone(),
                },
            );
            snapshot
        };
        let Some(s) = snapshot else {
            return Ok(Duration::ZERO);
        };
        let mut delay = until(now, s.blocked_until);
        let reserve = match lane {
            Lane::Interactive => 0,
            Lane::Pipeline => 20,
            Lane::Bulk => 50,
        };
        if let (Some(limit), Some(remaining), Some(reset)) = (s.limit, s.remaining, s.reset)
            && reserve > 0
            && limit > 0
            && i128::from(remaining) * 100 < i128::from(limit) * reserve
            && reset > now
        {
            delay = delay.max(until(now, reset));
        }
        Ok(delay)
    }
    pub(crate) async fn update(
        &self,
        db: &Db,
        cx: &Ctx,
        provider: &str,
        model: &str,
        metadata: &ResponseMetadata,
        blocked: Option<Duration>,
    ) -> Result<(), AiError> {
        let now = cx.now();
        let blocked_until = after(now, blocked.unwrap_or_default());
        let r = &metadata.rate_limits.requests;
        let i = &metadata.rate_limits.input_tokens;
        let mut tx = Tx::begin(db, SCHEMA, cx)
            .await
            .map_err(|_| AiError::Unavailable)?;
        sqlx::query!(r#"INSERT INTO ai.rate_gate (provider,model,blocked_until,requests_limit,requests_remaining,requests_reset,input_tokens_limit,input_tokens_remaining,input_tokens_reset,updated_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
            ON CONFLICT (provider,model) DO UPDATE SET
            blocked_until = greatest(ai.rate_gate.blocked_until, EXCLUDED.blocked_until),
            requests_limit = coalesce(EXCLUDED.requests_limit, ai.rate_gate.requests_limit),
            requests_remaining = coalesce(EXCLUDED.requests_remaining, ai.rate_gate.requests_remaining),
            requests_reset = coalesce(EXCLUDED.requests_reset, ai.rate_gate.requests_reset),
            input_tokens_limit = coalesce(EXCLUDED.input_tokens_limit, ai.rate_gate.input_tokens_limit),
            input_tokens_remaining = coalesce(EXCLUDED.input_tokens_remaining, ai.rate_gate.input_tokens_remaining),
            input_tokens_reset = coalesce(EXCLUDED.input_tokens_reset, ai.rate_gate.input_tokens_reset),
            updated_at = EXCLUDED.updated_at"#, provider,model,blocked_until as _,r.limit.map(count),r.remaining.map(count),r.reset as _,i.limit.map(count),i.remaining.map(count),i.reset as _,now as _)
            .execute(&mut *tx).await.map_err(|_|AiError::Unavailable)?;
        tx.commit().await.map_err(|_| AiError::Unavailable)?;
        self.cache
            .lock()
            .await
            .remove(&(provider.to_owned(), model.to_owned()));
        Ok(())
    }
}

#[cfg(feature = "testing")]
struct Waiting<'a>(&'a std::sync::atomic::AtomicUsize);
#[cfg(feature = "testing")]
impl<'a> Waiting<'a> {
    fn new(counter: &'a std::sync::atomic::AtomicUsize) -> Self {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(counter)
    }
}
#[cfg(feature = "testing")]
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use futures_util::{FutureExt, poll};

    #[tokio::test]
    async fn lanes_enforce_configured_concurrency_and_release_on_drop() {
        let gate = Gate::new(
            LaneConfig {
                interactive: 1,
                pipeline: 2,
                bulk: 1,
            },
            Duration::ZERO,
        );
        let first = gate.permit(Lane::Interactive).await.unwrap();
        let mut second = Box::pin(gate.permit(Lane::Interactive));
        assert!(poll!(second.as_mut()).is_pending());
        let pipeline1 = gate.permit(Lane::Pipeline).now_or_never().unwrap().unwrap();
        let pipeline2 = gate.permit(Lane::Pipeline).now_or_never().unwrap().unwrap();
        assert!(gate.permit(Lane::Pipeline).now_or_never().is_none());
        let bulk = gate.permit(Lane::Bulk).now_or_never().unwrap().unwrap();
        assert!(gate.permit(Lane::Bulk).now_or_never().is_none());
        drop(first);
        let second = second.await.unwrap();
        drop((second, pipeline1, pipeline2, bulk));
        assert!(
            gate.permit(Lane::Interactive)
                .now_or_never()
                .unwrap()
                .is_ok()
        );
    }
}
