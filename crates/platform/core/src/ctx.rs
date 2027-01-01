//! The request context every service method takes (ADR-0002).
//!
//! `Ctx` carries the actor, the resolved [`Principal`] (ADR-0009), request and correlation ids, the
//! clock and a deadline. It is built through [`Ctx::builder`], which checks that the actor and the
//! principal name the same user, or through [`Ctx::system`] for platform components. The principal
//! is plain data held in an `Arc`; `wrapt-authz` decides with it.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::actor::Actor;
use crate::error::{ErrorCode, HasErrorCode};
use crate::id::{CorrelationId, RequestId};
use crate::principal::{Principal, SYSTEM_USER_ID};
use crate::time::{Clock, Timestamp};

/// The credential of a request: what repeated requests are told apart by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    /// The session, token or grant.
    pub id: Uuid,
    /// Changes whenever what the credential may do changes.
    pub fingerprint: String,
}

/// How work began. Work that takes longer than a request asks with it whether the caller may
/// still act.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Origin {
    /// The credential, when it began as a request with one.
    pub credential: Option<Credential>,
    /// When they asked for it. `None`: a plugin named them, and nobody waits.
    pub asked_at: Option<Timestamp>,
}

/// Request context. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Ctx {
    actor: Actor,
    principal: Arc<Principal>,
    request_id: RequestId,
    correlation_id: CorrelationId,
    clock: Arc<dyn Clock>,
    deadline: Option<Timestamp>,
    origin: Option<Arc<Origin>>,
}

impl Ctx {
    /// Starts building a context for `actor` acting as `principal`, using `clock`.
    #[must_use]
    pub fn builder(
        actor: Actor,
        principal: impl Into<Arc<Principal>>,
        clock: Arc<dyn Clock>,
    ) -> CtxBuilder {
        CtxBuilder {
            actor,
            principal: principal.into(),
            clock,
            request_id: None,
            correlation_id: None,
            deadline: None,
            origin: None,
        }
    }

    /// A context for a platform component: the system actor and [`Principal::system`].
    #[must_use]
    pub fn system(component: impl Into<String>, clock: Arc<dyn Clock>) -> Self {
        let request_id = RequestId::new();
        Self {
            actor: Actor::System {
                user_id: SYSTEM_USER_ID,
                component: component.into(),
            },
            principal: Arc::new(Principal::system()),
            request_id,
            correlation_id: CorrelationId::from(request_id),
            clock,
            deadline: None,
            origin: None,
        }
    }

    /// The resolved caller.
    #[must_use]
    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    /// Who is acting.
    #[must_use]
    pub const fn actor(&self) -> &Actor {
        &self.actor
    }

    /// The request id (ADR-0004).
    #[must_use]
    pub const fn request_id(&self) -> RequestId {
        self.request_id
    }

    /// The correlation id (ADR-0006); defaults to the request id.
    #[must_use]
    pub const fn correlation_id(&self) -> CorrelationId {
        self.correlation_id
    }

    /// The injected clock.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// The current time from the injected clock.
    #[must_use]
    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// The absolute deadline, if any.
    #[must_use]
    pub const fn deadline(&self) -> Option<Timestamp> {
        self.deadline
    }

    /// How the work began. `None` when no request began it, such as in a job of the worker: then
    /// nobody waits for it, whoever it is for.
    #[must_use]
    pub fn origin(&self) -> Option<&Origin> {
        self.origin.as_deref()
    }

    /// Whether the deadline has passed according to the clock.
    #[must_use]
    pub fn deadline_exceeded(&self) -> bool {
        self.deadline.is_some_and(|d| self.now() >= d)
    }
}

/// Builder for [`Ctx`].
#[derive(Debug)]
pub struct CtxBuilder {
    actor: Actor,
    principal: Arc<Principal>,
    clock: Arc<dyn Clock>,
    request_id: Option<RequestId>,
    correlation_id: Option<CorrelationId>,
    deadline: Option<Timestamp>,
    origin: Option<Arc<Origin>>,
}

impl CtxBuilder {
    /// Uses a client-sent request id (`X-Request-Id`, ADR-0004) instead of generating one.
    #[must_use]
    pub const fn request_id(mut self, id: RequestId) -> Self {
        self.request_id = Some(id);
        self
    }

    /// Overrides the correlation id (workflow run, loop run, ...).
    #[must_use]
    pub const fn correlation_id(mut self, id: CorrelationId) -> Self {
        self.correlation_id = Some(id);
        self
    }

    /// Sets an absolute deadline.
    #[must_use]
    pub const fn deadline(mut self, deadline: Timestamp) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// Says how the work began.
    #[must_use]
    pub fn origin(mut self, origin: Origin) -> Self {
        self.origin = Some(Arc::new(origin));
        self
    }

    /// Builds the context.
    ///
    /// # Errors
    /// [`CtxError::ActorMismatch`] when the actor and the principal name different users.
    pub fn build(self) -> Result<Ctx, CtxError> {
        if self.actor.user_id() != self.principal.user_id {
            return Err(CtxError::ActorMismatch);
        }
        let request_id = self.request_id.unwrap_or_else(RequestId::new);
        let correlation_id = self
            .correlation_id
            .unwrap_or_else(|| CorrelationId::from(request_id));
        Ok(Ctx {
            actor: self.actor,
            principal: self.principal,
            request_id,
            correlation_id,
            clock: self.clock,
            deadline: self.deadline,
            origin: self.origin,
        })
    }
}

/// A context that cannot be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CtxError {
    /// The actor and the principal name different users: a programming error in the caller.
    #[error("the actor and the principal name different users")]
    ActorMismatch,
}

impl HasErrorCode for CtxError {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::Internal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::Actor;
    use crate::id::{CorrelationId, RequestId, UserId};
    use crate::principal::{PrincipalKind, Role};
    use crate::time::{ManualClock, Timestamp};
    use std::sync::Arc;

    fn actor() -> Actor {
        Actor::User {
            user_id: UserId::new(),
        }
    }

    fn principal_of(a: &Actor) -> Principal {
        Principal::new(a.user_id(), Role::Member, PrincipalKind::Session)
    }

    fn ctx_of(a: Actor) -> CtxBuilder {
        let p = principal_of(&a);
        Ctx::builder(a, p, clock())
    }

    fn clock() -> Arc<ManualClock> {
        Arc::new(ManualClock::new(
            "2026-10-20T13:06:11.402Z".parse().unwrap(),
        ))
    }

    #[test]
    fn defaults_generate_request_id_and_reuse_it_as_correlation_id() {
        let a = actor();
        let ctx = ctx_of(a.clone()).build().unwrap();
        assert_eq!(ctx.actor(), &a);
        assert_eq!(ctx.correlation_id().as_uuid(), ctx.request_id().as_uuid());
        assert!(ctx.deadline().is_none());
        let other = ctx_of(a).build().unwrap();
        assert_ne!(ctx.request_id(), other.request_id());
    }

    #[test]
    fn client_request_id_is_used_and_becomes_correlation_id() {
        let rid = RequestId::new();
        let ctx = ctx_of(actor()).request_id(rid).build().unwrap();
        assert_eq!(ctx.request_id(), rid);
        assert_eq!(ctx.correlation_id(), CorrelationId::from(rid));
    }

    #[test]
    fn explicit_correlation_id_and_deadline_override() {
        let cid = CorrelationId::new();
        let dl: Timestamp = "2026-10-20T13:07:00Z".parse().unwrap();
        let rid = RequestId::new();
        let ctx = ctx_of(actor())
            .correlation_id(cid)
            .request_id(rid)
            .deadline(dl)
            .build()
            .unwrap();
        assert_eq!(ctx.correlation_id(), cid);
        assert_eq!(ctx.request_id(), rid);
        assert_eq!(ctx.deadline(), Some(dl));
    }

    #[test]
    fn now_reads_the_injected_clock() {
        let c = clock();
        let ctx = {
            let a = actor();
            let p = principal_of(&a);
            Ctx::builder(a, p, c.clone())
        }
        .build()
        .unwrap();
        assert_eq!(ctx.now().to_string(), "2026-10-20T13:06:11.402Z");
        c.advance(jiff::SignedDuration::from_secs(60));
        assert_eq!(ctx.now().to_string(), "2026-10-20T13:07:11.402Z");
    }

    #[test]
    fn deadline_exceeded_uses_the_clock() {
        let c = clock();
        let dl: Timestamp = "2026-10-20T13:06:30Z".parse().unwrap();
        let ctx = {
            let a = actor();
            let p = principal_of(&a);
            Ctx::builder(a, p, c.clone())
        }
        .deadline(dl)
        .build()
        .unwrap();
        assert!(!ctx.deadline_exceeded());
        c.advance(jiff::SignedDuration::from_secs(30));
        assert!(ctx.deadline_exceeded());
    }

    #[test]
    fn ctx_is_clone_send_sync() {
        fn assert_traits<T: Clone + Send + Sync>() {}
        assert_traits::<Ctx>();
        let ctx = ctx_of(actor()).build().unwrap();
        let copy = ctx.clone();
        assert_eq!(copy.request_id(), ctx.request_id());
    }

    #[test]
    fn builder_takes_the_principal() {
        let a = actor();
        let p = principal_of(&a);
        let ctx = Ctx::builder(a, p.clone(), clock()).build().unwrap();
        assert_eq!(ctx.principal(), &p);
    }

    #[test]
    fn actor_principal_mismatch_is_an_error() {
        let p = principal_of(&actor());
        let err = Ctx::builder(actor(), p, clock()).build().unwrap_err();
        assert_eq!(err, CtxError::ActorMismatch);
        assert_eq!(err.error_code(), ErrorCode::Internal);
    }

    #[test]
    fn agreeing_agent_and_system_actors_are_fine() {
        use crate::actor::{AgentInfo, AgentKind};
        use crate::id::GrantId;
        let u = UserId::new();
        let agent = Actor::Agent {
            user_id: u,
            agent: AgentInfo {
                kind: AgentKind::Thread,
                reference: "TH-1".parse().unwrap(),
                grant_id: GrantId::new(),
                provider: "claude_code".into(),
            },
        };
        let p = Principal::new(u, Role::Member, PrincipalKind::Agent);
        assert!(Ctx::builder(agent, p, clock()).build().is_ok());
        let sys = Actor::System {
            user_id: SYSTEM_USER_ID,
            component: "outbox_publisher".into(),
        };
        assert!(
            Ctx::builder(sys, Principal::system(), clock())
                .build()
                .is_ok()
        );
    }

    #[test]
    fn system_ctx_uses_the_system_user_and_principal() {
        let ctx = Ctx::system("outbox_publisher", clock());
        assert_eq!(ctx.actor().user_id(), SYSTEM_USER_ID);
        assert_eq!(
            ctx.actor(),
            &Actor::System {
                user_id: SYSTEM_USER_ID,
                component: "outbox_publisher".into()
            }
        );
        assert_eq!(ctx.principal(), &Principal::system());
        assert_eq!(ctx.correlation_id().as_uuid(), ctx.request_id().as_uuid());
    }

    #[test]
    fn clone_shares_the_principal() {
        let ctx = ctx_of(actor()).build().unwrap();
        let copy = ctx.clone();
        assert!(Arc::ptr_eq(&ctx.principal, &copy.principal));
    }
}
