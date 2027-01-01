//! `actor/resolve`: what the actor of a job or an event may do now (work without a request asks
//! before every attempt), or the caller of a request that takes longer than its text is valid. The
//! plugin only says who; what they may do is read here.

use std::sync::Arc;
use std::time::Duration;

use wrapt_core::ErrorCode;
use wrapt_core::id::CorrelationId;
use wrapt_core::principal::{Principal, PrincipalKind, SYSTEM_USER_ID};
use wrapt_core::time::Timestamp;
use wrapt_jobs::{ActorGuard as _, ActorRejection, JobActor};
use wrapt_plugin_link::wire::{ResolveActor, ResolvedActor};
use wrapt_plugin_link::{Caller, Sealer};

use super::asker::{Accepted, no_more_than};
use super::{Refused, Services};

/// How long the actor of a piece of work stays resolved; the plugin asks before each attempt.
const RESOLVED_FOR: Duration = Duration::from_secs(30);

enum Active {
    Yes(Box<Caller>),
    No(&'static str, String),
}

pub(super) async fn resolve(
    services: &Services,
    sealer: &Sealer,
    question: ResolveActor,
) -> Result<ResolvedActor, Refused> {
    let active = match question {
        ResolveActor::Again(text) => again(services, sealer, &text).await?,
        ResolveActor::Stored {
            actor,
            correlation_id,
        } => stored(services, &actor, correlation_id).await?,
    };
    Ok(match active {
        Active::Yes(caller) => ResolvedActor::Active(sealer.seal(&caller, services.clock.now())),
        Active::No(code, message) => ResolvedActor::Refused {
            code: code.to_owned(),
            message,
        },
    })
}

fn unavailable(error: impl std::fmt::Display) -> Refused {
    tracing::warn!(%error, "a plugin's caller cannot be checked");
    Refused::new(
        ErrorCode::ServiceUnavailable,
        "The caller cannot be checked now.",
    )
}

async fn again(services: &Services, sealer: &Sealer, text: &str) -> Result<Active, Refused> {
    let old = sealer
        .open_to_renew(text, services.clock.now())
        .map_err(|e| Refused::new(ErrorCode::Forbidden, e.to_string()))?;
    Ok(match current(services, &old).await? {
        Some(principal) => Active::Yes(Box::new(Caller {
            principal: Arc::new(principal),
            ..old
        })),
        None => Active::No(
            "credential_ended",
            "the caller may not act any more".to_owned(),
        ),
    })
}

/// What the caller of an older text may do now.
async fn current(services: &Services, old: &Caller) -> Result<Option<Principal>, Refused> {
    let credential = old.credential.as_ref().map(|c| c.id);
    let through = old.principal.plugin_id.as_deref();
    let Some(other) = through.and_then(|id| services.program(id)) else {
        // An account of a service plugin carries the name of a plugin as well. Anybody else with
        // one came through a program that was removed since.
        if through.is_some() && old.principal.kind != PrincipalKind::ServiceAccount {
            return Ok(None);
        }
        let current = services.guard.current(&old.principal, credential).await;
        return current.map_err(unavailable);
    };
    // They came through another plugin, by a contract, and must not get more than that one has.
    if !other.enabled {
        return Ok(None);
    }
    let accepted = Accepted::of(&other.manifest);
    let now = if old.principal.user_id == SYSTEM_USER_ID {
        services.account_of(&accepted).await?
    } else {
        let mut held = (*old.principal).clone();
        held.plugin_id = None;
        let current = services.guard.current(&held, credential).await;
        let Some(principal) = current.map_err(unavailable)? else {
            return Ok(None);
        };
        services.through(&accepted, &principal).await?
    };
    Ok(Some(no_more_than(now, &old.principal)))
}

async fn stored(
    services: &Services,
    actor: &wrapt_core::Actor,
    correlation_id: Option<CorrelationId>,
) -> Result<Active, Refused> {
    let now = services.clock.now();
    let until = jiff::SignedDuration::try_from(RESOLVED_FOR).ok();
    let deadline = until
        .and_then(|d| now.as_jiff().checked_add(d).ok())
        .map_or(now, Timestamp::from_jiff);
    let asked = JobActor {
        actor,
        correlation_id: correlation_id.unwrap_or_else(CorrelationId::new),
        clock: &services.clock,
        deadline,
    };
    match services.guard.context(asked).await {
        // The plugin names them; nobody asked.
        Ok(cx) => Ok(Active::Yes(Box::new(Caller {
            asked_at: None,
            ..Caller::of(&cx)
        }))),
        Err(e @ ActorRejection::GrantRevoked) => Ok(Active::No("grant_revoked", e.to_string())),
        Err(e @ ActorRejection::Inactive) => Ok(Active::No("actor_inactive", e.to_string())),
        Err(ActorRejection::Unavailable(error)) => Err(unavailable(error)),
    }
}
