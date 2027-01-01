//! [`ToolInvoker`] over the gateway's registry (AG7 D9): the `tools/call` pipeline without HTTP.
//!
//! Visibility, argument validation, data classes, the `deny` write policy, the deadline (the
//! earlier of 60 s and the caller's own), panics, the result budget and the audit record are the
//! very functions the HTTP path runs ([`crate::call::execute`]). Only the per-token rate
//! charging is skipped: an in-process caller holds no token, and its own limits (a loop run's
//! tool-call and write counters) take their place.

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use serde_json::Value;
use tracing::Instrument;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp_api::{ToolError, ToolInfo, ToolInvoker, ToolOutput};

use crate::audit::McpAuditSink;
use crate::call::{self, Failure};
use crate::errors::{MAX_ERROR_TEXT_CHARS, cap_chars};
use crate::profile::visible;
use crate::projects::ProjectsInfo;
use crate::proxy;
use crate::registry::ToolRegistry;

/// A [`ToolInvoker`] over `registry` that writes one audit record per call to `audit`.
#[must_use]
pub fn invoker(registry: Arc<ToolRegistry>, audit: Arc<dyn McpAuditSink>) -> Arc<dyn ToolInvoker> {
    invoker_with_projects(registry, audit, None)
}

/// As [`invoker`], with the registry lookup of projects (ADR-0112) the HTTP gateway has: a bound
/// grant may name its own project by slug, as it may over `POST /mcp`.
#[must_use]
pub fn invoker_with_projects(
    registry: Arc<ToolRegistry>,
    audit: Arc<dyn McpAuditSink>,
    projects: Option<Arc<dyn ProjectsInfo>>,
) -> Arc<dyn ToolInvoker> {
    Arc::new(InProcess {
        registry,
        audit,
        projects,
    })
}

struct InProcess {
    registry: Arc<ToolRegistry>,
    audit: Arc<dyn McpAuditSink>,
    projects: Option<Arc<dyn ProjectsInfo>>,
}

/// The error a caller of the invoker sees: a validation error lists the failing paths in its hint.
pub(crate) fn tool_error(failure: Failure) -> ToolError {
    let Failure { error, fields } = failure;
    if fields.is_empty() {
        return error;
    }
    let listed: Vec<String> = fields
        .iter()
        .map(|f| {
            if f.path.is_empty() {
                f.message.clone()
            } else {
                format!("{}: {}", f.path, f.message)
            }
        })
        .collect();
    let hint = format!("fix and call again; {}", listed.join("; "));
    ToolError {
        hint: Some(cap_chars(&hint, MAX_ERROR_TEXT_CHARS)),
        ..error
    }
}

#[async_trait]
impl ToolInvoker for InProcess {
    async fn tools(&self, cx: &Ctx) -> Vec<ToolInfo> {
        let principal = cx.principal();
        let mut listed: Vec<ToolInfo> = self
            .registry
            .tools()
            .iter()
            .filter(|t| self.registry.is_enabled(t) && visible(t, principal))
            .map(|t| {
                let spec = t.spec();
                ToolInfo {
                    name: spec.name.to_owned(),
                    wire_name: t.wire_name().to_owned(),
                    title: spec.title.to_owned(),
                    description: spec.description.to_owned(),
                    input_schema: Value::Object(t.input_schema().clone()),
                    access: spec.access,
                    toolset: spec.toolset,
                    data_classes: t.required_classes().to_vec(),
                    untrusted_output: spec.untrusted_output,
                    external_channel: spec.external_channel,
                    proxied: false,
                }
            })
            .collect();
        listed.extend(proxy::list_in_process(&self.registry, cx).await);
        listed
    }

    async fn call(&self, cx: &Ctx, wire_name: &str, args: Value) -> Result<ToolOutput, ToolError> {
        let started = Instant::now();
        let tool = self
            .registry
            .get(wire_name)
            .filter(|t| self.registry.is_enabled(t) && visible(t, cx.principal()));
        let span = call::call_span(cx, tool.map(|t| t.spec().name));
        let work = async {
            if tool.is_none() {
                // No visible static tool: a proxied one answers, with its own audit record.
                if let Some(answer) = proxy::call_in_process(
                    &self.registry,
                    self.audit.as_ref(),
                    self.projects.as_deref(),
                    cx,
                    wire_name,
                    &args,
                    started,
                )
                .await
                {
                    return answer;
                }
            }
            let settled = match tool {
                None => None,
                Some(tool) => Some(match call::hold_write(&self.registry, tool) {
                    Err(failure) => Err(failure),
                    Ok(_hold) => {
                        call::execute(tool, cx, args.clone(), None, None, self.projects.as_deref())
                            .await
                    }
                }),
            };
            call::record(
                self.audit.as_ref(),
                cx,
                tool.map(|t| t.spec().name),
                &args,
                settled.as_ref(),
                started,
            );
            match settled {
                // Hidden and unknown are one answer, so the listing is no oracle.
                None => Err(ToolError::new(
                    ErrorCode::NotFound,
                    self.registry
                        .not_installed(wire_name)
                        .unwrap_or_else(|| "unknown tool".to_owned()),
                )),
                Some(Ok(success)) => Ok(ToolOutput::with_outcome(success.value, success.outcome)),
                Some(Err(failure)) => Err(tool_error(failure)),
            }
        };
        work.instrument(span).await
    }
}
