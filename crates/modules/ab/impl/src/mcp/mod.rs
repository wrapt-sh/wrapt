//! A/B tests MCP tools (plan D19, PRD-08 section 9, ADR-0012): the read toolset `ab` (5 tools)
//! and the write toolset `ab-write` (3 tools). Reads compose the same service calls as REST.
//! `ab.propose_experiment` and `ab.submit_review` are ungated: they only create or advance an
//! inert draft, and approval and launch stay with people. `ab.propose_change` is review-gated
//! (C8) through the `ab.change` handler.

mod args;
mod read;
mod write;

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_ab_api::AbError;
use wrapt_core::{ErrorCode, id::UserId};
use wrapt_http::ApiError;
use wrapt_identity::Identity;
use wrapt_mcp_api::{Access, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};

use crate::{LateAb, service::Service};

/// Complete JSON results stay within this many characters.
pub(crate) const BUDGET: usize = 24_000;

pub(crate) fn unavailable() -> ToolError {
    ToolError::new(
        ErrorCode::ServiceUnavailable,
        "the A/B tests module is not available yet",
    )
}

pub(crate) fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorCode::ValidationFailed, message)
}

/// Maps a service error to the tool error an agent can act on; messages name keys and rules.
pub(crate) fn ab_error(error: AbError) -> ToolError {
    match error {
        AbError::Invalid(errors) => invalid(
            errors
                .iter()
                .map(|e| format!("{}: {}", e.pointer, e.message))
                .collect::<Vec<_>>()
                .join("; "),
        ),
        AbError::VersionConflict { current } => ToolError::new(
            ErrorCode::VersionConflict,
            "the record changed since expected_version",
        )
        .with_hint(format!("its current version is {current}; read it again")),
        AbError::PreconditionRequired => ToolError::new(
            ErrorCode::PreconditionRequired,
            "send expected_version, the version you read",
        ),
        other => other.into(),
    }
}

pub(crate) fn query_error(error: &ApiError) -> ToolError {
    let problem = error.problem();
    ToolError::new(
        problem.code,
        problem.detail.as_deref().unwrap_or("the query failed"),
    )
    .sanitized()
}

pub(crate) fn chars(value: &Value) -> usize {
    serde_json::to_string(value).map_or(usize::MAX, |s| s.chars().count())
}

pub(crate) fn too_large() -> ToolError {
    ToolError::new(
        ErrorCode::PayloadTooLarge,
        "a single row exceeds the 24,000-character result budget",
    )
}

/// After a page was built with `limit` rows: `None` when it fits, otherwise a smaller limit to
/// rebuild it with, so `next_cursor` always follows the last row returned.
pub(crate) fn shrink(limit: u32, page: &Value) -> Result<Option<u32>, ToolError> {
    let size = chars(page);
    if size <= BUDGET {
        return Ok(None);
    }
    if limit <= 1 {
        return Err(too_large());
    }
    let scaled = u64::from(limit) * (BUDGET as u64) * 9 / 10 / (size as u64).max(1);
    Ok(Some(u32::try_from(scaled).unwrap_or(1).clamp(1, limit - 1)))
}

fn shorten(value: &mut Value, max: usize) {
    match value {
        Value::String(s) if s.chars().count() > max => {
            *s = s.chars().take(max).collect::<String>() + "...";
        }
        Value::Array(items) => items.iter_mut().for_each(|v| shorten(v, max)),
        Value::Object(map) => map.values_mut().for_each(|v| shorten(v, max)),
        _ => {}
    }
}

/// Pointers to the arrays with more than one element, with their serialized size.
fn arrays(value: &Value, at: &mut String, out: &mut Vec<(String, usize)>) {
    match value {
        Value::Array(items) => {
            if items.len() > 1 {
                out.push((at.clone(), chars(value)));
            }
            for (i, v) in items.iter().enumerate() {
                let len = at.len();
                at.push_str(&format!("/{i}"));
                arrays(v, at, out);
                at.truncate(len);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                let len = at.len();
                at.push('/');
                at.push_str(&k.replace('~', "~0").replace('/', "~1"));
                arrays(v, at, out);
                at.truncate(len);
            }
        }
        _ => {}
    }
}

/// Keeps a complete result within the budget: long strings are cut, then the largest list is
/// halved until it fits, and `truncated` says so.
pub(crate) fn fit(mut value: Value) -> Result<Value, ToolError> {
    if chars(&value) <= BUDGET {
        return Ok(value);
    }
    shorten(&mut value, 600);
    let mut cut = false;
    while chars(&value) > BUDGET - 64 {
        let mut found = Vec::new();
        arrays(&value, &mut String::new(), &mut found);
        let Some((pointer, _)) = found.into_iter().max_by_key(|(_, size)| *size) else {
            return Err(too_large());
        };
        if let Some(Value::Array(items)) = value.pointer_mut(&pointer) {
            items.truncate(items.len() / 2);
            cut = true;
        }
    }
    if cut && let Some(object) = value.as_object_mut() {
        object.insert("truncated".into(), json!(true));
    }
    Ok(value)
}

/// Person names for ids, looked up once per call.
pub(crate) struct Names<'a> {
    identity: &'a Identity,
    cache: HashMap<UserId, Value>,
}

impl<'a> Names<'a> {
    pub(crate) fn new(identity: &'a Identity) -> Self {
        Self {
            identity,
            cache: HashMap::new(),
        }
    }

    pub(crate) async fn person(&mut self, id: Option<UserId>) -> Result<Value, ToolError> {
        let Some(id) = id else {
            return Ok(Value::Null);
        };
        if let Some(v) = self.cache.get(&id) {
            return Ok(v.clone());
        }
        let user = self.identity.user(id).await.map_err(|_| unavailable())?;
        let value = json!({"id": id, "name": user.map(|u| u.display_name)});
        self.cache.insert(id, value.clone());
        Ok(value)
    }
}

pub(crate) fn service(late: &LateAb) -> Result<Service, ToolError> {
    late.deps()
        .map(|deps| Service::new(deps.clone()))
        .ok_or_else(unavailable)
}

#[derive(Clone, Copy)]
pub(crate) enum Tool {
    SearchExperiments,
    GetExperiment,
    GetResults,
    PlanSample,
    GetFlags,
    ProposeExperiment,
    SubmitReview,
    ProposeChange,
}

impl Tool {
    const ALL: [Self; 8] = [
        Self::SearchExperiments,
        Self::GetExperiment,
        Self::GetResults,
        Self::PlanSample,
        Self::GetFlags,
        Self::ProposeExperiment,
        Self::SubmitReview,
        Self::ProposeChange,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::SearchExperiments => "ab.search_experiments",
            Self::GetExperiment => "ab.get_experiment",
            Self::GetResults => "ab.get_results",
            Self::PlanSample => "ab.plan_sample",
            Self::GetFlags => "ab.get_flags",
            Self::ProposeExperiment => "ab.propose_experiment",
            Self::SubmitReview => "ab.submit_review",
            Self::ProposeChange => "ab.propose_change",
        }
    }

    const fn is_read(self) -> bool {
        matches!(
            self,
            Self::SearchExperiments
                | Self::GetExperiment
                | Self::GetResults
                | Self::PlanSample
                | Self::GetFlags
        )
    }
}

async fn run(late: &LateAb, tool: Tool, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let s = service(late)?;
    match tool {
        Tool::SearchExperiments => read::search(&s, call).await,
        Tool::GetExperiment => read::get_experiment(&s, call).await,
        Tool::GetResults => read::get_results(&s, call).await,
        Tool::PlanSample => read::plan_sample(&s, call).await,
        Tool::GetFlags => read::get_flags(&s, call).await,
        write_tool => write::run(late, &s, write_tool, call).await,
    }
}

type Definition = (
    &'static str,
    &'static str,
    fn() -> schemars::Schema,
    fn() -> schemars::Schema,
);

fn definition(tool: Tool) -> Definition {
    match tool {
        Tool::SearchExperiments => (
            "Search experiments",
            "search, find, list, experiments, a/b tests, registry, running, drafts, decided, owner, surface, property, metric, alert. Lists experiments with key, title, status, owner, origin task and the primary result summary. Filter by status or view, owner, surface, property, metric, decision, open alerts, needs a decision, origin task and free text. limit defaults to 20, maximum 100. Follow next_cursor with the same query; truncated marks a page with more results. Complete JSON stays within 24,000 characters.",
            args::search_experiments,
            args::read_output,
        ),
        Tool::GetExperiment => (
            "Get experiment",
            "get, read, experiment, hypothesis, variants, metrics, plan, phase, links, decision, status. Reads one experiment by key (AB-n): hypothesis, variants, metrics, the plan, targeting, links, the decision and the version to send as expected_version. Complete JSON stays within 24,000 characters; long lists are cut and truncated is true.",
            args::get_experiment,
            args::read_output,
        ),
        Tool::GetResults => (
            "Get experiment results",
            "results, lift, confidence interval, guardrails, SRM, health, progress, forecast, alerts, snapshot, readout. Reads the latest result snapshot of every metric (lift, interval, verdict), the health (progress, forecast, sample ratio) and the open alerts of one experiment. Reading does not mark a result as viewed. Complete JSON stays within 24,000 characters; the exposure series is cut first.",
            args::get_results,
            args::read_output,
        ),
        Tool::PlanSample => (
            "Plan sample size",
            "plan, power, sample size, duration, minimum detectable effect, MDE, calculator. The power calculator: units per arm and duration in whole weeks for a baseline and a minimum detectable lift, or the detectable lift for a units budget. Read-only: it never writes a plan to an experiment.",
            args::plan_sample,
            args::read_output,
        ),
        Tool::GetFlags => (
            "Get flags",
            "flags, feature flag, rules, rollout, kill switch, environment, targeting. With flag, reads one flag with its rules and kill state per environment and the version to send as expected_version; without it, lists flags in brief. environment narrows to one environment.",
            args::get_flags,
            args::read_output,
        ),
        Tool::ProposeExperiment => (
            "Propose experiment",
            "propose, draft, create, experiment, a/b test, hypothesis, variants, metrics, plan. Creates an experiment draft from an accepted task (origin_task is required) or, with experiment and expected_version, updates a draft or one in review. The draft is inert and stays marked ai_drafted until a person edits or submits it. It never starts. Reuse idempotency_key only with the identical request.",
            args::propose_experiment,
            args::write_output,
        ),
        Tool::SubmitReview => (
            "Submit experiment for review",
            "submit, review, send, draft, checklist, approval. Sends a draft to review once its launch checklist is complete (a missing item is reported). Approval and launch stay with a person; this never approves. Reuse idempotency_key only with the identical request.",
            args::submit_review,
            args::write_output,
        ),
        Tool::ProposeChange => (
            "Propose experiment or flag change",
            "propose, change, extend, replan, stop, decide, decision, flag, rules, kill, restore, review. Proposes an extension, re-plan, stop, decision, flag-rule or flag kill/restore change. It always goes to human review (PC-n), whatever the grant: nothing changes until a person approves. The reviewer sees the change and the current result. Needs expected_version. Reuse idempotency_key only with the identical request.",
            args::propose_change,
            args::write_output,
        ),
    }
}

fn spec(late: &LateAb, tool: Tool) -> ToolSpec {
    let (title, description, input, output) = definition(tool);
    let read = tool.is_read();
    let late = late.clone();
    ToolSpec {
        name: tool.name(),
        title,
        description,
        toolset: if read { Toolset::Ab } else { Toolset::AbWrite },
        access: if read { Access::Read } else { Access::Write },
        scopes: if read { &["ab:read"] } else { &["ab:write"] },
        data_classes: &[],
        external_channel: false,
        untrusted_output: true,
        run_scoped: false,
        input,
        output,
        always_load: false,
        expensive: false,
        handler: Arc::new(move |call| {
            let late = late.clone();
            Box::pin(async move { run(&late, tool, call).await })
        }),
    }
}

/// The A/B tests toolsets (`ab`, `ab-write`) over the late-bound dependencies the shell adapter
/// fills; until then every call answers `service_unavailable`.
#[must_use]
#[allow(clippy::needless_pass_by_value)] // the same shape as the other modules' tool builders
pub fn mcp_tools(late: LateAb) -> Vec<ToolSpec> {
    Tool::ALL.into_iter().map(|t| spec(&late, t)).collect()
}
