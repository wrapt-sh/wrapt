//! The actor hook (ADR-0009, plan D7): jobs act with the enqueuing actor's permissions as of run
//! time, but `wrapt-jobs` never resolves principals itself (that needs `wrapt-identity`,
//! layer 5). The composition root passes an [`ActorGuard`].

use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::CorrelationId;
use wrapt_core::time::{Clock, Timestamp};

/// What the worker knows about a job's actor when it asks the guard for a context.
#[derive(Debug, Clone, Copy)]
pub struct JobActor<'a> {
    /// The actor stored with the job.
    pub actor: &'a Actor,
    /// The job's correlation id (the link to the request that enqueued it).
    pub correlation_id: CorrelationId,
    /// The handle's clock.
    pub clock: &'a Arc<dyn Clock>,
    /// When the attempt must be finished: start plus the kind's timeout.
    pub deadline: Timestamp,
}

/// Why the guard refuses to run a job for its actor.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ActorRejection {
    /// An agent actor's grant is no longer valid: the job is discarded (`grant_revoked`).
    #[error("the agent grant behind this job was revoked")]
    GrantRevoked,
    /// The user behind the actor is no longer active: the job is discarded (`actor_inactive`).
    #[error("the actor is no longer active")]
    Inactive,
    /// The check could not be made; the attempt is retried (`actor_unavailable`).
    #[error("the actor check is unavailable: {0}")]
    Unavailable(String),
}

/// Checks that a job's actor may still act and builds the [`Ctx`] the handler runs with. Called
/// before every attempt. There is deliberately no default implementation in this crate.
pub trait ActorGuard: Send + Sync {
    /// The context for one attempt, or why the job must not run.
    fn context<'a>(&'a self, job: JobActor<'a>) -> BoxFuture<'a, Result<Ctx, ActorRejection>>;
}
