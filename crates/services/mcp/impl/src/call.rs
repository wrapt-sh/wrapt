//! `tools/call` (plan D13): visibility, validation, charging, the deadline, panics, the budget
//! and the audit record.

use std::time::{Duration, Instant};

use jsonschema::error::ValidationErrorKind;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;
use serde_json::Value;
use tracing::Instrument;
use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_core::alarm::{AgentAlarm, AgentAlarmKind};
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_http::HttpContext;
use wrapt_http::layers::guard_panics;
use wrapt_mcp_api::{GateDecision, Outcome, RunToolGate, ToolCall, ToolError, ToolOutput};

use crate::audit::{AuditOutcome, CallRecord, McpAuditSink, arg_keys, args_hash};
use crate::budget::{self, MAX_RESULT_CHARS, compact_chars};
use crate::errors::{
    FieldProblem, MAX_FIELD_TEXT_CHARS, cap_chars, error_result, is_denial, not_installed_result,
};
use crate::profile::{missing_classes, visible};
use crate::projects::{ProjectsInfo, bind_project};
use crate::registry::{RegisteredTool, ToolRegistry};

/// The longest a tool call may run (ADR-0012 item 1); the request deadline can be shorter.
pub const CALL_DEADLINE: Duration = Duration::from_secs(60);
/// Left of the request deadline, the gateway stops a little earlier so that it can answer with a
/// tool error before the HTTP layer's timeout answers with a bare problem.
const DEADLINE_GRACE: Duration = Duration::from_millis(100);
/// The most field problems a validation error lists.
const MAX_FIELD_PROBLEMS: usize = 10;
/// The longest tool name an audit record keeps for a call to a tool that is not available.
const UNKNOWN_TOOL: &str = "<unknown>";

/// The caller as the gateway needs it.
pub(crate) struct Caller {
    pub(crate) cx: Ctx,
    pub(crate) who: std::sync::Arc<wrapt_core::auth::Authenticated>,
    pub(crate) http: std::sync::Arc<HttpContext>,
}

/// A call that ran to a result.
pub(crate) struct Success {
    pub(crate) value: Value,
    pub(crate) outcome: Outcome,
    pub(crate) result_chars: usize,
}

/// A call that was refused or failed, with the failing argument paths of a validation error.
pub(crate) struct Failure {
    pub(crate) error: ToolError,
    pub(crate) fields: Vec<FieldProblem>,
}

/// How a call ended, before it is turned into a result and a record.
pub(crate) type Settled = Result<Success, Failure>;

fn failure(error: ToolError, fields: Vec<FieldProblem>) -> Failure {
    Failure { error, fields }
}

pub(crate) fn audit_of(settled: &Settled) -> (AuditOutcome, usize) {
    match settled {
        Ok(s) => (audit_outcome(s.outcome), s.result_chars),
        Err(f) if is_denial(f.error.code) => (AuditOutcome::Denied, 0),
        Err(_) => (AuditOutcome::Error, 0),
    }
}

fn audit_outcome(outcome: Outcome) -> AuditOutcome {
    match outcome {
        Outcome::Ok => AuditOutcome::Ok,
        Outcome::Applied => AuditOutcome::Applied,
        Outcome::Proposed => AuditOutcome::Proposed,
        Outcome::Recorded => AuditOutcome::Recorded,
    }
}

fn field_problems(tool: &RegisteredTool, args: &Value) -> Vec<FieldProblem> {
    describe_errors(tool.input_validator(), args)
}

/// The failing paths of `args` against `validator`, at most [`MAX_FIELD_PROBLEMS`].
pub(crate) fn describe_errors(
    validator: &jsonschema::Validator,
    args: &Value,
) -> Vec<FieldProblem> {
    validator
        .iter_errors(args)
        .take(MAX_FIELD_PROBLEMS)
        .map(|e| FieldProblem {
            path: cap_chars(&e.instance_path().to_string(), MAX_FIELD_TEXT_CHARS),
            message: describe(e.kind()),
        })
        .collect()
}

/// What is wrong, from the kind of violation and the schema, never from the rejected value: the
/// value can be as large as the request and must not be echoed back.
fn describe(kind: &ValidationErrorKind) -> String {
    use ValidationErrorKind as K;
    let text = match kind {
        K::Required { property } => format!("the property {property} is required"),
        K::AdditionalProperties { unexpected } | K::UnevaluatedProperties { unexpected } => {
            format!("unexpected properties: {}", unexpected.join(", "))
        }
        K::Type { kind } => format!("has the wrong type, expected {kind:?}"),
        K::Minimum { limit } | K::ExclusiveMinimum { limit } => {
            format!("is below the minimum {limit}")
        }
        K::Maximum { limit } | K::ExclusiveMaximum { limit } => {
            format!("is above the maximum {limit}")
        }
        K::MinLength { limit } => format!("is shorter than {limit} characters"),
        K::MaxLength { limit } => format!("is longer than {limit} characters"),
        K::MinItems { limit } => format!("has fewer than {limit} items"),
        K::MaxItems { limit } => format!("has more than {limit} items"),
        other => format!("does not satisfy `{}`", other.keyword()),
    };
    cap_chars(&text, MAX_FIELD_TEXT_CHARS)
}

fn missing_class_error(tool: &RegisteredTool, principal: &Principal) -> Option<ToolError> {
    let missing = missing_classes(tool, principal);
    if missing.is_empty() {
        return None;
    }
    let names: Vec<String> = missing.iter().map(|c| format!("`dc:{c}`")).collect();
    let hint = if principal.kind == PrincipalKind::Agent {
        format!("requires {}; ask the thread owner", names.join(", "))
    } else {
        format!(
            "requires {}; use a token that has the scope",
            names.join(", ")
        )
    };
    Some(ToolError::new(ErrorCode::Forbidden, "missing data class").with_hint(hint))
}

fn charge(
    tool: &RegisteredTool,
    caller: &Caller,
    alarm: Option<&dyn AgentAlarm>,
) -> Result<(), ToolError> {
    charge_call(tool.is_write(), tool.spec().expensive, caller, alarm)
}

/// The rate charging of a call: the agent write bucket for a write, the `expensive` bucket for an
/// expensive tool.
pub(crate) fn charge_call(
    is_write: bool,
    expensive: bool,
    caller: &Caller,
    alarm: Option<&dyn AgentAlarm>,
) -> Result<(), ToolError> {
    if is_write {
        caller
            .http
            .charge_agent_write(&caller.who, caller.cx.now())
            .map_err(|refusal| {
                // ADR-0057 control 14: a write the charge refuses is one of the containment
                // triggers. Fire and forget; the refusal does not depend on it.
                if let (Some(alarm), Some(agent)) = (alarm, &caller.cx.principal().agent) {
                    alarm.raise(
                        &caller.cx,
                        AgentAlarmKind::WriteRateLimited {
                            grant_id: agent.grant_id,
                        },
                    );
                }
                ToolError::new(ErrorCode::RateLimited, "write rate limit reached")
                    .with_hint(format!("retry in {} s", refusal.retry_after_secs))
            })?;
    }
    if expensive {
        // The REST `expensive` bucket, so `/mcp` cannot bypass the limit of `GET /api/v1/search`.
        caller
            .http
            .charge_expensive(&caller.who, caller.cx.now())
            .map_err(|refusal| {
                ToolError::new(ErrorCode::RateLimited, "expensive-call rate limit reached")
                    .with_hint(format!("retry in {} s", refusal.retry_after_secs))
            })?;
    }
    Ok(())
}

/// The time a tool call may take: 60 s, or what is left of the request deadline.
pub(crate) fn deadline(cx: &Ctx) -> Duration {
    let Some(deadline) = cx.deadline() else {
        return CALL_DEADLINE;
    };
    let left = deadline.as_jiff().duration_since(cx.now().as_jiff());
    left.try_into()
        .map_or(Duration::ZERO, |d: Duration| {
            d.saturating_sub(DEADLINE_GRACE)
        })
        .min(CALL_DEADLINE)
}

async fn run(tool: &RegisteredTool, cx: &Ctx, args: Value) -> Settled {
    let handler = tool.spec().handler.clone();
    let call = ToolCall {
        cx: cx.clone(),
        args,
    };
    let limit = deadline(cx);
    let ran = tokio::time::timeout(limit, guard_panics(async move { handler(call).await })).await;
    let output = match ran {
        Err(_elapsed) => {
            return Err(failure(
                ToolError::new(
                    ErrorCode::ServiceUnavailable,
                    "the tool did not finish in time",
                ),
                Vec::new(),
            ));
        }
        Ok(Err(_panicked)) => {
            return Err(failure(
                ToolError::new(ErrorCode::Internal, "internal error"),
                Vec::new(),
            ));
        }
        // A tool's own error never carries internal detail past the gateway.
        Ok(Ok(Err(error))) => return Err(failure(error.sanitized(), Vec::new())),
        Ok(Ok(Ok(output))) => output,
    };
    match budget::fit(output.value, MAX_RESULT_CHARS) {
        Ok(value) => Ok(Success {
            result_chars: compact_chars(&value),
            value,
            outcome: output.outcome,
        }),
        Err(_too_large) => Err(failure(
            ToolError::new(ErrorCode::Internal, "result too large"),
            Vec::new(),
        )),
    }
}

/// The checks every call passes before anything is dispatched or answered: validation, data
/// classes, the `deny` write policy and the HTTP-only charging. A run gate that answers a call
/// instead of dispatching it (a test-mode write, a repeated identity) answers only calls that
/// passed these.
fn admit(
    tool: &RegisteredTool,
    cx: &Ctx,
    args: &Value,
    http: Option<&Caller>,
    alarm: Option<&dyn AgentAlarm>,
) -> Result<(), Failure> {
    let problems = field_problems(tool, args);
    if !problems.is_empty() {
        return Err(failure(
            ToolError::new(
                ErrorCode::ValidationFailed,
                "the arguments do not match the input schema",
            )
            .with_hint("fix the listed paths and call again"),
            problems,
        ));
    }
    if let Some(error) = missing_class_error(tool, cx.principal()) {
        return Err(failure(error, Vec::new()));
    }
    if let Some(scope) = tool.write_scope()
        && !crate::profile::run_scoped_for(tool, cx.principal())
        && matches!(
            agent_write_policy(cx.principal(), scope),
            WriteDecision::Deny
        )
    {
        return Err(failure(
            ToolError::new(
                ErrorCode::Forbidden,
                "writes are denied by the grant's policy",
            )
            .with_hint("ask the thread owner to change the write policy"),
            Vec::new(),
        ));
    }
    // Per-token HTTP rate charging belongs to HTTP callers. An in-process caller (a loop run)
    // has no token; the run's own limits (`charge_tool_call`, the write counters) take its place.
    if let Some(caller) = http
        && let Err(error) = charge(tool, caller, alarm)
    {
        return Err(failure(error, Vec::new()));
    }
    Ok(())
}

/// Admits a call of `tool` through the registry's write gate (OV4f D2 step 5): a write tool is
/// refused while the instance is moving, and an admitted one holds the returned guard until the
/// call ends. A read tool never touches the gate.
pub(crate) fn hold_write(
    registry: &ToolRegistry,
    tool: &RegisteredTool,
) -> Result<Option<crate::registry::WriteHold>, Failure> {
    hold_write_if(registry, tool.is_write())
}

/// [`hold_write`] for a call whose write-ness is already known (a proxied tool).
pub(crate) fn hold_write_if(
    registry: &ToolRegistry,
    is_write: bool,
) -> Result<Option<crate::registry::WriteHold>, Failure> {
    if !is_write {
        return Ok(None);
    }
    registry
        .admit_write()
        .map_err(|error| failure(error, Vec::new()))
}

/// The pipeline shared by `POST /mcp` and the in-process [`crate::invoke`]: [`admit`], then the
/// deadline, panics and the result budget. The caller has already checked visibility.
pub(crate) async fn execute(
    tool: &RegisteredTool,
    cx: &Ctx,
    args: Value,
    http: Option<&Caller>,
    alarm: Option<&dyn AgentAlarm>,
    projects: Option<&dyn ProjectsInfo>,
) -> Settled {
    let args = bind_project(tool.input_schema(), cx.principal(), args, projects).await?;
    admit(tool, cx, &args, http, alarm)?;
    run(tool, cx, args).await
}

/// Writes the audit record of one call.
pub(crate) fn record(
    audit: &dyn McpAuditSink,
    cx: &Ctx,
    tool: Option<&str>,
    args: &Value,
    settled: Option<&Settled>,
    started: Instant,
) -> (AuditOutcome, usize, u64) {
    let (outcome, result_chars) = settled.map_or((AuditOutcome::Denied, 0), audit_of);
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let span = tracing::Span::current();
    span.record("outcome", outcome.as_str());
    span.record("result_chars", result_chars);
    span.record("latency_ms", latency_ms);
    audit.record(CallRecord {
        actor: cx.actor().clone(),
        on_behalf_of: cx.principal().user_id,
        subject: cx.principal().agent.as_ref().map(|a| a.subject.clone()),
        request_id: cx.request_id(),
        tool: tool.unwrap_or(UNKNOWN_TOOL).to_owned(),
        arg_keys: arg_keys(args),
        args_sha256: args_hash(args),
        outcome,
        result_chars,
        latency_ms,
    });
    (outcome, result_chars, latency_ms)
}

/// The span of one call, with the fields [`record`] fills.
pub(crate) fn call_span(cx: &Ctx, tool: Option<&str>) -> tracing::Span {
    tracing::info_span!(
        "mcp.call",
        tool = tool.unwrap_or(UNKNOWN_TOOL),
        actor = cx.actor().kind().as_str(),
        on_behalf_of = %cx.principal().user_id,
        outcome = tracing::field::Empty,
        result_chars = tracing::field::Empty,
        latency_ms = tracing::field::Empty,
    )
}

/// The loop-run reference when the caller is a loop-run agent bound to a sandbox (AG6d D13).
/// Worker-held run grants have no sandbox and already go through Loops' toolbelt; thread grants
/// and tokens are not loop runs.
pub(crate) fn sandbox_run_ref(cx: &Ctx) -> Option<String> {
    let agent = cx.principal().agent.as_ref()?;
    match cx.actor() {
        wrapt_core::Actor::Agent { agent: info, .. }
            if info.kind == wrapt_core::actor::AgentKind::LoopRun && agent.sandbox.is_some() =>
        {
            Some(info.reference.to_string())
        }
        _ => None,
    }
}

/// [`execute`] inside the run gate: the common checks ([`admit`]) come first, so the gate never
/// answers a call the gateway would have refused; then `before_call` may answer or refuse, and
/// `after_call` sees how a dispatched call ended.
async fn gated(
    gate: &dyn RunToolGate,
    run_ref: &str,
    tool: &RegisteredTool,
    caller: &Caller,
    args: &Value,
    alarm: Option<&dyn AgentAlarm>,
    projects: Option<&dyn ProjectsInfo>,
) -> Settled {
    let bound = bind_project(
        tool.input_schema(),
        caller.cx.principal(),
        args.clone(),
        projects,
    )
    .await?;
    let args = &bound;
    admit(tool, &caller.cx, args, Some(caller), alarm)?;
    match gate
        .before_call(&caller.cx, run_ref, tool.spec(), args)
        .await
    {
        Err(error) => return Err(failure(error.sanitized(), Vec::new())),
        Ok(GateDecision::Answer(value)) => {
            return Ok(Success {
                result_chars: compact_chars(&value),
                value,
                outcome: Outcome::Recorded,
            });
        }
        Ok(GateDecision::Dispatch) => {}
    }
    let settled = run(tool, &caller.cx, args.clone()).await;
    let outcome: Result<ToolOutput, ToolError> = match &settled {
        Ok(s) => Ok(ToolOutput::with_outcome(s.value.clone(), s.outcome)),
        Err(f) => Err(f.error.clone()),
    };
    gate.after_call(&caller.cx, run_ref, tool.spec(), args, &outcome)
        .await;
    settled
}

/// Handles one `tools/call`.
///
/// # Errors
/// The JSON-RPC `invalid params` error for a tool that is unknown or hidden from the caller (the
/// same error for both, so there is no oracle).
#[allow(
    clippy::too_many_arguments,
    reason = "the gateway's collaborators, passed once per call from one place"
)]
pub(crate) async fn call(
    registry: &ToolRegistry,
    audit: &dyn McpAuditSink,
    alarm: Option<&dyn AgentAlarm>,
    gate: Option<&dyn RunToolGate>,
    projects: Option<&dyn ProjectsInfo>,
    caller: Caller,
    name: &str,
    arguments: Option<serde_json::Map<String, Value>>,
) -> Result<CallToolResult, McpError> {
    let started = Instant::now();
    let args = Value::Object(arguments.unwrap_or_default());
    // A tool of a service plugin (PL8): only a name no static tool has is looked up there.
    if registry.get(name).is_none()
        && let Some(answer) = crate::proxy::call(
            registry, audit, alarm, gate, projects, &caller, name, &args, started,
        )
        .await
    {
        return answer;
    }
    let tool = registry
        .get(name)
        .filter(|t| registry.is_enabled(t) && visible(t, caller.cx.principal()));
    let span = call_span(&caller.cx, tool.map(|t| t.spec().name));
    let work = async {
        let settled = match tool {
            None => None,
            Some(tool) => Some(match hold_write(registry, tool) {
                Err(failure) => Err(failure),
                Ok(_hold) => match (gate, sandbox_run_ref(&caller.cx)) {
                    (Some(gate), Some(run_ref)) => {
                        gated(gate, &run_ref, tool, &caller, &args, alarm, projects).await
                    }
                    _ => {
                        execute(
                            tool,
                            &caller.cx,
                            args.clone(),
                            Some(&caller),
                            alarm,
                            projects,
                        )
                        .await
                    }
                },
            }),
        };
        record(
            audit,
            &caller.cx,
            tool.map(|t| t.spec().name),
            &args,
            settled.as_ref(),
            started,
        );
        match settled {
            None => match registry.not_installed(name) {
                Some(message) => Ok(not_installed_result(&message)),
                None => Err(McpError::invalid_params("unknown tool", None)),
            },
            Some(Ok(success)) => Ok(CallToolResult::structured(success.value)),
            Some(Err(f)) => Ok(error_result(&f.error, &f.fields)),
        }
    };
    work.instrument(span).await
}
