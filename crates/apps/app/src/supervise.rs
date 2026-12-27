//! Named tasks under one cancellation token (plan D11): the supervision `wrapt-worker run`
//! and `wrapt-server serve --with-worker` share.
//!
//! The first task that fails, panics or returns early cancels the token for every sibling; after
//! a cancellation the tasks get a drain timeout and the ones still running are aborted.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use futures_core::future::BoxFuture;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// The error type a task returns.
pub type TaskError = Box<dyn std::error::Error + Send + Sync>;

/// A named task: a future that runs until the token it is given is cancelled.
pub struct Task {
    name: String,
    make: Box<dyn FnOnce(CancellationToken) -> BoxFuture<'static, Result<(), TaskError>> + Send>,
}

impl Task {
    /// A task called `name` that runs `make(token)`; it should return `Ok` once `token` is
    /// cancelled and it has finished its current unit of work.
    pub fn new<F, Fut, E>(name: impl Into<String>, make: F) -> Self
    where
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<TaskError>,
    {
        Self {
            name: name.into(),
            make: Box::new(move |token| {
                let future = make(token);
                Box::pin(async move { future.await.map_err(Into::into) })
            }),
        }
    }
}

/// Why supervision ended in failure.
#[derive(Debug, thiserror::Error)]
pub enum SuperviseError {
    /// A task returned an error.
    #[error("task `{task}` failed: {error}")]
    Failed {
        /// The task.
        task: String,
        /// The error text.
        error: String,
    },
    /// A task panicked.
    #[error("task `{task}` panicked")]
    Panicked {
        /// The task.
        task: String,
    },
    /// A task returned before cancellation.
    #[error("task `{task}` exited before shutdown")]
    Exited {
        /// The task.
        task: String,
    },
    /// Tasks still ran when the drain timeout ended.
    #[error("shutdown timed out; aborted: {}", tasks.join(", "))]
    DrainTimeout {
        /// The aborted tasks.
        tasks: Vec<String>,
    },
}

/// Runs `tasks` under `token` until they all finish.
///
/// * The first task that returns an error, panics, or returns before cancellation cancels
///   `token` (so every sibling starts draining) and becomes the result.
/// * Once the token is cancelled, by a failure or by the caller, the tasks get `drain_timeout`
///   to return; those still running are aborted. If nothing failed first, the result is then
///   [`SuperviseError::DrainTimeout`].
///
/// # Errors
/// [`SuperviseError`].
pub async fn supervise(
    token: CancellationToken,
    drain_timeout: Duration,
    tasks: Vec<Task>,
) -> Result<(), SuperviseError> {
    let mut set = JoinSet::new();
    let mut names: HashMap<tokio::task::Id, String> = HashMap::new();
    for task in tasks {
        let future = (task.make)(token.clone());
        let handle = set.spawn(future);
        names.insert(handle.id(), task.name);
    }

    let mut failure: Option<SuperviseError> = None;
    let mut deadline: Option<tokio::time::Instant> = None;
    while !set.is_empty() {
        let joined = match deadline {
            None => tokio::select! {
                () = token.cancelled() => {
                    deadline = Some(tokio::time::Instant::now() + drain_timeout);
                    continue;
                }
                joined = set.join_next_with_id() => joined,
            },
            Some(at) => match tokio::time::timeout_at(at, set.join_next_with_id()).await {
                Ok(joined) => joined,
                Err(_) => {
                    let mut running: Vec<String> = names.values().cloned().collect();
                    running.sort();
                    set.abort_all();
                    while set.join_next().await.is_some() {}
                    return Err(failure.unwrap_or(SuperviseError::DrainTimeout { tasks: running }));
                }
            },
        };
        let Some(joined) = joined else { break };
        let (id, outcome) = match joined {
            Ok((id, result)) => (id, Ok(result)),
            Err(error) => (error.id(), Err(error)),
        };
        let task = names.remove(&id).unwrap_or_default();
        let error = match outcome {
            Ok(Ok(())) if token.is_cancelled() => None,
            Ok(Ok(())) => Some(SuperviseError::Exited { task }),
            Ok(Err(error)) => Some(SuperviseError::Failed {
                task,
                error: error.to_string(),
            }),
            Err(error) if error.is_panic() => Some(SuperviseError::Panicked { task }),
            // Aborted by us or by a runtime shutdown.
            Err(_) => None,
        };
        if let Some(error) = error {
            tracing::error!(%error, "a supervised task ended; stopping the others");
            failure.get_or_insert(error);
            token.cancel();
            deadline.get_or_insert_with(|| tokio::time::Instant::now() + drain_timeout);
        }
    }
    failure.map_or(Ok(()), Err)
}
