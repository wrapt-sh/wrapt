//! Home's Ask (ADR-0129; plan home-launchpad E4 to E7, E15, HL2): a person asks a question about
//! the company and gets a cited answer, computed on the server by the `shell.ask` route with
//! read-only first-party tools.
//!
//! * **Who acts** ([`grant`]): each turn runs under its own ADR-0009 worker grant for the person,
//!   issued by their session in an identity transaction of its own, for the subject `ask:<uuid>`
//!   (`AgentKind::Ask`). It holds read scopes, the person's classes within the route's four, an
//!   exact `toolset:` list, deny-all write policies and the ask's project, and lives 180 s.
//! * **The tools** ([`toolbelt`]): what the gateway lists for that grant, kept only when read,
//!   not an outside channel, not proxied and within the run's classes. Every tool call and every
//!   provider request (`Toolbelt::admit`) rebuilds the agent's context from the live grant and
//!   stops the turn when the grant, the person's classes, a cancel or an erasure say so.
//! * **The turn** ([`run`]): a task of the serving process; its writes are fenced by the ask's
//!   `generation`. Steps and the end of a turn send kind-only `shell.ask.updated` notices
//!   ([`notice`]).
//! * **Reads** ([`access`]): an answer is served only while the person still reaches the project,
//!   holds the classes the transcript has seen and sees every source.
//! * **Limits** ([`limits`]): 20 turns an hour, one running, six turns per ask.

pub(crate) mod access;
pub(crate) mod dto;
mod grant;
pub(crate) mod limits;
pub(crate) mod metrics;
pub(crate) mod notice;
mod route;
mod run;
pub(crate) mod service;
mod shutdown;
pub(crate) mod sources;
pub(crate) mod store;
mod toolbelt;
pub use toolbelt::offerable;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_ai_api::AiService;
use wrapt_mcp_api::ToolInvoker;

use crate::ShellDeps;
use crate::notify::Publisher;

pub use access::{AskAvailability, ask_availability, ask_decision};
pub use metrics::{AskMetrics, AskMetricsSnapshot};
pub use route::{ASK_PROMPTS, ASK_ROUTE, ask_loop_limits};

/// The kind of the `user:me` notice of a step or the end of a turn (ADR-0005 as amended).
pub const ASK_UPDATED: &str = "shell.ask.updated";

/// The Ask limits (ADR-0129 decision 4). Tests shorten the clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AskLimits {
    /// New turns a person may start in any hour.
    pub turns_per_hour: u32,
    /// Turns per ask: the first question and five follow-ups.
    pub turns_per_ask: u32,
    /// Tool calls per turn.
    pub tool_calls: u32,
    /// Model requests (Messages turns) per turn.
    pub model_turns: u32,
    /// A turn's wall clock.
    pub wall_clock: Duration,
    /// How long a turn's grant outlives its wall clock.
    pub grant_grace: Duration,
    /// How long after its wall clock a turn still `running` reads as interrupted.
    pub stale_grace: Duration,
    /// Sources per ask; a turn that would pass it stops with `ask_limit`.
    pub max_sources: usize,
    /// Days an ask is kept after its first question.
    pub retention_days: i64,
}

impl Default for AskLimits {
    fn default() -> Self {
        Self {
            turns_per_hour: 20,
            turns_per_ask: 6,
            tool_calls: 16,
            model_turns: 12,
            wall_clock: Duration::from_secs(120),
            grant_grace: Duration::from_secs(60),
            stale_grace: Duration::from_secs(30),
            max_sources: 2_000,
            retention_days: 30,
        }
    }
}

/// What Ask needs besides the shell's own deps: the model, the gateway's tools, the realtime
/// publisher, this process's running turns and the limits.
#[derive(Clone)]
pub struct AskDeps {
    /// The shell's deps (database, graph, identity, clock, projects).
    pub shell: ShellDeps,
    /// The in-product model API (`shell.ask` route).
    pub ai: Arc<dyn AiService>,
    /// The gateway's tools for in-process callers (ADR-0012 `ToolInvoker`).
    pub tools: Arc<dyn ToolInvoker>,
    /// Where the kind-only `shell.ask.updated` notices go.
    pub publisher: Arc<dyn Publisher>,
    /// This process's running turns.
    pub runtime: AskRuntime,
    /// The limits.
    pub limits: AskLimits,
}

impl std::fmt::Debug for AskDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AskDeps")
            .field("instance", &self.runtime.instance_id())
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

/// One turn this process runs.
struct Running {
    cancel: CancellationToken,
    done: watch::Receiver<bool>,
}

struct RuntimeInner {
    instance_id: String,
    running: Mutex<HashMap<Uuid, Running>>,
    notices: notice::Coalescer,
}

/// The turns this process runs, by ask: their cancellation tokens (a `:cancel` that lands on the
/// same instance fires one at once) and their completion, for shutdown and tests. Cheap to clone;
/// make one per process and share it between the routes and the shutdown hook.
#[derive(Clone)]
pub struct AskRuntime(Arc<RuntimeInner>);

impl Default for AskRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for AskRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AskRuntime")
            .field("instance_id", &self.0.instance_id)
            .finish_non_exhaustive()
    }
}

impl AskRuntime {
    /// A runtime with a fresh instance id.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(RuntimeInner {
            instance_id: format!("ask-{}", Uuid::now_v7()),
            running: Mutex::new(HashMap::new()),
            notices: notice::Coalescer::default(),
        }))
    }

    /// The id this process writes on the asks it runs.
    #[must_use]
    pub fn instance_id(&self) -> &str {
        &self.0.instance_id
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Running>> {
        self.0
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn notices(&self) -> &notice::Coalescer {
        &self.0.notices
    }

    /// Registers a turn of `ask`; the returned sender says when it is done.
    pub(crate) fn register(&self, ask: Uuid) -> (CancellationToken, watch::Sender<bool>) {
        let cancel = CancellationToken::new();
        let (tx, done) = watch::channel(false);
        self.running().insert(
            ask,
            Running {
                cancel: cancel.clone(),
                done,
            },
        );
        (cancel, tx)
    }

    /// Forgets the turn of `ask` once it ended.
    pub(crate) fn finished(&self, ask: Uuid) {
        let mut running = self.running();
        if running
            .get(&ask)
            .is_some_and(|r| *r.done.borrow() || r.cancel.is_cancelled())
        {
            running.remove(&ask);
        }
    }

    /// Fires the in-memory token of the turn of `ask`, when this process runs it.
    pub(crate) fn cancel(&self, ask: Uuid) {
        if let Some(r) = self.running().get(&ask) {
            r.cancel.cancel();
        }
    }

    /// The asks whose turns this process runs now.
    #[must_use]
    pub fn running_asks(&self) -> Vec<Uuid> {
        self.running()
            .iter()
            .filter(|(_, r)| !*r.done.borrow())
            .map(|(id, _)| *id)
            .collect()
    }

    /// Waits until the turn of `ask` that this process runs has ended (at once when there is
    /// none).
    pub async fn settled(&self, ask: Uuid) {
        let done = self.running().get(&ask).map(|r| r.done.clone());
        if let Some(mut done) = done {
            let _ = done.wait_for(|d| *d).await;
        }
    }

    /// Waits until every turn this process runs has ended.
    pub async fn settle_all(&self) {
        let all: Vec<watch::Receiver<bool>> =
            self.running().values().map(|r| r.done.clone()).collect();
        for mut done in all {
            let _ = done.wait_for(|d| *d).await;
        }
    }

    /// Graceful shutdown (ADR-0129 decision 5): marks this instance's running turns `failed` with
    /// `interrupted`, fences their tasks out, revokes their grants and stops the tasks. Returns
    /// how many turns it marked.
    ///
    /// # Errors
    /// [`AskError::Internal`] when the database cannot be written.
    pub async fn shutdown(&self, deps: &AskDeps) -> Result<u64, AskError> {
        shutdown::run(self, deps).await
    }

    fn cancel_all(&self) {
        for r in self.running().values() {
            r.cancel.cancel();
        }
    }
}

/// An Ask operation that cannot be done, as the API answers it (ADR-0004 as amended by
/// ADR-0129).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AskError {
    /// Not the caller's ask, or no such ask (`404`).
    #[error("not found")]
    NotFound,
    /// The caller may not ask (`403`), with a machine reason such as `agents_frozen`.
    #[error("forbidden")]
    Forbidden(Option<&'static str>),
    /// The request breaks a rule (`422 validation_failed`), field by field.
    #[error("invalid request")]
    Invalid(Vec<wrapt_core::FieldError>),
    /// One of the person's turns is running (`409 ask_running`).
    #[error("an answer is still running")]
    Running,
    /// The ask takes no follow-up (`409 ask_closed`).
    #[error("the ask is closed")]
    Closed,
    /// More than the hourly turns (`429 rate_limited`).
    #[error("rate limited")]
    RateLimited {
        /// Seconds until a turn leaves the hour.
        retry_after: u64,
        /// The hourly quota.
        quota: u32,
    },
    /// Ask is off here (`503`): no provider key, or the route is disabled.
    #[error("ask is unavailable: {0}")]
    Unavailable(&'static str),
    /// An unexpected failure.
    #[error("internal error: {0}")]
    Internal(String),
}

impl AskError {
    pub(crate) fn internal(error: impl std::fmt::Display) -> Self {
        Self::Internal(error.to_string())
    }
}

impl From<sqlx::Error> for AskError {
    fn from(error: sqlx::Error) -> Self {
        Self::internal(error)
    }
}

impl From<wrapt_db::DbError> for AskError {
    fn from(error: wrapt_db::DbError) -> Self {
        Self::internal(error)
    }
}

impl From<wrapt_graph::GraphError> for AskError {
    fn from(error: wrapt_graph::GraphError) -> Self {
        Self::internal(error)
    }
}

impl wrapt_core::HasErrorCode for AskError {
    fn error_code(&self) -> wrapt_core::ErrorCode {
        use wrapt_core::ErrorCode;
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden(_) => ErrorCode::Forbidden,
            Self::Invalid(_) => ErrorCode::ValidationFailed,
            Self::Running => ErrorCode::AskRunning,
            Self::Closed => ErrorCode::AskClosed,
            Self::RateLimited { .. } => ErrorCode::RateLimited,
            Self::Unavailable(_) => ErrorCode::ServiceUnavailable,
            Self::Internal(_) => ErrorCode::Internal,
        }
    }
}

pub use service::{NewAsk, NewTurn, cancel, follow_up, get, list, start};
