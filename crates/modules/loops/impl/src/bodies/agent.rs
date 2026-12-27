//! The `agent` executor class (AG7 D9): one step, `agent`, that runs the model's tool-use loop
//! (`wrapt_ai_api::AiService::agent_loop`) over the run's [`LoopToolbelt`].
//!
//! * **No resume.** SV5 returns the transcript only when the loop returns, so there is
//!   no checkpoint inside the step. When the step is attempted again after tools were charged (a
//!   crash or a lost lease, effects may have committed), the run ends `executor_error`
//!   ("interrupted; not resumed") without calling the model and keeps what was recorded. A
//!   retryable AI failure is retried (D5) only when this attempt dispatched no write.
//! * **Limits** are cumulative: the tool-call counter lives in the database, the loop gets what is
//!   left, the wall clock is `deadline_at - now`.
//! * **Routes.** A const route fixes its effort, so there is one route per effort a version can ask
//!   for (`low`, `medium`, `high`, `xhigh`); the version's `effort` picks it, `medium` by default.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Map, Value, json};
use wrapt_ai_api::{
    AgentInput, AgentOutcome, AgentStop, AiError, AiService, CachePolicy, Effort, Fallback, Lane,
    LoopLimits, Model, OnTruncated, Output, PromptRef, PromptSet, PromptSource, Residency, Retry,
    RouteSpec, Ttl,
};
use wrapt_core::principal::DataClass;
use wrapt_core::time::Timestamp;
use wrapt_loops_api::ErrorClass;
use wrapt_mcp_api::ToolInvoker;

use super::toolbelt::{BeltInit, LoopToolbelt};
use crate::engine::{BodyNext, DEFAULT_TOOL_CALLS, RunBody, RunCx, RunError};
use crate::loop_steps;

/// The default turn limit (`limits.iterations`).
const DEFAULT_TURNS: u32 = 40;
/// The longest summary taken from the agent's final text, in characters.
const MAX_SUMMARY: usize = 500;
/// The most assistant messages copied into the run log.
const MAX_MESSAGES: usize = 200;
/// The longest assistant message copied into the run log, in characters.
const MAX_MESSAGE_CHARS: usize = 4_000;
/// The wall clock a version may ask for at most (minutes) plus the step's margin (5 minutes).
const STEP_TIMEOUT: Duration = Duration::from_secs((240 + 5) * 60);

/// What every agent route shares; only the id and the effort differ.
const fn route(id: &'static str, effort: Effort) -> RouteSpec {
    RouteSpec {
        id,
        prompt: PromptRef {
            id: "loops.agent_run",
            version: 2,
        },
        model: Model::Opus5_5,
        effort,
        max_tokens: 16_000,
        output: Output::Text,
        cache: CachePolicy::StaticPrefix { ttl: Ttl::M5 },
        fallback: Fallback::None,
        on_truncated: OnTruncated::Fail,
        residency: Residency::Default,
        // A loop declares at most the classes the owner holds (checked at publish and on every
        // call); the route only has to admit what a version may declare. Never `secrets`.
        allowed_classes: &[
            DataClass::Revenue,
            DataClass::CrmPii,
            DataClass::RecordingsPrivate,
            DataClass::AnalyticsPii,
        ],
        lane: Lane::Pipeline,
        batchable: false,
        // One model request (a turn), not the run: the run's wall clock is the loop's limit.
        timeout: Duration::from_secs(600),
    }
}

/// The agent run at low effort.
pub const AGENT_RUN_LOW: RouteSpec = route("loops.agent_run.low", Effort::Low);
/// The agent run at medium effort (the default).
pub const AGENT_RUN_MEDIUM: RouteSpec = route("loops.agent_run.medium", Effort::Medium);
/// The agent run at high effort.
pub const AGENT_RUN_HIGH: RouteSpec = route("loops.agent_run.high", Effort::High);
/// The agent run at extra-high effort.
pub const AGENT_RUN_XHIGH: RouteSpec = route("loops.agent_run.xhigh", Effort::XHigh);

/// The agent prompt: embedded and hash-locked (`prompts.lock`, verified by `build.rs`).
pub const AGENT_PROMPTS: PromptSet = PromptSet {
    lock: include_str!("../../prompts.lock"),
    sources: &[
        PromptSource {
            path: "agent_run/v1.md.j2",
            source: include_str!("../../prompts/agent_run/v1.md.j2"),
        },
        PromptSource {
            path: "agent_run/v2.md.j2",
            source: include_str!("../../prompts/agent_run/v2.md.j2"),
        },
    ],
};

/// Every agent route with its prompt set, for `AppBuilder::ai_route`.
#[must_use]
pub fn agent_routes() -> [(&'static RouteSpec, PromptSet); 4] {
    [
        (&AGENT_RUN_LOW, AGENT_PROMPTS),
        (&AGENT_RUN_MEDIUM, AGENT_PROMPTS),
        (&AGENT_RUN_HIGH, AGENT_PROMPTS),
        (&AGENT_RUN_XHIGH, AGENT_PROMPTS),
    ]
}

/// The route for a version's `effort` (`medium` when absent or unknown).
#[must_use]
pub fn route_for(effort: Option<&str>) -> &'static RouteSpec {
    match effort {
        Some("low") => &AGENT_RUN_LOW,
        Some("high") => &AGENT_RUN_HIGH,
        Some("xhigh") => &AGENT_RUN_XHIGH,
        _ => &AGENT_RUN_MEDIUM,
    }
}

/// The `agent` body. Register it with `Bodies::add`.
#[derive(Clone)]
pub struct AgentBody {
    ai: Arc<dyn AiService>,
    tools: Arc<dyn ToolInvoker>,
}

impl std::fmt::Debug for AgentBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentBody").finish_non_exhaustive()
    }
}

impl AgentBody {
    /// A body that calls the model through `ai` and tools through `tools`.
    #[must_use]
    pub fn new(ai: Arc<dyn AiService>, tools: Arc<dyn ToolInvoker>) -> Self {
        Self { ai, tools }
    }
}

fn plus(a: u64, b: u64) -> u64 {
    a.saturating_add(b)
}

/// The run's token use, added to what earlier attempts stored.
fn merged_usage(before: &Value, usage: &wrapt_ai_api::Usage) -> Value {
    let get = |name: &str| before.get(name).and_then(Value::as_u64).unwrap_or(0);
    json!({
        "input_tokens": plus(get("input_tokens"), usage.input_tokens),
        "output_tokens": plus(get("output_tokens"), usage.output_tokens),
        "cache_read_tokens": plus(get("cache_read_tokens"), usage.cache_read_tokens),
        "cache_creation_tokens": plus(get("cache_creation_tokens"), usage.cache_creation_tokens),
        "web_search_requests": plus(get("web_search_requests"), usage.web_search_requests),
    })
}

/// A failed model call as the run's error: retried when it may pass and no write was made.
fn model_error(error: &AiError, wrote: bool) -> RunError {
    let message = format!("The model call failed ({}).", error.code());
    match error.retry() {
        Retry::After(wait) if !wrote => RunError::Transient {
            class: ErrorClass::ExecutorError,
            message,
            retry_after: Some(wait),
        },
        Retry::Backoff if !wrote => RunError::transient(ErrorClass::ExecutorError, message),
        _ => RunError::ExecutorError(message),
    }
}

/// The assistant text blocks of a transcript, in order.
fn assistant_texts(transcript: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for message in transcript {
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        match message.get("content") {
            Some(Value::String(text)) => out.push(text.clone()),
            Some(Value::Array(blocks)) => {
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) == Some("text")
                        && let Some(text) = block.get("text").and_then(Value::as_str)
                    {
                        out.push(text.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn final_text(outcome: &AgentOutcome) -> String {
    match &outcome.final_value {
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(other) if !other.is_null() => other.to_string(),
        _ => assistant_texts(&outcome.transcript)
            .pop()
            .unwrap_or_default()
            .trim()
            .to_owned(),
    }
}

fn remaining(cx: &RunCx<'_>) -> Option<Duration> {
    let deadline: Timestamp = cx.deadline_at()?;
    let left = deadline.as_jiff().duration_since(cx.now().as_jiff());
    Duration::try_from(left).ok().filter(|d| !d.is_zero())
}

impl AgentBody {
    /// Stores the attempt's turns and token use on the run and copies the assistant's text into
    /// the run log (bounded).
    async fn record(cx: &mut RunCx<'_>, outcome: &AgentOutcome) -> Result<(), RunError> {
        let usage = merged_usage(&cx.run.usage, &outcome.usage);
        let (run_id, turns) = (cx.run.id, i32::try_from(outcome.turns).unwrap_or(i32::MAX));
        let tx = cx.tx().await?;
        sqlx::query("UPDATE loops.run SET turns = turns + $2, usage = $3 WHERE id = $1")
            .bind(run_id)
            .bind(turns)
            .bind(&usage)
            .execute(&mut **tx)
            .await?;
        cx.run.usage = usage;
        cx.run.turns = cx.run.turns.saturating_add(turns);
        for text in assistant_texts(&outcome.transcript)
            .into_iter()
            .take(MAX_MESSAGES)
        {
            let text: String = text.chars().take(MAX_MESSAGE_CHARS).collect();
            cx.log("message.agent", json!({"text": text})).await?;
        }
        Ok(())
    }

    fn variables(cx: &RunCx<'_>) -> Map<String, Value> {
        let mut vars = Map::new();
        let mut put = |name: &str, value: String| {
            vars.insert(name.to_owned(), Value::String(value));
        };
        put("instructions", cx.definition().instructions.clone());
        put("loop_key", cx.loop_key());
        put("loop_name", cx.loop_row.name.clone());
        put("run_ref", cx.run_ref().to_owned());
        put("run_mode", cx.mode().as_str().to_owned());
        put("trigger_kind", cx.trigger().kind.as_str().to_owned());
        put("trigger_key", cx.trigger().key.clone());
        put("trigger_context", event_context_line(cx.trigger()));
        put(
            "last_successful_run_at",
            cx.last_successful_run_at()
                .map_or_else(|| "never".to_owned(), |at| at.to_string()),
        );
        vars
    }
}

/// What the prompt says about the event that started the run: type and subject only, from the
/// content-free context; `none` for a run that no event started.
fn event_context_line(trigger: &crate::TriggerContext) -> String {
    let Some(context) = &trigger.context else {
        return "none".to_owned();
    };
    let field = |name: &str| {
        context
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .chars()
            .take(120)
            .collect::<String>()
    };
    format!(
        "event {} about {} (event id {}, at {})",
        field("event_type"),
        field("subject"),
        field("event_id"),
        field("occurred_at"),
    )
}

#[async_trait]
impl RunBody for AgentBody {
    const ID: &'static str = "agent";
    const KIND: &'static str = "loops.execute.agent";
    const STEPS: &'static [&'static str] = loop_steps!["agent"];
    const TIMEOUT: Duration = STEP_TIMEOUT;

    async fn step(&self, _name: &str, cx: &mut RunCx<'_>) -> Result<BodyNext, RunError> {
        // A later attempt of this step after tool calls were charged: effects may have
        // committed and there is no checkpoint to continue from.
        if cx.step.attempt() > 1 && cx.run.tool_calls > 0 {
            return Err(RunError::ExecutorError(
                "The run was interrupted and is not resumed; what it recorded is kept.".to_owned(),
            ));
        }
        let limit = cx
            .definition()
            .limits
            .tool_calls
            .unwrap_or(DEFAULT_TOOL_CALLS);
        let used = u32::try_from(cx.run.tool_calls).unwrap_or(0);
        if used >= limit {
            return Err(RunError::LimitExceeded(format!(
                "The run reached its limit of {limit} tool calls."
            )));
        }
        // The turn limit is per run, like the tool-call limit: the attempts that came before
        // (persisted in `run.turns`) have used part of it (LOOP-FR-50).
        let turn_limit = cx.definition().limits.iterations.unwrap_or(DEFAULT_TURNS);
        let turns_left = turn_limit.saturating_sub(u32::try_from(cx.run.turns).unwrap_or(0));
        if turns_left == 0 {
            return Err(RunError::LimitExceeded(format!(
                "The run reached its limit of {turn_limit} turns."
            )));
        }
        let Some(wall_clock) = remaining(cx) else {
            return Err(RunError::Timeout(
                "The run passed its wall clock.".to_owned(),
            ));
        };
        let agent = cx.agent_cx().await?;
        let belt = LoopToolbelt::new(
            BeltInit {
                deps: cx.deps.clone(),
                system: cx.step.ctx().clone(),
                grant: cx.run.grant_id.map(wrapt_core::id::GrantId::from_uuid),
                definition: cx.definition().clone(),
                run_id: cx.run.id,
                mode: cx.mode(),
                allowed: cx.allowed_tools().to_vec(),
                tool_call_limit: limit,
                invoker: self.tools.clone(),
            },
            &agent,
        )
        .await;
        crate::plugin_tools::ensure_in_belt(
            cx.deps.plugin_tools.as_ref(),
            cx.step.ctx(),
            cx.definition(),
            belt.offered(),
            agent.principal(),
            cx.loop_row.project_id,
        )
        .await?;
        let limits = LoopLimits {
            max_turns: turns_left,
            max_tool_calls: limit - used,
            wall_clock,
        };
        let loop_key = cx.loop_key();
        let input = AgentInput {
            variables: Self::variables(cx),
            // What the run holds: the classes snapshotted when its grant was issued (D9).
            classes: cx
                .run
                .content_classes
                .iter()
                .filter_map(|c| c.parse().ok())
                .collect(),
            input_refs: vec![loop_key.clone()],
            subject_ref: Some(loop_key),
            run_ref: Some(cx.run_ref().to_owned()),
            thread_ref: None,
            resume: None,
            follow_up: None,
        };
        let route = route_for(cx.definition().effort.as_deref());

        // The loop runs without the step's transaction; a halt by the toolbelt (a revoked grant,
        // the tool-call limit) or a cancelled step drops it.
        let result = {
            let cancelled = cx.cancelled().clone();
            tokio::select! {
                r = self.ai.agent_loop(&agent, route, &belt, limits, input) => Some(r),
                () = belt.stop.cancelled() => None,
                () = cancelled.cancelled() => {
                    return Err(RunError::Store("the step was cancelled".to_owned()));
                }
            }
        };
        let (halt, wrote, reported, test_report) = {
            let mut tally = belt.tally();
            (
                tally.halt.take(),
                tally.dispatched_write,
                tally.reported,
                tally.test_report.take(),
            )
        };
        if let Some(Ok(outcome)) = &result {
            Self::record(cx, outcome).await?;
        }
        if let Some(error) = halt {
            return Err(error);
        }
        let outcome = match result {
            Some(Ok(outcome)) => outcome,
            Some(Err(error)) => {
                return Err(match error {
                    AiError::NotConfigured => {
                        RunError::ExecutorError("AI is not configured.".to_owned())
                    }
                    AiError::RouteDisabled => RunError::ExecutorError(
                        "The agent route is disabled by an administrator.".to_owned(),
                    ),
                    other => model_error(&other, wrote),
                });
            }
            None => return Err(RunError::ExecutorError("The run was stopped.".to_owned())),
        };
        match outcome.stop.clone() {
            AgentStop::Completed => {
                if let Some((summary, result)) = test_report {
                    cx.writer().report(&summary, result.as_ref()).await?;
                } else if !reported {
                    let text = final_text(&outcome);
                    let summary: String = if text.is_empty() {
                        "The agent finished without a summary.".to_owned()
                    } else {
                        text.chars().take(MAX_SUMMARY).collect()
                    };
                    cx.writer().report(&summary, None).await?;
                }
                Ok(BodyNext::Done)
            }
            AgentStop::Refused { category } => Err(RunError::Refusal(format!(
                "The model refused to continue{}.",
                category.map(|c| format!(" ({c})")).unwrap_or_default()
            ))),
            AgentStop::TurnLimit => Err(RunError::LimitExceeded(format!(
                "The run reached its limit of {turn_limit} turns."
            ))),
            AgentStop::ToolCallLimit => Err(RunError::LimitExceeded(format!(
                "The run reached its limit of {limit} tool calls."
            ))),
            AgentStop::WallClock => Err(RunError::Timeout(
                "The run passed its wall clock.".to_owned(),
            )),
            AgentStop::Truncated { .. } => Err(RunError::ExecutorError(
                "The model's answer was cut off.".to_owned(),
            )),
            AgentStop::ClassNotAllowed { class } => Err(RunError::ExecutorError(format!(
                "A tool result carried {class} data, which this run may not send to the model."
            ))),
            AgentStop::Halted { .. } => Err(RunError::ExecutorError(
                "The run was stopped before its next model request.".to_owned(),
            )),
            AgentStop::Interrupted(error) => Err(model_error(&error, wrote)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_event_line_names_type_and_subject_and_a_manual_run_says_none() {
        use crate::TriggerContext;
        use wrapt_loops_api::TriggerKind;
        let mut t = TriggerContext {
            kind: TriggerKind::Manual,
            key: "manual:1".to_owned(),
            fire_at: None,
            context: None,
        };
        assert_eq!(event_context_line(&t), "none");
        t.context = Some(json!({
            "event_id": "e1", "event_type": "campaigns.readout.recorded",
            "subject": "MC-3", "subject_id": "x", "occurred_at": "2026-11-02T10:00:00Z"
        }));
        let line = event_context_line(&t);
        assert!(line.contains("campaigns.readout.recorded") && line.contains("MC-3"));
    }

    #[test]
    fn every_agent_route_is_valid_and_its_prompt_is_locked() {
        for (route, prompts) in agent_routes() {
            route.validate().unwrap();
            assert!(route.id.starts_with("loops."));
            prompts.verify().unwrap();
        }
    }

    #[test]
    fn the_version_effort_picks_the_route_and_medium_is_the_default() {
        assert_eq!(route_for(None).id, "loops.agent_run.medium");
        assert_eq!(route_for(Some("nonsense")).id, "loops.agent_run.medium");
        assert_eq!(route_for(Some("low")).effort, Effort::Low);
        assert_eq!(route_for(Some("high")).effort, Effort::High);
        assert_eq!(route_for(Some("xhigh")).effort, Effort::XHigh);
        assert_eq!(route_for(Some("medium")).effort, Effort::Medium);
    }

    #[test]
    fn the_routes_admit_every_class_a_loop_may_declare_but_secrets() {
        let allowed = AGENT_RUN_MEDIUM.allowed_classes;
        assert!(!allowed.contains(&DataClass::Secrets));
        for class in DataClass::ALL.iter().filter(|c| **c != DataClass::Secrets) {
            assert!(allowed.contains(class), "{class}");
        }
    }

    #[test]
    fn retryable_model_errors_retry_only_before_a_write() {
        let limited = AiError::RateLimited {
            retry_after: Duration::from_secs(90),
        };
        assert!(matches!(
            model_error(&limited, false),
            RunError::Transient {
                retry_after: Some(d),
                ..
            } if d == Duration::from_secs(90)
        ));
        assert!(matches!(
            model_error(&limited, true),
            RunError::ExecutorError(_)
        ));
        assert!(matches!(
            model_error(&AiError::Unavailable, false),
            RunError::Transient {
                retry_after: None,
                ..
            }
        ));
        assert!(matches!(
            model_error(&AiError::InvalidRequest, false),
            RunError::ExecutorError(_)
        ));
    }
}
