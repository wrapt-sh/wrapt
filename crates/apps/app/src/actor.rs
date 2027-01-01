//! [`IdentityActorGuard`]: the job actor hook over identity (plan D8).
//!
//! `wrapt-jobs` never resolves principals itself; the composition root passes this guard. It
//! runs before every attempt:
//!
//! | Job actor | Result |
//! |---|---|
//! | `System` | a context with that actor and the system principal |
//! | `Integration` | the same (the system user is accountable, ADR-0009) |
//! | `User` | `Identity::principal_for(user, Session)`: a context for an active user, else `Inactive` |
//! | `Agent` | `Identity::agent_job_context` (KR9): the agent's principal under its grant (the user's current principal ∩ the grant's scopes, classes and `resource_limit`); a revoked, expired or frozen grant is `GrantRevoked` (the job is discarded), an inactive user `Inactive` |
//! | a database error | `Unavailable`: the attempt is retried |

use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_identity::Identity;
use wrapt_jobs::{ActorGuard, ActorRejection, JobActor};

/// Builds the context a job runs with from its actor, through identity.
#[derive(Debug, Clone)]
pub struct IdentityActorGuard {
    identity: Identity,
}

impl IdentityActorGuard {
    /// A guard over `identity`.
    #[must_use]
    pub fn new(identity: Identity) -> Self {
        Self { identity }
    }

    /// What a caller who was let in earlier may do now ([`Identity::current`]).
    pub(crate) async fn current(
        &self,
        held: &Principal,
        credential: Option<uuid::Uuid>,
    ) -> Result<Option<Principal>, wrapt_identity::IdentityError> {
        self.identity.current(held, credential).await
    }

    async fn principal(&self, actor: &Actor) -> Result<Principal, ActorRejection> {
        match actor {
            Actor::System { .. } | Actor::Integration { .. } => Ok(Principal::system()),
            Actor::User { user_id } => self
                .identity
                .principal_for(*user_id, PrincipalKind::Session)
                .await
                .map_err(|error| {
                    tracing::warn!(%error, "the job actor check could not read identity");
                    ActorRejection::Unavailable("identity could not be read".to_owned())
                })?
                .ok_or(ActorRejection::Inactive),
            // `context` delegates agents to identity first; fail closed if one ever arrives here.
            Actor::Agent { .. } => Err(ActorRejection::GrantRevoked),
        }
    }
}

impl ActorGuard for IdentityActorGuard {
    fn context<'a>(&'a self, job: JobActor<'a>) -> BoxFuture<'a, Result<Ctx, ActorRejection>> {
        Box::pin(async move {
            if matches!(job.actor, Actor::Agent { .. }) {
                // The grant check of ADR-0009 (KR9): the context carries the agent principal.
                return self.identity.agent_job_context(job).await;
            }
            let principal = self.principal(job.actor).await?;
            Ctx::builder(job.actor.clone(), principal, job.clock.clone())
                .correlation_id(job.correlation_id)
                .deadline(job.deadline)
                .build()
                .map_err(|error| ActorRejection::Unavailable(error.to_string()))
        })
    }
}
