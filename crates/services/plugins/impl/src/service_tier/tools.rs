//! The MCP proxy of the service tier (PL8 D6): refreshing the tools of a service plugin and
//! forwarding reads to it.
//!
//! * **Refresh.** On install, upgrade, enable and `refresh_tools`, core calls the plugin's `mcp`
//!   endpoint (`tools/list`) and keeps only the tools named in the approved
//!   `permissions.mcp_tools`. Everything that classifies a tool (its access, scopes, data classes,
//!   toolset) is read from the **approved manifest**, never from the plugin's answer; a tool the
//!   plugin returns that was not approved is ignored and recorded as a warning in the plugin's
//!   health row. Schemas are size-capped and must compile.
//! * **Tools offered.** [`ProxyToolSource`] for [`Plugins`]: the stored tools of the plugins that
//!   are installed and enabled, classified from the approved manifest read in the same
//!   transaction.
//! * **Read calls** are forwarded at once through [`Plugins::call_approved`] (so the egress guard
//!   and the approved-endpoint exemption apply as for every call to a service) with a timeout, a
//!   response cap and the caller's identity in `_meta` (user and project, never a credential).
//!   Writes are held for review (see `tool_call`).

use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_core::principal::{DataClass, ModuleName, Scope, ScopeLevel};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp_api::{
    Access, MAX_SCHEMA_BYTES, ProxyCall, ProxyResult, ProxyTool, ProxyToolSource, ToolError,
    Toolset, changed_modules,
};
use wrapt_plugin_sdk::manifest::{Manifest, McpToolEntry, ToolAccess};
use wrapt_plugins_api::{PluginsError, ServiceToolsView};

use super::client::{ApprovedService, ServiceCallError, ServiceRequest, ServiceResponse};
use super::repo as tier_repo;
use crate::error::{db, sqlx_err};
use crate::service::{Plugins, gate, is_http_service};

/// The longest a forwarded call may take (the caller's own deadline may be shorter).
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// The most bytes of a plugin's answer to a call; more is a tool error.
pub(crate) const MAX_CALL_RESPONSE: usize = 256 * 1024;
/// How long a `tools/list` may take.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// The cap on a `tools/list` answer.
const MAX_LIST_RESPONSE: usize = 1024 * 1024;
/// The most tools of one plugin the proxy keeps.
pub(crate) const MAX_TOOLS_PER_PLUGIN: usize = 32;
/// The longest description kept, in characters (as for native tools, ADR-0012 item 2).
const MAX_DESCRIPTION_CHARS: usize = 1000;
/// The longest wire name (ADR-0012 item 3).
const MAX_WIRE_CHARS: usize = 48;

/// The name of an approved tool in its normalized form `<plugin id>.<tool>`; the manifest may
/// write the plugin part with `_`.
pub(crate) fn normalize(plugin_id: &str, name: &str) -> Option<String> {
    let (plugin, verb) = name.split_once('.')?;
    let ok = plugin == plugin_id || plugin == plugin_id.replace('-', "_");
    let mut chars = verb.chars();
    let verb_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    (ok && verb_ok).then(|| format!("{plugin_id}.{verb}"))
}

/// The approved entry of `name` (normalized), if any.
pub(crate) fn approved_entry<'a>(manifest: &'a Manifest, name: &str) -> Option<&'a McpToolEntry> {
    let id = &manifest.plugin.id;
    manifest
        .permissions
        .mcp_tools
        .iter()
        .find(|e| normalize(id, &e.name).as_deref() == Some(name))
}

/// The plugin toolset a tool of this access belongs to: `<plugin id>.read` or `<plugin id>.write`.
/// A service plugin declares no toolsets (`permissions.toolsets` is for native plugins); core
/// derives these two from the approved access, so an agent's grant opens exactly the reads or the
/// writes of one plugin.
fn toolset_of(plugin_id: &str, access: ToolAccess) -> Option<Toolset> {
    let id = format!(
        "{plugin_id}.{}",
        if access == ToolAccess::Read {
            "read"
        } else {
            "write"
        }
    );
    wrapt_core::agent::register_plugin_toolset(&id).ok()?;
    Toolset::parse(&id)
}

/// An approved tool that can be called now.
pub(crate) struct Serving {
    pub service: ApprovedService,
    /// The plugin's own name of the tool.
    pub remote: String,
    /// The stored input schema.
    pub schema: Value,
}

/// The module scopes and the data classes a call needs.
pub(crate) type Required = (Vec<(ModuleName, ScopeLevel)>, Vec<DataClass>);

/// What the approved manifest requires of whoever calls any tool of the plugin: the module scopes
/// and the data classes, exactly as the gateway classifies the tool (a scope the gateway would
/// refuse to offer, such as a project scope, is `None`).
pub(crate) fn required_of(manifest: &Manifest) -> Option<Required> {
    let mut modules = Vec::new();
    let mut classes: Vec<DataClass> = manifest
        .permissions
        .data_classes
        .iter()
        .filter_map(|c| c.parse::<DataClass>().ok())
        .collect();
    for raw in &manifest.permissions.scopes {
        match raw.parse::<Scope>().ok()? {
            Scope::Module { module, level } => modules.push((module, level)),
            Scope::DataClass(class) => classes.push(class),
            Scope::Project(_) => return None,
        }
    }
    classes.sort();
    classes.dedup();
    Some((modules, classes))
}

/// The failing paths of `args` against the tool's stored schema (empty when they match).
pub(crate) fn schema_problems(schema: &Value, args: &Value) -> Vec<String> {
    let Ok(validator) = jsonschema::validator_for(schema) else {
        return vec!["the tool's input schema is not valid".to_owned()];
    };
    validator
        .iter_errors(args)
        .take(10)
        .map(|e| e.instance_path().to_string())
        .collect()
}

/// The JSON-RPC body of a call to the plugin's MCP endpoint.
fn rpc(method: &str, params: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .unwrap_or_default()
}

/// A JSON-RPC request to the plugin's declared MCP path (`service.mcp`).
pub(crate) fn mcp_request(
    service: &ApprovedService,
    method: &str,
    params: &Value,
) -> Result<ServiceRequest, ServiceCallError> {
    service.mcp_request(rpc(method, params))
}

/// The JSON-RPC answer in a response body: plain JSON, or the first `data:` event of an event
/// stream.
fn parse_rpc(resp: &ServiceResponse) -> Option<Value> {
    if let Ok(v) = serde_json::from_slice::<Value>(&resp.body) {
        return Some(v);
    }
    let text = std::str::from_utf8(&resp.body).ok()?;
    text.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .find_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
}

fn warning(tool: &str, reason: &str) -> Value {
    json!({"tool": tool.chars().take(100).collect::<String>(), "reason": reason})
}

/// A tool of the plugin's `tools/list` that passed every check.
struct Accepted {
    name: String,
    remote: String,
    title: String,
    description: String,
    schema: Value,
}

/// What the plugin's `tools/list` made of: the accepted tools and the warnings.
fn sift(manifest: &Manifest, listed: &[Value]) -> (Vec<Accepted>, Vec<Value>) {
    let id = &manifest.plugin.id;
    let mut accepted: Vec<Accepted> = Vec::new();
    let mut warnings = Vec::new();
    let mut served: Vec<String> = Vec::new();
    for tool in listed {
        let Some(remote) = tool.get("name").and_then(Value::as_str) else {
            warnings.push(warning("", "unnamed_tool"));
            continue;
        };
        // A plugin names its tools `<plugin>.<tool>` (the approved dotted name) or with `_`.
        let Some(name) = normalize(id, remote) else {
            warnings.push(warning(remote, "not_approved"));
            continue;
        };
        if approved_entry(manifest, &name).is_none() {
            warnings.push(warning(remote, "not_approved"));
            continue;
        }
        if served.contains(&name) {
            warnings.push(warning(remote, "duplicate"));
            continue;
        }
        served.push(name.clone());
        if wrapt_mcp_api::wire_name(&name).len() > MAX_WIRE_CHARS {
            warnings.push(warning(remote, "name_too_long"));
            continue;
        }
        let schema = tool
            .get("inputSchema")
            .cloned()
            .unwrap_or_else(|| json!({"type": "object"}));
        let size_ok = serde_json::to_vec(&schema).is_ok_and(|b| b.len() <= MAX_SCHEMA_BYTES);
        let object = schema.get("type").and_then(Value::as_str) == Some("object");
        if !size_ok || !object || jsonschema::validator_for(&schema).is_err() {
            warnings.push(warning(remote, "invalid_schema"));
            continue;
        }
        if accepted.len() >= MAX_TOOLS_PER_PLUGIN {
            warnings.push(warning(remote, "too_many_tools"));
            continue;
        }
        let verb = name
            .split_once('.')
            .map_or_else(String::new, |(_, v)| v.to_owned());
        let title = tool
            .get("title")
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty())
            .map_or_else(|| verb.clone(), |t| t.chars().take(200).collect::<String>());
        let description: String = tool
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(MAX_DESCRIPTION_CHARS)
            .collect();
        accepted.push(Accepted {
            name,
            remote: remote.to_owned(),
            title,
            description: if description.trim().is_empty() {
                format!("Calls {verb} of the plugin {id}.")
            } else {
                description
            },
            schema,
        });
    }
    for entry in &manifest.permissions.mcp_tools {
        if let Some(name) = normalize(id, &entry.name)
            && !served.contains(&name)
        {
            warnings.push(warning(&entry.name, "not_served"));
        }
    }
    (accepted, warnings)
}

impl Plugins {
    /// Asks the plugin for its tools and stores the approved ones. The warnings are kept in the
    /// plugin's health row. A plugin that does not answer a usable list keeps the tools it had.
    pub(crate) async fn refresh_tools_of(
        &self,
        cx: &Ctx,
        service: &ApprovedService,
    ) -> Result<ServiceToolsView, PluginsError> {
        // A plugin that declares no MCP path has no tools.
        let request = mcp_request(service, "tools/list", &json!({}))
            .map_err(|_| PluginsError::Unavailable)?
            .timeout(LIST_TIMEOUT)
            .max_response(MAX_LIST_RESPONSE);
        let resp = self
            .call_approved(service, &request)
            .await
            .map_err(|_| PluginsError::Unavailable)?;
        if !(200..300).contains(&resp.status) || resp.truncated {
            return Err(PluginsError::Unavailable);
        }
        let listed = parse_rpc(&resp)
            .and_then(|v| v.get("result")?.get("tools")?.as_array().cloned())
            .ok_or(PluginsError::Unavailable)?;
        let (accepted, warnings) = sift(&service.manifest, &listed);
        let warnings = Value::Array(warnings);
        let mut tx = self.begin(cx).await?;
        let writes: Vec<tier_repo::ToolWrite<'_>> = accepted
            .iter()
            .map(|t| tier_repo::ToolWrite {
                name: &t.name,
                remote_name: &t.remote,
                title: &t.title,
                description: &t.description,
                input_schema: &t.schema,
            })
            .collect();
        tier_repo::replace_tools(&mut tx, &service.id, &writes, cx.now())
            .await
            .map_err(sqlx_err)?;
        tier_repo::record_tool_refresh(&mut tx, &service.id, &warnings, cx.now())
            .await
            .map_err(sqlx_err)?;
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(ServiceToolsView {
            tools: accepted.into_iter().map(|t| t.name).collect(),
            warnings,
        })
    }

    /// The service plugins that are enabled, each with its approved manifest and stored tools,
    /// read in one transaction. Unlike [`ProxyToolSource::tools`], which hands the gateway an
    /// empty list when the database fails, a failure is the caller's to see (Loops tells a failed
    /// lookup from an absent tool, PL8-4).
    ///
    /// # Errors
    /// [`PluginsError`] when the plugin rows cannot be read.
    pub async fn offered_tools(&self, cx: &Ctx) -> Result<Vec<ProxyTool>, PluginsError> {
        let mut tx = self.begin(cx).await?;
        let services = self.approved_services(&mut tx).await?;
        let stored = tier_repo::all_tools(&mut tx).await.map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let mut out = Vec::new();
        for service in &services {
            for row in stored.iter().filter(|r| r.plugin_id == service.id) {
                // A tool the approved manifest no longer lists (an upgrade narrowed it) is gone.
                let Some(entry) = approved_entry(&service.manifest, &row.name) else {
                    continue;
                };
                let Some(schema) = row.input_schema.as_object().cloned() else {
                    continue;
                };
                let (access, toolset_access) = match entry.access {
                    ToolAccess::Read => (Access::Read, ToolAccess::Read),
                    ToolAccess::Write => (Access::Write, ToolAccess::Write),
                };
                let mut scopes = service.manifest.permissions.scopes.clone();
                if access == Access::Write {
                    // The call is filed as a proposal in the review queue: the shell needs
                    // `review:write` of the filer and `plugins:write` for the proposal's module.
                    scopes.push(format!("{}:write", wrapt_plugins_api::MODULE));
                    scopes.push("review:write".to_owned());
                }
                out.push(ProxyTool {
                    name: row.name.clone(),
                    plugin: service.id.clone(),
                    // A call that writes is filed as a proposal of this module.
                    changes: changed_modules(
                        wrapt_plugins_api::MODULE,
                        &service.manifest.permissions.scopes,
                    ),
                    title: row.title.clone(),
                    description: row.description.clone(),
                    input_schema: schema,
                    toolset: toolset_of(&service.id, toolset_access),
                    access,
                    scopes,
                    data_classes: service
                        .manifest
                        .permissions
                        .data_classes
                        .iter()
                        .filter_map(|c| c.parse::<DataClass>().ok())
                        .collect(),
                    answers: None,
                });
            }
        }
        Ok(out)
    }

    /// The approved service of `tool`, when the plugin is healthy, and the stored remote name.
    /// Refusals are tool errors: the plugin is gone, unhealthy or no longer approves the tool.
    pub(crate) async fn serving(
        &self,
        cx: &Ctx,
        tool: &ProxyTool,
        access: ToolAccess,
    ) -> Result<(ApprovedService, String), ToolError> {
        self.serving_by_name(cx, &tool.plugin, &tool.name, access)
            .await
    }

    /// [`serving`](Self::serving) by plugin id and normalized tool name.
    pub(crate) async fn serving_by_name(
        &self,
        cx: &Ctx,
        plugin: &str,
        name: &str,
        access: ToolAccess,
    ) -> Result<(ApprovedService, String), ToolError> {
        let found = self.serving_full(cx, plugin, name, access).await?;
        Ok((found.service, found.remote))
    }

    /// [`serving_by_name`](Self::serving_by_name) with the tool's stored input schema.
    pub(crate) async fn serving_full(
        &self,
        cx: &Ctx,
        plugin: &str,
        name: &str,
        access: ToolAccess,
    ) -> Result<Serving, ToolError> {
        let unavailable =
            || ToolError::new(ErrorCode::ServiceUnavailable, "the plugin is not available");
        let mut tx = self.begin(cx).await.map_err(|_| unavailable())?;
        let rows = self.rows(&mut tx, false).await.map_err(|_| unavailable())?;
        let service = match rows.iter().find(|r| r.id == plugin) {
            Some(row) => self
                .approved_service_of(&mut tx, row)
                .await
                .map_err(|_| unavailable())?,
            None => None,
        };
        let Some(service) = service else {
            let _ = tx.rollback().await;
            return Err(unavailable());
        };
        let health = tier_repo::health(&mut tx, plugin)
            .await
            .map_err(|_| unavailable())?;
        let stored = tier_repo::tool(&mut tx, plugin, name)
            .await
            .map_err(|_| unavailable())?;
        let _ = tx.rollback().await;
        if health.is_some_and(|h| h.status == "unhealthy") {
            return Err(ToolError::new(
                ErrorCode::ServiceUnavailable,
                "the plugin is unhealthy",
            ));
        }
        // No declared MCP path, no tools: the plugin cannot be called.
        let approved = service.mcp_path().is_some()
            && approved_entry(&service.manifest, name).is_some_and(|e| e.access == access);
        match stored {
            Some(row) if approved => Ok(Serving {
                service,
                remote: row.remote_name,
                schema: row.input_schema,
            }),
            _ => Err(ToolError::new(
                ErrorCode::NotFound,
                "the plugin no longer offers this tool",
            )),
        }
    }

    /// Forwards a read to the plugin and returns its text.
    async fn forward_read(&self, tool: &ProxyTool, call: ProxyCall) -> Result<String, ToolError> {
        let (service, remote) = self.serving(&call.cx, tool, ToolAccess::Read).await?;
        let user = call.cx.principal().user_id.as_uuid();
        let body = call_params(
            &remote,
            &call.args,
            user,
            &call.cx.request_id().to_string(),
            call.project,
            None,
        );
        let request = mcp_request(&service, "tools/call", &body)
            .map_err(call_error)?
            .timeout(call_timeout(&call.cx))
            .max_response(MAX_CALL_RESPONSE);
        let resp = self
            .call_approved(&service, &request)
            .await
            .map_err(call_error)?;
        outcome_text(&resp).map_err(CallFailure::error)
    }
}

/// The `params` of a `tools/call`: the plugin's own tool name, the arguments and the caller's
/// identity (user and project, no credential).
pub(crate) fn call_params(
    remote: &str,
    args: &Value,
    user: uuid::Uuid,
    request_id: &str,
    project: Option<uuid::Uuid>,
    idempotency_key: Option<&str>,
) -> Value {
    let mut who = json!({"user": user, "request_id": request_id});
    if let Some(project) = project {
        who["project"] = json!(project);
    }
    if let Some(key) = idempotency_key {
        who["idempotency_key"] = json!(key);
    }
    json!({"name": remote, "arguments": args, "_meta": {"wrapt": who}})
}

/// The time a call may take: [`CALL_TIMEOUT`], or what is left of the caller's deadline.
pub(crate) fn call_timeout(cx: &Ctx) -> Duration {
    cx.deadline().map_or(CALL_TIMEOUT, |d| {
        let left = d.as_jiff().duration_since(cx.now().as_jiff());
        Duration::try_from(left)
            .unwrap_or(Duration::ZERO)
            .min(CALL_TIMEOUT)
    })
}

/// Why a call produced no usable answer, and whether the plugin may have acted on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallFailure {
    /// The call was refused before anything was sent (not approved, address refused).
    NotSent,
    /// The plugin answered that it did not do it (an HTTP 4xx, a JSON-RPC error, `isError`).
    Rejected,
    /// The request may have reached the plugin: a timeout, a broken connection, a 5xx, an answer
    /// cut at the cap, an answer that is not JSON-RPC.
    Uncertain,
    /// The answer was larger than the cap.
    TooLarge,
}

impl CallFailure {
    fn error(self) -> ToolError {
        match self {
            Self::NotSent => ToolError::new(
                ErrorCode::ServiceUnavailable,
                "the plugin could not be reached",
            ),
            Self::Rejected => ToolError::new(
                ErrorCode::ServiceUnavailable,
                "the plugin reported an error",
            ),
            Self::Uncertain => ToolError::new(
                ErrorCode::ServiceUnavailable,
                "the plugin did not answer in time",
            ),
            Self::TooLarge => ToolError::new(
                ErrorCode::PayloadTooLarge,
                "the plugin's answer is too large",
            ),
        }
    }
}

/// How a failed transport call counts: a timeout or a broken connection may have been acted on.
pub(crate) fn failure_of(e: ServiceCallError) -> CallFailure {
    match e {
        ServiceCallError::NotApproved | ServiceCallError::Refused(_) => CallFailure::NotSent,
        ServiceCallError::Timeout | ServiceCallError::Unreachable => CallFailure::Uncertain,
    }
}

fn call_error(e: ServiceCallError) -> ToolError {
    failure_of(e).error()
}

/// The text of a `tools/call` answer, or how it failed.
pub(crate) fn outcome_text(resp: &ServiceResponse) -> Result<String, CallFailure> {
    if resp.truncated {
        return Err(CallFailure::TooLarge);
    }
    if (400..500).contains(&resp.status) {
        return Err(CallFailure::Rejected);
    }
    if !(200..300).contains(&resp.status) {
        return Err(CallFailure::Uncertain);
    }
    let v = parse_rpc(resp).ok_or(CallFailure::Uncertain)?;
    if v.get("error").is_some() {
        return Err(CallFailure::Rejected);
    }
    let result = v.get("result").ok_or(CallFailure::Uncertain)?;
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Err(CallFailure::Rejected);
    }
    let text: Vec<&str> = result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|i| i.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|i| i.get("text").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    if !text.is_empty() {
        return Ok(text.join("\n"));
    }
    Ok(result
        .get("structuredContent")
        .map(Value::to_string)
        .unwrap_or_default())
}

#[async_trait]
impl ProxyToolSource for Plugins {
    async fn tools(&self, cx: &Ctx) -> Vec<ProxyTool> {
        match self.offered_tools(cx).await {
            Ok(tools) => tools,
            Err(e) => {
                tracing::warn!(error = %e, "the tools of service plugins could not be listed");
                Vec::new()
            }
        }
    }

    async fn call(&self, tool: &ProxyTool, call: ProxyCall) -> Result<ProxyResult, ToolError> {
        match tool.access {
            Access::Read => self
                .forward_read(tool, call)
                .await
                .map(|text| ProxyResult::Forwarded { text }),
            // A write is never forwarded directly: it becomes a proposal (A2).
            Access::Write | Access::Outbound => self.propose_tool_call(tool, call).await,
        }
    }
}

impl Plugins {
    /// The `refresh_tools` method of [`PluginServiceTier`].
    pub(crate) async fn refresh_tools_checked(
        &self,
        cx: &Ctx,
        id: &str,
    ) -> Result<ServiceToolsView, PluginsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        let rows = self.rows(&mut tx, false).await.map_err(sqlx_err)?;
        let row = rows
            .iter()
            .find(|r| r.id == id)
            .ok_or(PluginsError::NotFound)?
            .clone();
        if !is_http_service(&row) {
            return Err(PluginsError::InvalidState("not_a_service_plugin"));
        }
        let service = self.approved_service_of(&mut tx, &row).await?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let service = service.ok_or(PluginsError::InvalidState("not_enabled"))?;
        self.refresh_tools_of(cx, &service).await
    }
}
