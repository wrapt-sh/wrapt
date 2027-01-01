//! The actor hook for agent jobs (ADR-0012 plan D8): a job enqueued by an agent runs with the
//! agent's principal while its grant lives, and is discarded once the grant is gone.
//!
//! The composition root's `ActorGuard` delegates `Actor::Agent` here; every other actor is its own
//! business.

use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_jobs::{ActorRejection, JobActor};

use crate::agents::{Lock, load_grant};
use crate::{Identity, IdentityError, SCHEMA};

/// Fixed so that no database detail reaches the job's error record.
const UNAVAILABLE: &str = "the agent grant could not be checked";

impl Identity {
    /// The context for one attempt of a job whose actor is an agent: the grant is loaded by id (no
    /// token is needed), checked as resolution checks it (unrevoked, unexpired, current epoch, not
    /// frozen) and the principal is built as resolution builds it, minus the listener and the
    /// sandbox. The context carries the job's correlation id, its deadline and the agent actor.
    ///
    /// # Errors
    /// [`ActorRejection::GrantRevoked`] for a missing, revoked, expired or stale grant (or one of
    /// another user than the actor's), [`ActorRejection::Inactive`] when the user is inactive or a
    /// guest, [`ActorRejection::Unavailable`] for a database failure or an actor that is not an
    /// agent (the composition root only delegates agents).
    pub async fn agent_job_context(&self, job: JobActor<'_>) -> Result<Ctx, ActorRejection> {
        let Actor::Agent { user_id, agent } = job.actor else {
            return Err(ActorRejection::Unavailable(
                "agent_job_context was called for an actor that is not an agent".to_owned(),
            ));
        };
        match self
            .agent_job_principal(*user_id, agent.grant_id.as_uuid(), job.clock.now())
            .await
        {
            Ok(Ok(principal)) => Ctx::builder(job.actor.clone(), principal, job.clock.clone())
                .correlation_id(job.correlation_id)
                .deadline(job.deadline)
                .build()
                .map_err(|_| ActorRejection::GrantRevoked),
            Ok(Err(rejection)) => Err(rejection),
            Err(error) => {
                tracing::warn!(%error, "agent job actor check failed");
                Err(ActorRejection::Unavailable(UNAVAILABLE.to_owned()))
            }
        }
    }

    async fn agent_job_principal(
        &self,
        actor_user: UserId,
        grant: uuid::Uuid,
        now: wrapt_core::time::Timestamp,
    ) -> Result<Result<wrapt_core::Principal, ActorRejection>, IdentityError> {
        Ok(self
            .live_grant_principal(Some(actor_user), grant, false, now)
            .await?
            .map(|(principal, _)| principal))
    }

    /// Reads the grant now (never from a cache), checks it as resolution does and builds the
    /// principal from the owner's current state. `owner` must match the grant's user when given;
    /// `worker_only` refuses any grant that is not [`Binding::Worker`].
    pub(crate) async fn live_grant_principal(
        &self,
        owner: Option<UserId>,
        grant: uuid::Uuid,
        worker_only: bool,
        now: wrapt_core::time::Timestamp,
    ) -> Result<Result<(wrapt_core::Principal, Actor), ActorRejection>, IdentityError> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let row = load_grant(&mut tx, grant, Lock::None).await?;
        tx.rollback().await?;
        let Some(row) = row else {
            return Ok(Err(ActorRejection::GrantRevoked));
        };
        if owner.is_some_and(|u| row.on_behalf_of != u.as_uuid())
            || !self.grant_is_live(&row, now).await?
        {
            return Ok(Err(ActorRejection::GrantRevoked));
        }
        if worker_only && row.binding != "worker" {
            return Ok(Err(ActorRejection::Unavailable(
                "the grant is not a worker grant".to_owned(),
            )));
        }
        let Some(principal) = self.agent_principal(&row).await? else {
            return Ok(Err(ActorRejection::Inactive));
        };
        let actor = row.into_grant()?.actor();
        Ok(Ok((principal, actor)))
    }

    /// The context for a Loops run's agent work (AG7 D3): the principal of the live
    /// [`Binding::Worker`] grant `grant_id`, built as [`agent_job_context`](Self::agent_job_context)
    /// builds it (the owner's current principal narrowed by the grant's scopes and classes, with
    /// its toolsets and write policies), with the agent actor (`LoopRun` for an `L-` subject, `Ask`
    /// for an `ask:` subject, ADR-0129).
    ///
    /// Nothing is cached: the grant and the owner are read on every call, so a revoked, expired
    /// or frozen grant, or an owner who lost a class or became inactive, changes the very next
    /// context. Callers ask again before each service call and tool dispatch instead of keeping
    /// the context. `cx` must be the platform's (system) context; its correlation id and
    /// deadline carry over.
    ///
    /// # Errors
    /// As [`agent_job_context`](Self::agent_job_context) ([`ActorRejection::GrantRevoked`],
    /// [`ActorRejection::Inactive`], [`ActorRejection::Unavailable`]); `Unavailable` also for a
    /// caller that is not the system and for a grant that is not a worker grant.
    pub async fn worker_context(
        &self,
        cx: &Ctx,
        grant_id: wrapt_core::id::GrantId,
    ) -> Result<Ctx, ActorRejection> {
        if !cx.principal().is_system() {
            return Err(ActorRejection::Unavailable(
                "only the platform builds a worker context".to_owned(),
            ));
        }
        match self
            .live_grant_principal(None, grant_id.as_uuid(), true, cx.now())
            .await
        {
            Ok(Ok((principal, actor))) => {
                let builder = Ctx::builder(actor, principal, cx.clock().clone())
                    .correlation_id(cx.correlation_id());
                match cx.deadline() {
                    Some(deadline) => builder.deadline(deadline),
                    None => builder,
                }
                .build()
                .map_err(|_| ActorRejection::GrantRevoked)
            }
            Ok(Err(rejection)) => Err(rejection),
            Err(error) => {
                tracing::warn!(%error, "worker grant check failed");
                Err(ActorRejection::Unavailable(UNAVAILABLE.to_owned()))
            }
        }
    }
}
