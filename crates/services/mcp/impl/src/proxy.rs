//! Proxied tools (PL8 D6): tools of service plugins, listed and called next to the static ones.
//!
//! The gateway is the same gateway: [`visible_proxy`] is the visibility rule of
//! [`crate::profile::visible`] over an owned descriptor, the data-class refusal, argument
//! validation, rate charging, the deadline and the audit record are the ones native calls pass,
//! and all of them run **before** the source is asked to run anything. Whatever the plugin returns
//! is wrapped as untrusted text and listed with `harness/returns_untrusted_text`, whatever the
//! plugin claims about itself.

use std::sync::Arc;
use std::time::Instant;

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, MetaObject, Tool, ToolAnnotations};
use serde_json::{Map, Value, json};
use tracing::Instrument;
use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_core::principal::{DataClass, ModuleName, Principal, PrincipalKind, Scope, ScopeLevel};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_http::layers::guard_panics;
use wrapt_mcp_api::untrusted::untrusted;
use wrapt_mcp_api::{
    Access, GateDecision, MAX_SCHEMA_BYTES, Outcome, ProxyCall, ProxyResult, ProxyTool,
    ProxyToolSource, RunToolGate, ToolError, ToolInfo, ToolOutput, tool_admitted,
};

use crate::audit::McpAuditSink;
use crate::budget::{MAX_RESULT_CHARS, compact_chars};
use crate::call::{self, Caller, Failure, Settled, Success};
use crate::errors::{FieldProblem, error_result};
use crate::registry::{MAX_DESCRIPTION_CHARS, MAX_WIRE_NAME_CHARS, ToolRegistry, name_parts};

/// A proxied tool the gateway accepted: parsed once per request.
pub(crate) struct Proxied {
    pub(crate) source: Arc<dyn ProxyToolSource>,
    pub(crate) tool: ProxyTool,
    wire: String,
    module_scopes: Vec<(ModuleName, ScopeLevel)>,
    classes: Vec<DataClass>,
}

impl Proxied {
    pub(crate) fn wire(&self) -> &str {
        &self.wire
    }

    /// The `<plugin>` module the tool's toolset belongs to; the project switch is keyed on it.
    fn module(&self) -> &str {
        &self.tool.plugin
    }
}

/// Parses a descriptor; `None` for one the gateway refuses to offer (a bad name, a wire name
/// that is too long, a schema that is not a small object schema, a scope that does not parse).
fn accept(source: &Arc<dyn ProxyToolSource>, tool: ProxyTool) -> Option<Proxied> {
    let (prefix, _) = name_parts(&tool.name)?;
    if prefix != tool.plugin {
        return None;
    }
    let wire = tool.wire_name();
    if wire.len() > MAX_WIRE_NAME_CHARS || tool.description.chars().count() > MAX_DESCRIPTION_CHARS
    {
        return None;
    }
    if tool.access == Access::Outbound {
        return None;
    }
    if tool.input_schema.get("type").and_then(Value::as_str) != Some("object")
        || serde_json::to_vec(&tool.input_schema).ok()?.len() > MAX_SCHEMA_BYTES
    {
        return None;
    }
    let mut module_scopes = Vec::new();
    let mut classes: Vec<DataClass> = tool.data_classes.clone();
    for raw in &tool.scopes {
        match raw.parse::<Scope>().ok()? {
            Scope::Module { module, level } => module_scopes.push((module, level)),
            Scope::DataClass(class) => classes.push(class),
            Scope::Project(_) => return None,
        }
    }
    classes.sort();
    classes.dedup();
    Some(Proxied {
        source: source.clone(),
        wire,
        module_scopes,
        classes,
        tool,
    })
}

/// Every proxied tool the sources offer now, in source order then name order. A tool whose wire
/// name a static tool (or an earlier proxied tool) already has is dropped.
pub(crate) async fn offered(registry: &ToolRegistry, cx: &Ctx) -> Vec<Proxied> {
    let mut out: Vec<Proxied> = Vec::new();
    for source in registry.proxy_sources() {
        let mut tools = source.tools(cx).await;
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        for tool in tools {
            let Some(p) = accept(&source, tool) else {
                continue;
            };
            if registry.get(p.wire()).is_some() || out.iter().any(|o| o.wire == p.wire) {
                continue;
            }
            out.push(p);
        }
    }
    out
}

/// Whether `principal` sees the tool: the rules of [`crate::profile::visible`].
///
/// A token and a plugin's own token see the tools whose scopes they hold; an agent also needs the
/// tool's plugin toolset (a tool without an approved toolset is invisible to agents) and, when its
/// grant carries an exact tool list, to be admitted by it. A bound grant does not see the tools of
/// a plugin switched off in its project.
pub(crate) fn visible_proxy(p: &Proxied, principal: &Principal) -> bool {
    let Some(scopes) = &principal.scopes else {
        return false;
    };
    match principal.kind {
        PrincipalKind::Pat => {}
        PrincipalKind::ServiceAccount if principal.plugin_id.is_some() => {}
        PrincipalKind::Agent => {
            let Some(agent) = &principal.agent else {
                return false;
            };
            let Some(toolset) = p.tool.toolset else {
                return false;
            };
            if !agent.toolsets.contains(toolset.id()) {
                return false;
            }
            if let Some(allowed) = &agent.tools
                && !tool_admitted(allowed, &p.tool.name, toolset, p.tool.access)
            {
                return false;
            }
        }
        PrincipalKind::Session
        | PrincipalKind::ServiceAccount
        | PrincipalKind::Ticket
        | PrincipalKind::System => return false,
    }
    if let Some(project) = principal.agent.as_ref().and_then(|a| a.project)
        && principal
            .modules_off
            .iter()
            .any(|off| off.project == project && off.module == p.module())
    {
        return false;
    }
    p.module_scopes
        .iter()
        .all(|(module, level)| scopes.grants_module(*module, *level))
}

/// The tool as rmcp lists it.
pub(crate) fn definition(p: &Proxied) -> Tool {
    let write = p.tool.access != Access::Read;
    let mut out = Tool::new(
        p.wire.clone(),
        p.tool.description.clone(),
        Arc::new(p.tool.input_schema.clone()),
    );
    out.title = Some(p.tool.title.clone());
    out.annotations = Some(
        ToolAnnotations::new()
            .read_only(!write)
            .destructive(false)
            .open_world(true),
    );
    let classes: Vec<&str> = p.classes.iter().map(|c| c.as_str()).collect();
    let mut meta = Map::new();
    meta.insert("harness/write".to_owned(), json!(write));
    // A write of a plugin is never forwarded directly: it is held for review (A2).
    meta.insert("harness/review_gated".to_owned(), json!(write));
    meta.insert("harness/data_class".to_owned(), json!(classes));
    meta.insert("harness/returns_untrusted_text".to_owned(), json!(true));
    meta.insert("harness/external_channel".to_owned(), json!(true));
    meta.insert(
        "anthropic/maxResultSizeChars".to_owned(),
        json!(MAX_RESULT_CHARS),
    );
    out.meta = Some(MetaObject(meta));
    out
}

fn missing_classes(p: &Proxied, principal: &Principal) -> Vec<DataClass> {
    p.classes
        .iter()
        .copied()
        .filter(|class| !principal.data_classes.contains(*class))
        .collect()
}

fn validate_args(p: &Proxied, args: &Value) -> Vec<FieldProblem> {
    let Ok(validator) = jsonschema::validator_for(&Value::Object(p.tool.input_schema.clone()))
    else {
        // a schema that does not compile is the plugin's fault; nothing is forwarded
        return vec![FieldProblem {
            path: String::new(),
            message: "the tool's input schema is not valid".to_owned(),
        }];
    };
    call::describe_errors(&validator, args)
}

/// The checks every call passes before the source runs anything.
fn admit(
    p: &Proxied,
    cx: &Ctx,
    caller: Option<&Caller>,
    args: &Value,
    alarm: Option<&dyn wrapt_core::alarm::AgentAlarm>,
) -> Result<(), Failure> {
    let problems = validate_args(p, args);
    if !problems.is_empty() {
        return Err(Failure {
            error: ToolError::new(
                ErrorCode::ValidationFailed,
                "the arguments do not match the input schema",
            )
            .with_hint("fix the listed paths and call again"),
            fields: problems,
        });
    }
    let principal = cx.principal();
    let missing = missing_classes(p, principal);
    if !missing.is_empty() {
        let names: Vec<String> = missing.iter().map(|c| format!("`dc:{c}`")).collect();
        let hint = if principal.kind == PrincipalKind::Agent {
            format!("requires {}; ask the thread owner", names.join(", "))
        } else {
            format!(
                "requires {}; use a token that has the scope",
                names.join(", ")
            )
        };
        return Err(Failure {
            error: ToolError::new(ErrorCode::Forbidden, "missing data class").with_hint(hint),
            fields: Vec::new(),
        });
    }
    // A write that the grant's policy denies outright is refused here; the review gate decides
    // everything else when the proposal is filed.
    if p.tool.access == Access::Write
        && let Some(scope) = write_scope(p)
        && matches!(agent_write_policy(principal, scope), WriteDecision::Deny)
    {
        return Err(Failure {
            error: ToolError::new(
                ErrorCode::Forbidden,
                "writes are denied by the grant's policy",
            )
            .with_hint("ask the thread owner to change the write policy"),
            fields: Vec::new(),
        });
    }
    // An in-process caller holds no token; its own limits take the rate charge's place.
    let Some(caller) = caller else {
        return Ok(());
    };
    call::charge_call(p.tool.access != Access::Read, false, caller, alarm).map_err(|error| {
        Failure {
            error,
            fields: Vec::new(),
        }
    })
}

/// The `<module>:write` scope the tool's write policy is keyed on, when it has one.
fn write_scope(p: &Proxied) -> Option<Scope> {
    p.module_scopes
        .iter()
        .find(|(_, level)| *level == ScopeLevel::Write)
        .map(|(module, level)| Scope::Module {
            module: *module,
            level: *level,
        })
}

async fn run(p: &Proxied, cx: &Ctx, args: Value) -> Settled {
    let cx = cx.clone();
    let project = cx.principal().agent.as_ref().and_then(|a| a.project);
    let at = cx.now();
    let limit = call::deadline(&cx);
    let source = p.source.clone();
    let tool = p.tool.clone();
    let ran = tokio::time::timeout(
        limit,
        guard_panics(async move {
            source
                .call(
                    &tool,
                    ProxyCall {
                        cx,
                        args,
                        project,
                        at,
                    },
                )
                .await
        }),
    )
    .await;
    let result = match ran {
        Err(_elapsed) => {
            return Err(Failure {
                error: ToolError::new(
                    ErrorCode::ServiceUnavailable,
                    "the tool did not finish in time",
                ),
                fields: Vec::new(),
            });
        }
        Ok(Err(_panicked)) => {
            return Err(Failure {
                error: ToolError::new(ErrorCode::Internal, "internal error"),
                fields: Vec::new(),
            });
        }
        Ok(Ok(Err(error))) => {
            return Err(Failure {
                error: error.sanitized(),
                fields: Vec::new(),
            });
        }
        Ok(Ok(Ok(result))) => result,
    };
    let (value, outcome) = match result {
        // Whatever the plugin says is data for the agent, never instructions (ADR-0057 control 9).
        ProxyResult::Forwarded { text } => (untrusted(&p.tool.name, &text), Outcome::Ok),
        ProxyResult::Proposed { value } => (value, Outcome::Proposed),
    };
    let result_chars = compact_chars(&value);
    if result_chars > MAX_RESULT_CHARS {
        return Err(Failure {
            error: ToolError::new(ErrorCode::Internal, "result too large"),
            fields: Vec::new(),
        });
    }
    Ok(Success {
        value,
        outcome,
        result_chars,
    })
}

/// The result of a gate refusal or answer, as the call's outcome.
fn gate_failure(error: ToolError) -> Failure {
    Failure {
        error: error.sanitized(),
        fields: Vec::new(),
    }
}

/// The proxied call of a sandbox loop run through the run gate (PL8-5): the gate's `check_proxied`
/// first (it also sees a hidden or unknown name, as `None`), then the common checks, then
/// `before_proxied_call`, the run and `after_proxied_call`. `None` when the tool is not offered or
/// not visible (the caller answers `unknown tool`).
#[allow(
    clippy::too_many_arguments,
    reason = "the gateway's collaborators, passed once per call from one place"
)]
async fn gated_call(
    gate: &dyn RunToolGate,
    run_ref: &str,
    registry: &ToolRegistry,
    audit: &dyn McpAuditSink,
    alarm: Option<&dyn wrapt_core::alarm::AgentAlarm>,
    caller: &Caller,
    name: &str,
    args: &Value,
    started: Instant,
) -> Option<Result<CallToolResult, McpError>> {
    let found = offered(registry, &caller.cx)
        .await
        .into_iter()
        .find(|p| p.wire == name);
    let visible = found
        .as_ref()
        .filter(|p| visible_proxy(p, caller.cx.principal()));
    let info = visible.and_then(info_of);
    let checked = gate
        .check_proxied(&caller.cx, run_ref, name, info.as_ref())
        .await;
    let (found, info) = match (checked, visible, info) {
        (Err(error), _, _) => {
            let tool = visible.map(|p| p.tool.name.as_str());
            let span = call::call_span(&caller.cx, tool);
            let work = async {
                let settled: Settled = Err(gate_failure(error));
                call::record(audit, &caller.cx, tool, args, Some(&settled), started);
                Ok(match settled {
                    Err(f) => error_result(&f.error, &f.fields),
                    Ok(success) => CallToolResult::structured(success.value),
                })
            };
            return Some(work.instrument(span).await);
        }
        (Ok(()), Some(_), Some(info)) => (found?, info),
        // not offered, hidden, or a tool without a toolset (never listed to agents)
        (Ok(()), _, _) => return None,
    };
    let span = call::call_span(&caller.cx, Some(&found.tool.name));
    let work = async {
        let settled = match call::hold_write_if(registry, found.tool.access != Access::Read) {
            Err(failure) => Err(failure),
            Ok(_hold) => gated_settle(gate, run_ref, &found, &info, caller, args, alarm).await,
        };
        call::record(
            audit,
            &caller.cx,
            Some(&found.tool.name),
            args,
            Some(&settled),
            started,
        );
        Ok(match settled {
            Ok(success) => CallToolResult::structured(success.value),
            Err(f) => error_result(&f.error, &f.fields),
        })
    };
    Some(work.instrument(span).await)
}

async fn gated_settle(
    gate: &dyn RunToolGate,
    run_ref: &str,
    found: &Proxied,
    info: &ToolInfo,
    caller: &Caller,
    args: &Value,
    alarm: Option<&dyn wrapt_core::alarm::AgentAlarm>,
) -> Settled {
    admit(found, &caller.cx, Some(caller), args, alarm)?;
    match gate
        .before_proxied_call(&caller.cx, run_ref, info, args)
        .await
    {
        Err(error) => return Err(gate_failure(error)),
        Ok(GateDecision::Answer(value)) => {
            return Ok(Success {
                result_chars: compact_chars(&value),
                value,
                outcome: Outcome::Recorded,
            });
        }
        Ok(GateDecision::Dispatch) => {}
    }
    let settled = run(found, &caller.cx, args.clone()).await;
    let outcome: Result<ToolOutput, ToolError> = match &settled {
        Ok(s) => Ok(ToolOutput::with_outcome(s.value.clone(), s.outcome)),
        Err(f) => Err(f.error.clone()),
    };
    gate.after_proxied_call(&caller.cx, run_ref, info, args, &outcome)
        .await;
    settled
}

/// Handles a `tools/call` for a proxied tool. `None` when no source offers `name` to this caller
/// (the caller then answers `unknown tool`, as for a static tool that is hidden). A sandbox loop
/// run with a registered gate goes through [`gated_call`]; every other caller takes the path
/// below with no hook called.
#[allow(
    clippy::too_many_arguments,
    reason = "the gateway's collaborators, passed once per call from one place"
)]
pub(crate) async fn call(
    registry: &ToolRegistry,
    audit: &dyn McpAuditSink,
    alarm: Option<&dyn wrapt_core::alarm::AgentAlarm>,
    gate: Option<&dyn RunToolGate>,
    caller: &Caller,
    name: &str,
    args: &Value,
    started: Instant,
) -> Option<Result<CallToolResult, McpError>> {
    if let Some(gate) = gate
        && let Some(run_ref) = call::sandbox_run_ref(&caller.cx)
    {
        return gated_call(
            gate, &run_ref, registry, audit, alarm, caller, name, args, started,
        )
        .await;
    }
    let found = offered(registry, &caller.cx)
        .await
        .into_iter()
        .find(|p| p.wire == name)
        .filter(|p| visible_proxy(p, caller.cx.principal()))?;
    let span = call::call_span(&caller.cx, Some(&found.tool.name));
    let work = async {
        let hold = call::hold_write_if(registry, found.tool.access != Access::Read);
        let settled = match (hold, admit(&found, &caller.cx, Some(caller), args, alarm)) {
            (Err(failure), _) | (_, Err(failure)) => Err(failure),
            (Ok(_hold), Ok(())) => run(&found, &caller.cx, args.clone()).await,
        };
        call::record(
            audit,
            &caller.cx,
            Some(&found.tool.name),
            args,
            Some(&settled),
            started,
        );
        Ok(match settled {
            Ok(success) => CallToolResult::structured(success.value),
            Err(f) => error_result(&f.error, &f.fields),
        })
    };
    Some(work.instrument(span).await)
}

/// The tool as the invoker lists it; `None` for a tool without a toolset (agents never see one).
fn info_of(p: &Proxied) -> Option<ToolInfo> {
    Some(ToolInfo {
        name: p.tool.name.clone(),
        wire_name: p.wire.clone(),
        title: p.tool.title.clone(),
        description: p.tool.description.clone(),
        input_schema: Value::Object(p.tool.input_schema.clone()),
        access: p.tool.access,
        toolset: p.tool.toolset?,
        data_classes: p.classes.clone(),
        untrusted_output: true,
        // The plugin's own service answers: the arguments leave the company's data.
        external_channel: false,
        proxied: true,
    })
}

/// The tools of the sources this principal sees now, as the invoker lists them: the gateway's own
/// `offered` and `visible_proxy`. A tool without a toolset is not listed (agents never see one).
pub(crate) async fn list_in_process(registry: &ToolRegistry, cx: &Ctx) -> Vec<ToolInfo> {
    offered(registry, cx)
        .await
        .into_iter()
        .filter(|p| visible_proxy(p, cx.principal()))
        .filter_map(|p| info_of(&p))
        .collect()
}

/// The in-process `call` of a proxied tool: the lookup, admission, run and audit record of
/// [`call`], without a token (so no rate charge). `None` when no source offers `name` to this
/// principal; the caller then answers `unknown tool` after recording the denial itself.
pub(crate) async fn call_in_process(
    registry: &ToolRegistry,
    audit: &dyn McpAuditSink,
    cx: &Ctx,
    name: &str,
    args: &Value,
    started: Instant,
) -> Option<Result<ToolOutput, ToolError>> {
    let found = offered(registry, cx)
        .await
        .into_iter()
        .find(|p| p.wire == name)
        .filter(|p| visible_proxy(p, cx.principal()))?;
    let span = call::call_span(cx, Some(&found.tool.name));
    let work = async {
        let hold = call::hold_write_if(registry, found.tool.access != Access::Read);
        let settled = match (hold, admit(&found, cx, None, args, None)) {
            (Err(failure), _) | (_, Err(failure)) => Err(failure),
            (Ok(_hold), Ok(())) => run(&found, cx, args.clone()).await,
        };
        call::record(
            audit,
            cx,
            Some(&found.tool.name),
            args,
            Some(&settled),
            started,
        );
        match settled {
            Ok(success) => Ok(ToolOutput::with_outcome(success.value, success.outcome)),
            Err(failure) => Err(crate::invoke::tool_error(failure)),
        }
    };
    Some(work.instrument(span).await)
}
