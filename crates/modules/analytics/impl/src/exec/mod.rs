//! The query executor (plan DT4 D16): every compiled statement runs here, with the per-query
//! ClickHouse settings of every environment, a pool per kind of caller, a client-side timeout a
//! little above the server's limit, and ClickHouse errors mapped to the stable cases.
//!
//! * Settings: `readonly = 2`, `max_execution_time` (15 s for browser sessions, 30 s for tokens,
//!   service accounts, agents and loop runs), `max_memory_usage = 8 GB`, `max_result_rows =
//!   100000` with `result_overflow_mode = 'throw'`, the query cache (60 s, shared between users)
//!   and a new UUIDv7 `query_id`. They travel with each query whatever user the handle connects
//!   as; the `wrapt_query` user and profile are GO1's.
//! * Pools: 4 slots for agents and loop runs, 16 for everyone else. A caller that cannot get a
//!   slot within [`POOL_WAIT`] gets `busy` with `Retry-After` [`RETRY_AFTER_SECS`].
//! * Observability: a `tracing` event per query with the endpoint kind, rows returned, elapsed
//!   time and the query id. The `clickhouse` client does not expose the server's summary
//!   (rows and bytes read), so the event carries the rows returned until ADR-0017's meters.

pub mod cache;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;
use uuid::Uuid;
use wrapt_clickhouse::{ClickHouse, ClickHouseError};
use wrapt_core::Ctx;
use wrapt_core::actor::ActorKind;
use wrapt_core::principal::PrincipalKind;

use self::cache::{MAX_WEIGHT, ResponseCache};
use crate::compile::{Compiled, exec_rows};
use crate::{AGENT_QUERY_POOL, UI_QUERY_POOL};
use wrapt_analytics_api::AnalyticsError;

/// How long a caller waits for a pool slot before the answer is `busy`.
pub const POOL_WAIT: Duration = Duration::from_secs(5);
/// The `Retry-After` of a `busy` answer, in seconds.
pub const RETRY_AFTER_SECS: u32 = 5;
/// How far the client-side timeout is above the server's `max_execution_time`.
pub const GRACE: Duration = Duration::from_secs(2);

static TEST_DELAY_MS: AtomicU64 = AtomicU64::new(0);
static TEST_MAX_SECS: AtomicU64 = AtomicU64::new(0);

/// A hook for tests that go through the full HTTP router: every query first waits `delay`
/// (holding its pool slot), and `max_execution_secs`, when given, replaces the caller's limit.
/// Process-wide; `set_test_hooks(Duration::ZERO, None)` clears it. Production never calls it.
#[doc(hidden)]
pub fn set_test_hooks(delay: Duration, max_execution_secs: Option<u64>) {
    TEST_DELAY_MS.store(
        u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
    TEST_MAX_SECS.store(max_execution_secs.unwrap_or(0), Ordering::Relaxed);
}

fn execution_secs(caller: Caller) -> u64 {
    match TEST_MAX_SECS.load(Ordering::Relaxed) {
        0 => caller.max_execution_secs,
        secs => secs,
    }
}

/// Which pool a caller draws from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pool {
    /// Agents and loop runs: 4 slots.
    Agent,
    /// Everyone else: 16 slots.
    Ui,
}

/// A caller as the executor sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caller {
    /// The pool.
    pub pool: Pool,
    /// The server-side execution limit in seconds.
    pub max_execution_secs: u64,
}

impl Caller {
    /// A caller of `pool` with a limit of `max_execution_secs`.
    #[must_use]
    pub const fn new(pool: Pool, max_execution_secs: u64) -> Self {
        Self {
            pool,
            max_execution_secs,
        }
    }
}

/// The numbers of D16. Tests lower them to provoke the limits.
#[derive(Debug, Clone)]
pub struct Limits {
    /// `max_execution_time` for browser sessions.
    pub ui_secs: u64,
    /// `max_execution_time` for tokens, service accounts, agents and loop runs.
    pub token_secs: u64,
    /// `max_memory_usage` in bytes.
    pub memory: u64,
    /// `max_result_rows`.
    pub rows: u64,
    /// Slots of the agent pool.
    pub agent_slots: usize,
    /// Slots of the pool of everyone else.
    pub ui_slots: usize,
    /// How long to wait for a slot.
    pub wait: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            ui_secs: 15,
            token_secs: 30,
            memory: 8_000_000_000,
            rows: 100_000,
            agent_slots: AGENT_QUERY_POOL,
            ui_slots: UI_QUERY_POOL,
            wait: POOL_WAIT,
        }
    }
}

/// What a query runs with: its id and the per-query settings.
#[derive(Debug, Clone)]
pub struct QueryRun {
    /// The ClickHouse `query_id`, a new UUIDv7.
    pub query_id: String,
    /// The settings to send.
    pub settings: Vec<(String, String)>,
}

/// Rows and the id of the query that produced them.
#[derive(Debug, Clone)]
pub struct Rows<T> {
    /// The rows.
    pub rows: Vec<T>,
    /// The ClickHouse `query_id`.
    pub query_id: String,
}

/// The executor: ClickHouse handle, pools, limits and the response cache.
pub struct Executor {
    clickhouse: Option<ClickHouse>,
    limits: Limits,
    agent: Arc<Semaphore>,
    ui: Arc<Semaphore>,
    cache: ResponseCache,
}

impl Executor {
    /// An executor with the limits of D16.
    #[must_use]
    pub fn new(clickhouse: Option<ClickHouse>) -> Self {
        Self::with_limits(clickhouse, Limits::default())
    }

    /// An executor with other limits (tests).
    #[must_use]
    pub fn with_limits(clickhouse: Option<ClickHouse>, limits: Limits) -> Self {
        Self {
            clickhouse,
            agent: Arc::new(Semaphore::new(limits.agent_slots)),
            ui: Arc::new(Semaphore::new(limits.ui_slots)),
            limits,
            cache: ResponseCache::new(MAX_WEIGHT),
        }
    }

    /// The ClickHouse handle, when configured.
    #[must_use]
    pub fn clickhouse(&self) -> Option<&ClickHouse> {
        self.clickhouse.as_ref()
    }

    /// The response cache.
    #[must_use]
    pub fn cache(&self) -> &ResponseCache {
        &self.cache
    }

    /// The pool and limit of the caller of `cx`: agents and loop runs draw from the agent pool;
    /// browser sessions get the shorter limit.
    #[must_use]
    pub fn caller(&self, cx: &Ctx) -> Caller {
        let p = cx.principal();
        let agent = cx.actor().kind() == ActorKind::Agent
            || p.agent.is_some()
            || p.kind == PrincipalKind::Agent
            || p.plugin_id.is_some();
        let secs = if p.kind == PrincipalKind::Session {
            self.limits.ui_secs
        } else {
            self.limits.token_secs
        };
        Caller::new(if agent { Pool::Agent } else { Pool::Ui }, secs)
    }

    fn run_for(&self, caller: Caller) -> QueryRun {
        let settings = [
            ("readonly", "2".to_owned()),
            ("max_execution_time", execution_secs(caller).to_string()),
            ("max_memory_usage", self.limits.memory.to_string()),
            ("max_result_rows", self.limits.rows.to_string()),
            ("result_overflow_mode", "throw".to_owned()),
            ("use_query_cache", "1".to_owned()),
            ("query_cache_ttl", "60".to_owned()),
            ("query_cache_share_between_users", "1".to_owned()),
            // The compiled SQL reads dictionaries (`dictGet`), which ClickHouse counts as
            // non-deterministic; a minute of staleness is what the cache is for.
            (
                "query_cache_nondeterministic_function_handling",
                "save".to_owned(),
            ),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        QueryRun {
            query_id: Uuid::now_v7().to_string(),
            settings,
        }
    }

    /// Runs `run` under the caller's pool, with the per-query settings and the client-side
    /// timeout, and maps ClickHouse errors. Returns the result and the query id.
    ///
    /// # Errors
    /// `busy`, `query_timeout`, `query_too_large`, `unavailable` or `internal`.
    pub async fn guarded<T, F, Fut>(
        &self,
        caller: Caller,
        kind: &str,
        run: F,
    ) -> Result<(T, String), AnalyticsError>
    where
        F: FnOnce(QueryRun) -> Fut,
        Fut: Future<Output = Result<T, ClickHouseError>>,
    {
        let pool = match caller.pool {
            Pool::Agent => &self.agent,
            Pool::Ui => &self.ui,
        };
        let permit =
            match tokio::time::timeout(self.limits.wait, pool.clone().acquire_owned()).await {
                Ok(Ok(permit)) => permit,
                Ok(Err(_)) => return Err(AnalyticsError::Unavailable),
                Err(_) => {
                    tracing::warn!(kind, pool = ?caller.pool, "analytics query pool is busy");
                    return Err(AnalyticsError::Busy {
                        retry_after_secs: RETRY_AFTER_SECS,
                    });
                }
            };
        let run_settings = self.run_for(caller);
        let query_id = run_settings.query_id.clone();
        let started = Instant::now();
        let limit = Duration::from_secs(execution_secs(caller)) + GRACE;
        let outcome = tokio::time::timeout(limit, async {
            let delay = TEST_DELAY_MS.load(Ordering::Relaxed);
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            run(run_settings).await
        })
        .await;
        drop(permit);
        let result = match outcome {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(map_error(&error)),
            Err(_) => Err(AnalyticsError::QueryTimeout),
        };
        tracing::info!(
            kind,
            pool = ?caller.pool,
            query_id = %query_id,
            elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            ok = result.is_ok(),
            "analytics query"
        );
        result.map(|value| (value, query_id))
    }

    /// Runs a compiled statement and reads its rows.
    ///
    /// # Errors
    /// As [`Executor::guarded`]; `unavailable` when ClickHouse is not configured.
    pub async fn rows<T>(
        &self,
        caller: Caller,
        kind: &str,
        compiled: &Compiled,
    ) -> Result<Rows<T>, AnalyticsError>
    where
        T: clickhouse::Row + clickhouse::RowOwned + clickhouse::RowRead,
    {
        self.rows_with(caller, kind, compiled, false).await
    }

    /// [`Executor::rows`] with ClickHouse's query cache off: for answers that must show what
    /// happened a moment ago (the live feed).
    ///
    /// # Errors
    /// As [`Executor::rows`].
    pub async fn rows_fresh<T>(
        &self,
        caller: Caller,
        kind: &str,
        compiled: &Compiled,
    ) -> Result<Rows<T>, AnalyticsError>
    where
        T: clickhouse::Row + clickhouse::RowOwned + clickhouse::RowRead,
    {
        self.rows_with(caller, kind, compiled, true).await
    }

    async fn rows_with<T>(
        &self,
        caller: Caller,
        kind: &str,
        compiled: &Compiled,
        fresh: bool,
    ) -> Result<Rows<T>, AnalyticsError>
    where
        T: clickhouse::Row + clickhouse::RowOwned + clickhouse::RowRead,
    {
        let Some(handle) = &self.clickhouse else {
            return Err(AnalyticsError::Unavailable);
        };
        let (rows, query_id) = self
            .guarded(caller, kind, |run| async move {
                let mut settings: Vec<(&str, &str)> = run
                    .settings
                    .iter()
                    .filter(|(k, _)| !(fresh && k == "use_query_cache"))
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                if fresh {
                    settings.push(("use_query_cache", "0"));
                }
                settings.push(("query_id", run.query_id.as_str()));
                exec_rows::<T>(handle, compiled, &settings).await
            })
            .await?;
        tracing::debug!(kind, rows = rows.len(), "analytics query rows");
        Ok(Rows { rows, query_id })
    }
}

impl std::fmt::Debug for Executor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Executor")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

/// ClickHouse errors as stable cases: the time limit is `query_timeout`, the memory and result
/// limits are `query_too_large`, an unreachable or unconfigured server is `unavailable`.
#[must_use]
pub fn map_error(error: &ClickHouseError) -> AnalyticsError {
    match error {
        ClickHouseError::Timeout { .. } => AnalyticsError::QueryTimeout,
        ClickHouseError::Unreachable { .. } | ClickHouseError::Config(_) => {
            AnalyticsError::Unavailable
        }
        ClickHouseError::Request(message) => {
            let has = |names: &[&str]| names.iter().any(|n| message.contains(n));
            if has(&["TIMEOUT_EXCEEDED"]) {
                AnalyticsError::QueryTimeout
            } else if has(&[
                "MEMORY_LIMIT_EXCEEDED",
                "TOO_MANY_ROWS_OR_BYTES",
                "TOO_MANY_ROWS",
                "TOO_MANY_BYTES",
            ]) {
                AnalyticsError::QueryTooLarge
            } else {
                tracing::error!(error = %message, "analytics store error");
                AnalyticsError::Internal
            }
        }
    }
}
