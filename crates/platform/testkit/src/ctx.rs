//! Context helpers for tests: a fixed clock and a user's request context.

use std::sync::Arc;

use wrapt_core::actor::Actor;
use wrapt_core::ctx::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, ManualClock, Timestamp};

/// A manual clock fixed at a fictional instant (2026-10-20T13:06:11Z).
#[must_use]
pub fn manual_clock() -> Arc<ManualClock> {
    let start: Timestamp = "2026-10-20T13:06:11Z"
        .parse()
        .unwrap_or_else(|_| unreachable!("a valid literal"));
    Arc::new(ManualClock::new(start))
}

/// A request context for a user actor with a fresh [`UserId`] and a member session principal,
/// reading time from `clock`.
#[must_use]
pub fn user_ctx(clock: Arc<ManualClock>) -> Ctx {
    let principal = Principal::new(UserId::new(), Role::Member, PrincipalKind::Session);
    ctx_for(principal, clock)
}

/// A request context for a user actor acting as `principal`, reading time from `clock`.
#[must_use]
pub fn ctx_for(principal: Principal, clock: Arc<ManualClock>) -> Ctx {
    let clock: Arc<dyn Clock> = clock;
    let actor = Actor::User {
        user_id: principal.user_id,
    };
    Ctx::builder(actor, principal, clock)
        .build()
        .unwrap_or_else(|_| unreachable!("the actor is built from the principal's user"))
}

/// A request context for a platform component: the system actor and principal.
#[must_use]
pub fn system_ctx(clock: Arc<ManualClock>) -> Ctx {
    let clock: Arc<dyn Clock> = clock;
    Ctx::system("test", clock)
}
