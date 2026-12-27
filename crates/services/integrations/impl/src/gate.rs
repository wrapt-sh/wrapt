//! The rate limit and circuit breaker in front of every provider call (D10).
//!
//! `admit` fails fast with `Unavailable` while the provider's breaker is open, then takes a token
//! from `jobs.rate_limit`. `record` feeds the breaker: five consecutive failures open it for 60 s,
//! doubling at each re-open up to 15 min, and emit `integrations.provider.degraded` at each
//! closed-to-open transition. A rate limit is not a failure.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_integrations_api::events::{PROVIDER_DEGRADED, ProviderDegradedV1};
use wrapt_integrations_api::sdk::{CallGate, CallOutcome, ConnectorError};
use wrapt_jobs::RateLimit;

use crate::SCHEMA;
use crate::error::{CoreError, CoreResult};
use crate::events::{emit, provider_subject};
use crate::service::{Integrations, WeakIntegrations};
use crate::util::plus_secs;
use wrapt_events::AclSnapshot;

/// Consecutive failures that open the breaker.
pub const FAILURES_TO_OPEN: i32 = 5;
/// The first cool-down.
pub const BASE_COOLDOWN_SECS: i64 = 60;
/// The longest cool-down.
pub const MAX_COOLDOWN_SECS: i64 = 15 * 60;

/// The cool-down after the `open_count`-th opening in a row (1-based).
#[must_use]
pub fn cooldown_secs(open_count: i32) -> i64 {
    let doublings = u32::try_from(open_count.saturating_sub(1).clamp(0, 20)).unwrap_or(20);
    BASE_COOLDOWN_SECS
        .saturating_mul(1_i64 << doublings)
        .min(MAX_COOLDOWN_SECS)
}

/// The [`CallGate`] of one provider.
#[derive(Clone)]
pub struct DbGate {
    service: WeakIntegrations,
    provider: String,
}

impl std::fmt::Debug for DbGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbGate")
            .field("provider", &self.provider)
            .finish()
    }
}

impl Integrations {
    /// The gate for `provider`'s calls. It holds the service weakly.
    #[must_use]
    pub fn gate(&self, provider: &str) -> Arc<dyn CallGate> {
        Arc::new(DbGate {
            service: self.downgrade(),
            provider: provider.to_owned(),
        })
    }

    /// When the provider's breaker lets calls through again, if it is open now.
    ///
    /// # Errors
    /// Database failures.
    pub async fn breaker_open_until(&self, provider: &str) -> CoreResult<Option<Timestamp>> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        let until: Option<Option<Timestamp>> = sqlx::query_scalar(
            "SELECT open_until FROM integrations.provider_state WHERE provider = $1",
        )
        .bind(provider)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let now = self.0.clock.now();
        Ok(until.flatten().filter(|u| *u > now))
    }

    async fn record_failure(&self, provider: &str) -> CoreResult<()> {
        let cx = self.system_cx();
        let now = self.0.clock.now();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        sqlx::query(
            "INSERT INTO integrations.provider_state \
             (provider, consecutive_failures, open_count, updated_at) \
             VALUES ($1, 0, 0, $2) ON CONFLICT (provider) DO NOTHING",
        )
        .bind(provider)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let (failures, open_until, open_count, degraded_since): (
            i32,
            Option<Timestamp>,
            i32,
            Option<Timestamp>,
        ) = sqlx::query_as(
            "SELECT consecutive_failures, open_until, open_count, degraded_since \
             FROM integrations.provider_state WHERE provider = $1 FOR UPDATE",
        )
        .bind(provider)
        .fetch_one(&mut *tx)
        .await?;
        let failures = failures.saturating_add(1);
        let is_open = open_until.is_some_and(|u| u > now);
        if failures >= FAILURES_TO_OPEN && !is_open {
            let opened = open_count.saturating_add(1);
            let until = plus_secs(now, cooldown_secs(opened));
            sqlx::query(
                "UPDATE integrations.provider_state SET consecutive_failures = $2, \
                 open_until = $3, open_count = $4, degraded_since = $5, updated_at = $6 \
                 WHERE provider = $1",
            )
            .bind(provider)
            .bind(failures)
            .bind(until)
            .bind(opened)
            .bind(degraded_since.unwrap_or(now))
            .bind(now)
            .execute(&mut *tx)
            .await?;
            emit(
                &self.0.events,
                &mut tx,
                PROVIDER_DEGRADED,
                provider_subject(provider)?,
                &ProviderDegradedV1 {
                    provider: provider.to_owned(),
                    until,
                    consecutive_failures: u32::try_from(failures).unwrap_or(u32::MAX),
                },
                AclSnapshot::org(),
            )
            .await?;
        } else {
            sqlx::query(
                "UPDATE integrations.provider_state SET consecutive_failures = $2, \
                 updated_at = $3 WHERE provider = $1",
            )
            .bind(provider)
            .bind(failures)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn record_success(&self, provider: &str) -> CoreResult<()> {
        let cx = self.system_cx();
        let now = self.0.clock.now();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        sqlx::query(
            "UPDATE integrations.provider_state SET consecutive_failures = 0, \
             open_until = NULL, degraded_since = NULL, open_count = 0, updated_at = $2 \
             WHERE provider = $1 AND (consecutive_failures <> 0 OR open_until IS NOT NULL \
             OR open_count <> 0)",
        )
        .bind(provider)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

fn unavailable(error: &CoreError) -> ConnectorError {
    tracing::warn!(%error, "integrations: the call gate failed");
    ConnectorError::Transient("call gate unavailable".to_owned())
}

#[async_trait]
impl CallGate for DbGate {
    async fn admit(&self, key: &str, per_minute: u32) -> Result<(), ConnectorError> {
        let service = self
            .service
            .upgrade()
            .ok_or_else(|| ConnectorError::Transient("integrations stopped".to_owned()))?;
        if let Some(until) = service
            .breaker_open_until(&self.provider)
            .await
            .map_err(|e| unavailable(&e))?
        {
            return Err(ConnectorError::Unavailable { until });
        }
        let jobs = service.jobs().map_err(|e| unavailable(&e))?;
        let cx = service.system_cx();
        match jobs
            .rate_limit(service.db(), &cx, key, per_minute)
            .await
            .map_err(|e| unavailable(&CoreError::Jobs(e)))?
        {
            RateLimit::Acquired => Ok(()),
            RateLimit::Wait(retry_after) => Err(ConnectorError::RateLimited { retry_after }),
        }
    }

    async fn record(&self, outcome: CallOutcome) {
        let Some(service) = self.service.upgrade() else {
            return;
        };
        let result = match outcome {
            CallOutcome::Ok => service.record_success(&self.provider).await,
            CallOutcome::Failure => service.record_failure(&self.provider).await,
            CallOutcome::RateLimited { retry_after: _ } => Ok(()),
        };
        if let Err(error) = result {
            tracing::warn!(%error, provider = %self.provider, "integrations: recording a call outcome failed");
        }
    }
}
