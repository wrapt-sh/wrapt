//! Who sees which tool (plan D10): one function that `tools/list` and `tools/call` both use, so
//! they can never disagree.

use wrapt_core::principal::{DataClass, Principal, PrincipalKind};
use wrapt_mcp_api::{Toolset, tool_admitted};

use crate::registry::RegisteredTool;

/// Whether `tool` is run-scoped for `principal`: the tool declares `run_scoped` and the caller is
/// the agent of a loop run (its grant's subject is `L-<n>/run-<m>`). Such a caller needs neither
/// the tool's module scopes nor a write policy; the tool's module refuses any other run.
#[must_use]
pub fn run_scoped_for(tool: &RegisteredTool, principal: &Principal) -> bool {
    tool.spec().run_scoped
        && principal.kind == PrincipalKind::Agent
        && principal.agent.as_ref().is_some_and(|agent| {
            let subject = agent.subject.to_string();
            subject.starts_with("L-") && subject.contains("/run-")
        })
}

/// Whether `principal` sees `tool`.
///
/// * A session sees nothing (`/mcp` refuses sessions before this is asked).
/// * A personal access token, and a service-tier plugin token (PL8), see every tool whose module
///   scopes they hold.
/// * An agent sees a tool when the toolset is `core` or one of the grant's toolsets, and it holds
///   the tool's module scopes (a write tool carries `<module>:write`).
///
/// When the agent's grant carries an exact tool list (`AgentScope::tools`), the tool must also be
/// admitted by it (`tool_admitted`): listed, callable and invocable in process alike.
///
/// A run-scoped tool (`ToolSpec::run_scoped`) is also visible to the agent of a loop run without
/// the module scopes.
///
/// A bound grant (ADR-0112) does not see the tools of a module switched off in its project.
///
/// `dc:` scopes never hide a tool; a call that needs a class the caller lacks fails with
/// `forbidden` and a hint.
#[must_use]
pub fn visible(tool: &RegisteredTool, principal: &Principal) -> bool {
    let Some(scopes) = &principal.scopes else {
        return false;
    };
    match principal.kind {
        PrincipalKind::Pat => {}
        // A service-tier plugin token (PL8): like a token it sees the tools whose module scopes
        // it holds (its approved scopes); it has no toolsets. Writes are gated for review by
        // the agent ceiling. A service account without the plugin marker sees nothing.
        PrincipalKind::ServiceAccount if principal.plugin_id.is_some() => {}
        PrincipalKind::Agent => {
            let Some(agent) = &principal.agent else {
                return false;
            };
            let toolset = tool.spec().toolset;
            if toolset != Toolset::Core && !agent.toolsets.contains(toolset.id()) {
                return false;
            }
            if let Some(allowed) = &agent.tools {
                let spec = tool.spec();
                if !tool_admitted(allowed, spec.name, spec.toolset, spec.access) {
                    return false;
                }
            }
        }
        PrincipalKind::Session
        | PrincipalKind::ServiceAccount
        | PrincipalKind::Ticket
        | PrincipalKind::System => return false,
    }
    // a tool of a module that is off in the grant's project is not offered at all
    if crate::projects::module_is_off(tool, principal) {
        return false;
    }
    run_scoped_for(tool, principal)
        || tool
            .module_scopes()
            .iter()
            .all(|(module, level)| scopes.grants_module(*module, *level))
}

/// The data classes `tool` needs that `principal` lacks.
#[must_use]
pub fn missing_classes(tool: &RegisteredTool, principal: &Principal) -> Vec<DataClass> {
    tool.required_classes()
        .iter()
        .copied()
        .filter(|class| !principal.data_classes.contains(*class))
        .collect()
}
