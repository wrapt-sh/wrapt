//! The MCP gateway's composition (KR10b D16, ADR-0012 "KR9 as built"): the tool registry, the
//! allowed hosts of each listener and the audit sink over [`AuditWriter`].
//!
//! * [`registry`] builds `ToolRegistry` from the platform tools (`wrapt.whoami`,
//!   `wrapt.get`, `links.list`), `search.query` (ADR-0011 D12) and every [`AppBuilder::mcp_tool`](crate::AppBuilder::mcp_tool)
//!   registration; a refused tool is a [`BuildError`].
//! * [`allowed_hosts`] and [`sandbox_hosts`] are the `Host` authorities rmcp accepts (its
//!   DNS-rebinding check).
//! * [`AuditSink`] turns each [`CallRecord`] into one asynchronous `agent_call` audit row whose
//!   details always pass the content gate: argument values never reach it.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_events::audit::{AuditCategory, AuditDraft, AuditOutcome as RowOutcome, AuditWriter};
use wrapt_mcp::{
    AuditOutcome, CallRecord, InternetDeps, McpAuditSink, PlatformDeps, ToolRegistry,
    internet_tools, platform_tools_with,
};
use wrapt_mcp_api::ToolSpec;

use crate::BuildError;

/// The most argument names an audit row lists.
const MAX_ARG_KEYS: usize = 32;
/// The longest argument name an audit row lists.
const MAX_ARG_KEY_CHARS: usize = 40;
/// The most digits an argument name may hold and still be listed (the content gate refuses a run
/// of seven as a phone number).
const MAX_ARG_KEY_DIGITS: usize = 6;
/// The characters of the arguments' SHA-256 an audit row keeps: 32 hex characters, which the
/// content gate exempts (a 64-character digest can contain a run of seven digits).
const HASH_CHARS: usize = 32;

/// The registry of the platform tools, the internet tools (`internet.fetch` always,
/// `internet.search` only when `internet` carries a search backend) and the tools modules
/// registered.
///
/// # Errors
/// [`BuildError::Mcp`] when the registry refuses a tool.
pub(crate) fn registry(
    deps: &PlatformDeps,
    internet: &InternetDeps,
    projects: Arc<crate::search::LateProjects>,
    extra: Vec<ToolSpec>,
    gate: &crate::plugin_gate::PluginGate,
) -> Result<ToolRegistry, BuildError> {
    let info = projects_info(projects.clone());
    let hidden = gate.clone();
    let registry = ToolRegistry::builder()
        .tools(platform_tools_with(deps, Some(info)))
        .tools(internet_tools(internet))
        .tools(wrapt_search::mcp_tools_with(
            wrapt_search::Search::new(wrapt_search::SearchDeps {
                db: deps.db.clone(),
                graph: deps.graph.clone(),
                projects: Some(projects),
            })
            .with_hidden_modules(Arc::new(move || hidden.disabled_modules())),
        ))
        .tools(extra)
        .build()?;
    // A tool of a plugin that is not enabled is neither offered nor callable (ADR-0115 section 7).
    let gate = gate.clone();
    registry.set_gate(Arc::new({
        let gate = gate.clone();
        move |name| gate.name_enabled(name)
    }));
    // A tool of one of our plugins that is not in this build: the caller learns that, not that
    // nobody knows the tool.
    if crate::absent::owners().next().is_some() {
        let gate = gate.clone();
        registry.set_not_installed(Arc::new(move |name| crate::absent::tool(name, &gate)));
    }
    // The tools of service plugins (PL8 D6): offered while the plugin is enabled, checked against
    // the approved manifest on every listing, held for review when they write.
    registry.add_proxy_source(Arc::new(PluginTools(gate)));
    Ok(registry)
}

/// The tools of service plugins and of plugins that are programs, reached through the plugin gate that holds the plugins service
/// once it is built (the registry is built before the service exists).
struct PluginTools(crate::plugin_gate::PluginGate);

#[async_trait::async_trait]
impl wrapt_mcp_api::ProxyToolSource for PluginTools {
    async fn tools(&self, cx: &Ctx) -> Vec<wrapt_mcp_api::ProxyTool> {
        let Some(plugins) = self.0.service() else {
            return Vec::new();
        };
        let mut tools = wrapt_mcp_api::ProxyToolSource::tools(plugins, cx).await;
        if let Some(programs) = plugins.process_plugins() {
            tools.extend(wrapt_plugins::ProcessTools(programs.clone()).tools().await);
        }
        tools
    }

    async fn call(
        &self,
        tool: &wrapt_mcp_api::ProxyTool,
        call: wrapt_mcp_api::ProxyCall,
    ) -> Result<wrapt_mcp_api::ProxyResult, wrapt_mcp_api::ToolError> {
        let programs = self
            .0
            .service()
            .and_then(wrapt_plugins::Plugins::process_plugins);
        if let Some(programs) = programs.cloned().map(wrapt_plugins::ProcessTools)
            && programs.has(tool)
        {
            return programs.call(tool, call).await;
        }
        match self.0.service() {
            Some(plugins) => wrapt_mcp_api::ProxyToolSource::call(plugins, tool, call).await,
            None => Err(wrapt_mcp_api::ToolError::new(
                wrapt_core::ErrorCode::ServiceUnavailable,
                "plugins are unavailable",
            )),
        }
    }
}

/// The registry lookup the gateway and the in-process invoker share.
pub(crate) fn projects_info(
    projects: Arc<crate::search::LateProjects>,
) -> Arc<dyn wrapt_mcp::ProjectsInfo> {
    Arc::new(McpProjects(projects))
}

/// The projects registry as the MCP gateway reads it (ADR-0112): `wrapt.whoami` lists the
/// caller's projects, and the gateway compares the slug an agent names with its grant's project.
/// The registry refuses agent principals, so it is asked as the person the agent acts for, with
/// the agent's own reach.
pub(crate) struct McpProjects(pub(crate) Arc<crate::search::LateProjects>);

#[async_trait::async_trait]
impl wrapt_mcp::ProjectsInfo for McpProjects {
    async fn briefs(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<wrapt_mcp::ProjectBrief>, wrapt_mcp_api::ToolError> {
        use wrapt_projects_api::{ProjectRole, ProjectStatus, ProjectsService};
        let unavailable = || {
            wrapt_mcp_api::ToolError::new(
                wrapt_core::ErrorCode::ServiceUnavailable,
                "the projects registry is unavailable",
            )
        };
        let projects = self.0.get().ok_or_else(unavailable)?;
        let principal = cx.principal();
        let admin = principal.role == Role::Admin;
        let person = Principal::new(principal.user_id, principal.role, PrincipalKind::Session)
            .with_projects(principal.projects.clone());
        let as_person = Ctx::builder(
            Actor::User {
                user_id: principal.user_id,
            },
            person,
            cx.clock().clone(),
        )
        .build()
        .map_err(|_| unavailable())?;
        let views = projects
            .list(&as_person, admin)
            .await
            .map_err(|_| unavailable())?;
        Ok(views
            .into_iter()
            .filter(|v| v.project.status == ProjectStatus::Active)
            .map(|v| wrapt_mcp::ProjectBrief {
                id: v.project.id.as_uuid(),
                slug: v.project.slug,
                name: v.project.name,
                role: if admin || v.role == Some(ProjectRole::Admin) {
                    "admin"
                } else {
                    "member"
                }
                .to_owned(),
            })
            .collect())
    }

    async fn id_of(&self, key: &str) -> Option<uuid::Uuid> {
        use wrapt_projects_api::ProjectDirectory;
        let projects = self.0.get()?;
        projects
            .find(key)
            .await
            .ok()
            .flatten()
            .map(|r| r.project.id.as_uuid())
    }
}

/// The `Host` authorities the public listener accepts: the authority of `app_origin` (the Vite
/// proxy forwards the browser's `Host` unchanged), the `listen` address and, when it is loopback,
/// `localhost` and the loopback address with its port. Nothing else.
#[must_use]
pub fn allowed_hosts(app_origin: &str, listen: SocketAddr) -> Vec<String> {
    let mut hosts = Vec::new();
    if let Ok(url) = url::Url::parse(app_origin)
        && let Some(host) = url.host_str()
    {
        hosts.push(match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        });
    }
    hosts.extend(listener_hosts(listen));
    dedup(hosts)
}

/// The `Host` authorities the sandbox listener accepts: its own address (and, when loopback, the
/// `localhost` spelling of it).
#[must_use]
pub fn sandbox_hosts(listen: SocketAddr) -> Vec<String> {
    dedup(listener_hosts(listen))
}

fn listener_hosts(listen: SocketAddr) -> Vec<String> {
    let mut hosts = Vec::new();
    if !listen.ip().is_unspecified() {
        hosts.push(listen.to_string());
    }
    if listen.ip().is_loopback() {
        let port = listen.port();
        hosts.push(format!("localhost:{port}"));
        hosts.push(match listen.ip() {
            IpAddr::V4(_) => format!("127.0.0.1:{port}"),
            IpAddr::V6(_) => format!("[::1]:{port}"),
        });
    }
    hosts
}

fn dedup(hosts: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    hosts
        .into_iter()
        .filter(|h| seen.insert(h.clone()))
        .collect()
}

/// Writes one `agent_call` audit row per tool call through the asynchronous [`AuditWriter`]:
/// never blocking a call, flushed on shutdown.
#[derive(Debug, Clone)]
pub struct AuditSink {
    writer: Arc<AuditWriter>,
    clock: Arc<dyn Clock>,
}

impl AuditSink {
    /// A sink over `writer`, stamping rows with `clock`.
    #[must_use]
    pub fn new(writer: Arc<AuditWriter>, clock: Arc<dyn Clock>) -> Self {
        Self { writer, clock }
    }
}

/// Whether an argument name is safe and short enough to list in an audit row.
fn listable(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && key.chars().count() <= MAX_ARG_KEY_CHARS
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && key.chars().filter(char::is_ascii_digit).count() <= MAX_ARG_KEY_DIGITS
}

/// The draft of a call: details that always pass the content gate (see the module
/// documentation). Argument values are not part of a [`CallRecord`].
fn draft(record: &CallRecord) -> AuditDraft {
    let listed: Vec<&str> = record
        .arg_keys
        .iter()
        .map(String::as_str)
        .filter(|k| listable(k))
        .take(MAX_ARG_KEYS)
        .collect();
    let other = record.arg_keys.len() - listed.len();
    let hash: String = record.args_sha256.chars().take(HASH_CHARS).collect();
    let outcome = match record.outcome {
        AuditOutcome::Ok
        | AuditOutcome::Applied
        | AuditOutcome::Proposed
        | AuditOutcome::Recorded => RowOutcome::Success,
        AuditOutcome::Denied => RowOutcome::Denied,
        AuditOutcome::Error => RowOutcome::Failed,
    };
    let mut draft = AuditDraft::new(AuditCategory::AgentCall, "mcp.call", outcome).details(json!({
        "tool": record.tool,
        "result": record.outcome.as_str(),
        "on_behalf_of": record.on_behalf_of,
        "args_hash": hash,
        "arg_keys": listed,
        "other_keys": other,
        "result_chars": record.result_chars,
        "latency_ms": record.latency_ms,
    }));
    draft.request_id = Some(record.request_id);
    draft
}

impl McpAuditSink for AuditSink {
    fn record(&self, record: CallRecord) {
        let kind = if matches!(record.actor, Actor::Agent { .. }) {
            PrincipalKind::Agent
        } else {
            PrincipalKind::Pat
        };
        let principal = Principal::new(record.actor.user_id(), Role::Member, kind);
        let cx = Ctx::builder(record.actor.clone(), principal, self.clock.clone())
            .request_id(record.request_id)
            .build();
        match cx {
            Ok(cx) => self.writer.record_async(&cx, draft(&record)),
            Err(error) => tracing::error!(%error, "an MCP audit record could not be attributed"),
        }
    }
}
