//! Who may use the personal endpoints (saved views, preferences; plan D12, D13): browser
//! sessions, and tokens that hold `harness:read` (to read) or `harness:write` (to write).
//! Agents never: these are a person's own settings.

use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_core::Ctx;
use wrapt_core::actor::ActorKind;
use wrapt_core::principal::{ModuleName, PolicyMode, Principal, PrincipalKind, Scope, ScopeLevel};
use wrapt_shell_api::ShellError;

/// What the caller wants to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Read,
    Write,
}

/// Checks that `cx` may use a personal endpoint at `level`.
///
/// # Errors
/// [`ShellError::Forbidden`] for an agent, or a token without `harness:read|write`.
pub(crate) fn require_personal(cx: &Ctx, level: Level) -> Result<(), ShellError> {
    let principal = cx.principal();
    if principal.is_system() {
        return Ok(());
    }
    if principal.kind == PrincipalKind::Agent
        || principal.agent.is_some()
        || principal.plugin_id.is_some()
        || cx.actor().kind() == ActorKind::Agent
    {
        return Err(ShellError::Forbidden);
    }
    let Some(scopes) = &principal.scopes else {
        return Ok(());
    };
    let needed = match level {
        Level::Read => ScopeLevel::Read,
        Level::Write => ScopeLevel::Write,
    };
    let ok = "harness"
        .parse::<ModuleName>()
        .is_ok_and(|m| scopes.grants_module(m, needed));
    if ok {
        Ok(())
    } else {
        Err(ShellError::Forbidden)
    }
}

/// Applies the agent write policy for `<module>:write` (ADR-0009): a caller that is not an agent,
/// or whose policy is `direct`, passes. `deny` and every gating mode (`review`, `direct_above`,
/// `record_only`) are refused until the proposal gate arrives with SV8b.
///
/// # Errors
/// [`ShellError::PolicyRefused`] naming the scope and the policy.
pub(crate) fn require_direct_write(
    principal: &Principal,
    module: &'static str,
) -> Result<(), ShellError> {
    let scope = Scope::Module {
        module: module
            .parse::<ModuleName>()
            .map_err(|e| ShellError::Internal(format!("`{module}` is not a module name: {e}")))?,
        level: ScopeLevel::Write,
    };
    let mode = match agent_write_policy(principal, scope) {
        WriteDecision::Apply => return Ok(()),
        WriteDecision::Deny => PolicyMode::Deny,
        WriteDecision::Gate(mode) => mode,
    };
    Err(ShellError::PolicyRefused(format!(
        "the agent's write policy for `{scope}` is `{}`; only `direct` applies a write without review",
        mode.as_str()
    )))
}
