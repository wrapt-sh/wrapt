//! `actor/resolve`: what the actor of a job or an event may do now (work without a request asks
//! before every attempt), or the caller of a request that takes longer than its text is valid. The
//! plugin only says who; what they may do is read here.

use std::sync::Arc;
use std::time::Duration;

use wrapt_core::ErrorCode;
use wrapt_core::id::CorrelationId;
use wrapt_core::principal::{Principal, PrincipalKind};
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

/// What the caller of an older text may do now. Three things are asked again: whoever it began
/// with, by the session, token, account or grant they came with; every plugin on the way; and
/// nobody gets back what the text did not have.
async fn current(services: &Services, old: &Caller) -> Result<Option<Principal>, Refused> {
    let held = &*old.principal;
    let Some(begun) = began_with(services, old).await? else {
        return Ok(None);
    };
    let begun = Principal {
        came_through: held.came_through.clone(),
        ..begun
    };
    let now = services.along(&begun).await?;
    // The text of somebody who came straight here has all of their rights, and may have more now.
    Ok(now.map(|now| match held.came_through.is_empty() {
        true => now,
        false => no_more_than(now, held),
    }))
}

/// Whoever stands at the beginning of the way, as they are now.
async fn began_with(services: &Services, old: &Caller) -> Result<Option<Principal>, Refused> {
    let held = &*old.principal;
    // The work of the first plugin itself, which has no credential. The account of a plugin that
    // runs elsewhere has one, and ends with it.
    if let Some(first) = held.came_through.first()
        && held.kind == PrincipalKind::ServiceAccount
        && held.plugin_id.as_ref() == Some(first)
        && old.credential.is_none()
    {
        let Some(plugin) = services.program(first) else {
            return Ok(None);
        };
        let account = services.account_of(&Accepted::of(&plugin.manifest)).await?;
        return Ok(Some(account));
    }
    let mut person = held.clone();
    person.came_through.clear();
    if person.kind != PrincipalKind::ServiceAccount && !held.came_through.is_empty() {
        person.plugin_id = None;
    }
    let credential = old.credential.as_ref().map(|c| c.id);
    let current = services.guard.current(&person, credential).await;
    current.map_err(unavailable)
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
