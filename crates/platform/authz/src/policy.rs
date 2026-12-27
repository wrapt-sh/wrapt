//! What an agent's write policy says about one write (ADR-0009 write policies, ADR-0012).

use wrapt_core::principal::{PolicyMode, Principal, PrincipalKind, Scope};

/// What to do with a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteDecision {
    /// Apply it now (not an agent, or the policy is `direct`).
    Apply,
    /// Refuse it (`deny`).
    Deny,
    /// Hold it back: propose it for review, apply it above a confidence, or only record it. The
    /// mode says which.
    Gate(PolicyMode),
}

/// The policy decision for `principal` writing under `scope`.
///
/// A principal that is not an agent applies. An agent's mode is the policy for the exact scope,
/// else `*`, else `review` (ADR-0012's default); `direct` applies, `deny` refuses, every other
/// mode gates.
#[must_use]
pub fn agent_write_policy(principal: &Principal, scope: Scope) -> WriteDecision {
    // A service-tier plugin token has no grant and so no policy: its writes are always held for
    // review, never applied (PL8 amendment A1).
    if principal.plugin_id.is_some() && principal.agent.is_none() {
        return WriteDecision::Gate(PolicyMode::Review);
    }
    if principal.kind != PrincipalKind::Agent && principal.agent.is_none() {
        return WriteDecision::Apply;
    }
    let mode = principal.agent.as_ref().map_or(PolicyMode::Review, |a| {
        // `get` is the exact scope, else `*`, else review.
        a.policies.get(&scope)
    });
    match mode {
        PolicyMode::Direct => WriteDecision::Apply,
        PolicyMode::Deny => WriteDecision::Deny,
        other => WriteDecision::Gate(other),
    }
}
