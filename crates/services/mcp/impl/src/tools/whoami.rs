//! `wrapt.whoami` (plan D14): who the caller is and what it may use.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_authz::effective_classes;
use wrapt_core::principal::{ModuleName, Principal, PrincipalKind, ScopeLevel};
use wrapt_core::refs::Ref;
use wrapt_identity::Identity;
use wrapt_mcp_api::{ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};

use super::{PlatformDeps, parse_args};
use crate::projects::ProjectsInfo;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Input {}

#[derive(Serialize, JsonSchema)]
struct User {
    /// The user id.
    id: String,
    /// The handle, such as `@maya`.
    handle: String,
    /// The display name.
    display_name: String,
    /// `admin`, `member` or `guest`.
    role: String,
}

#[derive(Serialize, JsonSchema)]
struct Subject {
    /// The thread or loop-run reference, such as `TH-3`.
    #[serde(rename = "ref")]
    reference: String,
    /// `thread` or `loop_run`.
    kind: String,
}

#[derive(Serialize, JsonSchema)]
struct Agent {
    /// The user the agent acts for.
    on_behalf_of: String,
    /// What the agent works on.
    subject: Subject,
    /// The grant id.
    grant_id: String,
    /// Write policy per write scope (`*` is every other write).
    write_policies: Value,
    /// The entities the agent is limited to, or null for no limit.
    resource_limit: Option<Vec<String>>,
    /// When the grant expires.
    expires_at: String,
    /// The project the grant is bound to (its slug), when it is bound to one.
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct ProjectOut {
    /// The project slug.
    slug: String,
    /// The display name.
    name: String,
    /// Your role in it: `admin` or `member`.
    role: String,
}

#[derive(Serialize, JsonSchema)]
struct ModuleOffOut {
    /// The project slug.
    project: String,
    /// The module switched off there; its tools are not offered to a grant bound to the project.
    module: String,
}

#[derive(Serialize, JsonSchema)]
struct Output {
    /// The user the caller acts as.
    user: User,
    /// `pat` or `agent`.
    kind: String,
    /// The scopes held, sorted.
    scopes: Vec<String>,
    /// The data classes the caller may see.
    data_classes: Vec<String>,
    /// The toolsets the caller sees.
    toolsets: Vec<String>,
    /// The grant, for an agent; null otherwise.
    agent: Option<Agent>,
    /// Outbound-network allowances; null until the egress proxy exists.
    egress: Option<Value>,
    /// Spending budget; null until metering exists.
    budget: Option<Value>,
    /// The projects you reach (absent while project isolation is off).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    projects: Vec<ProjectOut>,
    /// Modules switched off in those projects (absent when none is).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    modules_off: Vec<ModuleOffOut>,
}

fn input() -> schemars::Schema {
    schemars::schema_for!(Input)
}

fn output() -> schemars::Schema {
    schemars::schema_for!(Output)
}

/// The toolsets `principal` sees: `core` always, and for an agent only those its grant opened;
/// a toolset is only listed when the scopes reach its module (write toolsets need `write`).
fn toolsets(principal: &Principal) -> Vec<String> {
    let Some(scopes) = &principal.scopes else {
        return Vec::new();
    };
    Toolset::ALL
        .iter()
        .filter(|t| {
            let Some(module) = t.module() else {
                return true;
            };
            if principal.kind == PrincipalKind::Agent
                && !principal
                    .agent
                    .as_ref()
                    .is_some_and(|a| a.toolsets.contains(t.id()))
            {
                return false;
            }
            let level = if t.is_write() {
                ScopeLevel::Write
            } else {
                ScopeLevel::Read
            };
            module
                .parse::<ModuleName>()
                .is_ok_and(|m| scopes.grants_module(m, level))
        })
        .map(|t| t.id().to_owned())
        .collect()
}

fn subject_kind(subject: &Ref) -> &'static str {
    match subject {
        Ref::Key(k) if k.key.prefix().as_str() == "TH" => "thread",
        _ => "loop_run",
    }
}

fn agent(principal: &Principal, project: Option<String>) -> Result<Option<Agent>, ToolError> {
    let Some(agent) = &principal.agent else {
        return Ok(None);
    };
    let write_policies = serde_json::to_value(&agent.policies)
        .map_err(|_| ToolError::new(wrapt_core::ErrorCode::Internal, "internal error"))?;
    Ok(Some(Agent {
        on_behalf_of: principal.user_id.to_string(),
        subject: Subject {
            reference: agent.subject.to_string(),
            kind: subject_kind(&agent.subject).to_owned(),
        },
        grant_id: agent.grant_id.to_string(),
        write_policies,
        resource_limit: agent
            .resource_limit
            .as_ref()
            .map(|l| l.entities().map(|e| e.reference.to_string()).collect()),
        expires_at: agent.expires_at.to_string(),
        project,
    }))
}

async fn run(
    identity: &Identity,
    projects: Option<&dyn ProjectsInfo>,
    call: ToolCall,
) -> Result<ToolOutput, ToolError> {
    let Input {} = parse_args(&call)?;
    let me = identity.me(&call.cx).await?;
    let principal = call.cx.principal();
    let mut scopes: Vec<String> = principal
        .scopes
        .iter()
        .flat_map(|s| s.iter().map(ToString::to_string))
        .collect();
    scopes.sort();
    // projects and the modules switched off in them: only while isolation is on (a scoped
    // principal), so the answer is unchanged otherwise
    let briefs = match projects {
        Some(info) if principal.projects.is_scoped() => info.briefs(&call.cx).await?,
        _ => Vec::new(),
    };
    let slug_of = |id: uuid::Uuid| {
        briefs
            .iter()
            .find(|b| b.id == id)
            .map_or_else(|| id.to_string(), |b| b.slug.clone())
    };
    let bound = principal.agent.as_ref().and_then(|a| a.project);
    let modules_off: Vec<ModuleOffOut> = principal
        .modules_off
        .iter()
        .filter(|off| bound.is_none_or(|p| off.project == p))
        .filter(|off| briefs.iter().any(|b| b.id == off.project))
        .map(|off| ModuleOffOut {
            project: slug_of(off.project),
            module: off.module.clone(),
        })
        .collect();
    let out = Output {
        user: User {
            id: me.user.id.to_string(),
            handle: me.user.handle,
            display_name: me.user.display_name,
            role: me.role.as_str().to_owned(),
        },
        kind: match principal.kind {
            PrincipalKind::Pat => "pat",
            PrincipalKind::Agent => "agent",
            // The gateway guard refuses every other kind before a tool runs.
            _ => "other",
        }
        .to_owned(),
        scopes,
        data_classes: effective_classes(principal)
            .iter()
            .map(|c| c.as_str().to_owned())
            .collect(),
        toolsets: toolsets(principal),
        agent: agent(principal, bound.map(slug_of))?,
        egress: None,
        budget: None,
        projects: briefs
            .iter()
            .map(|b| ProjectOut {
                slug: b.slug.clone(),
                name: b.name.clone(),
                role: b.role.clone(),
            })
            .collect(),
        modules_off,
    };
    let value = serde_json::to_value(out)
        .map_err(|_| ToolError::new(wrapt_core::ErrorCode::Internal, "internal error"))?;
    Ok(ToolOutput::ok(value))
}

pub(super) fn spec(deps: &PlatformDeps, projects: Option<Arc<dyn ProjectsInfo>>) -> ToolSpec {
    let identity = deps.identity.clone();
    ToolSpec {
        name: "wrapt.whoami",
        title: "Who am I",
        description: "whoami, identity, permissions, scopes, toolsets, grant, write policy, \
            data classes, resource limit. Returns the user you act for, how you authenticated, \
            your scopes and data classes, the toolsets you can use and, for an agent, the \
            thread or loop run, the grant, the write policies per scope and the entities you \
            are limited to. Call it first when a tool is missing or a call is refused.",
        toolset: Toolset::Core,
        access: wrapt_mcp_api::Access::Read,
        scopes: &[],
        data_classes: &[],
        external_channel: false,
        untrusted_output: false,
        input,
        output,
        always_load: true,
        expensive: false,
        run_scoped: false,
        handler: Arc::new(move |call| {
            let identity = identity.clone();
            let projects = projects.clone();
            Box::pin(async move { run(&identity, projects.as_deref(), call).await })
        }),
    }
}
