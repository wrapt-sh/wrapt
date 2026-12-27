//! [`AuthzError`] and the checks that return it.

use wrapt_core::error::{ErrorCode, HasErrorCode};
use wrapt_core::principal::{ModuleName, Principal, PrincipalKind, Role, ScopeLevel};
use wrapt_core::time::Timestamp;

use crate::decision::{Action, Decision, Reason, Resource, agent_like, decide, is_system};

/// Why an authorization check failed. The messages carry no ids or names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AuthzError {
    /// The resource is missing or not visible to the caller (404).
    #[error("not found")]
    NotFound,
    /// The caller can see the resource but may not do this (403).
    #[error("forbidden")]
    Forbidden(Reason),
    /// The action needs a recent sign-in (403).
    #[error("recent authentication required")]
    StepUpRequired,
    /// A SQL alias or column name is not `[a-z_][a-z0-9_]*` (a programming error).
    #[error("invalid identifier")]
    InvalidIdentifier,
}

impl HasErrorCode for AuthzError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden(_) => ErrorCode::Forbidden,
            Self::StepUpRequired => ErrorCode::StepUpRequired,
            Self::InvalidIdentifier => ErrorCode::Internal,
        }
    }
}

/// [`decide`] as a `Result`: `NotFound` becomes 404, `Forbidden` 403 (ADR-0004).
///
/// # Errors
/// [`AuthzError::NotFound`] or [`AuthzError::Forbidden`].
pub fn require(p: &Principal, action: Action, r: &Resource<'_>) -> Result<(), AuthzError> {
    match decide(p, action, r) {
        Decision::Allow => Ok(()),
        Decision::NotFound => Err(AuthzError::NotFound),
        Decision::Forbidden(reason) => Err(AuthzError::Forbidden(reason)),
    }
}

/// For settings and admin calls without a resource: role admin, not an agent, and `harness:admin`
/// when scoped.
///
/// # Errors
/// [`AuthzError::Forbidden`].
pub fn require_admin(p: &Principal) -> Result<(), AuthzError> {
    if is_system(p) {
        return Ok(());
    }
    if agent_like(p) {
        return Err(AuthzError::Forbidden(Reason::AgentCeiling));
    }
    if p.role != Role::Admin {
        return Err(AuthzError::Forbidden(Reason::Role));
    }
    if let Some(scopes) = &p.scopes {
        let ok = "harness"
            .parse::<ModuleName>()
            .is_ok_and(|m| scopes.grants_module(m, ScopeLevel::Admin));
        if !ok {
            return Err(AuthzError::Forbidden(Reason::Scope));
        }
    }
    Ok(())
}

/// How recent a sign-in must be for a sensitive action (ADR-0009), in nanoseconds.
const STEP_UP_WINDOW_NS: i128 = 15 * 60 * 1_000_000_000;

/// Ok only for a session whose `auth_time` is not after `now` and less than 15 minutes before it.
/// Everything else fails closed, so a PAT can never pass.
///
/// # Errors
/// [`AuthzError::StepUpRequired`].
pub fn require_step_up(p: &Principal, now: Timestamp) -> Result<(), AuthzError> {
    if p.kind != PrincipalKind::Session {
        return Err(AuthzError::StepUpRequired);
    }
    let Some(t) = p.auth_time else {
        return Err(AuthzError::StepUpRequired);
    };
    let age = now.as_nanosecond() - t.as_nanosecond();
    if (0..STEP_UP_WINDOW_NS).contains(&age) {
        Ok(())
    } else {
        Err(AuthzError::StepUpRequired)
    }
}

/// The most items an agent may change in one batch.
const AGENT_BATCH_LIMIT: usize = 20;

/// An agent may not act on more than 20 items at once.
///
/// # Errors
/// [`AuthzError::Forbidden`] for an agent and `n > 20`.
pub fn check_batch(p: &Principal, n: usize) -> Result<(), AuthzError> {
    if agent_like(p) && n > AGENT_BATCH_LIMIT {
        Err(AuthzError::Forbidden(Reason::AgentCeiling))
    } else {
        Ok(())
    }
}
