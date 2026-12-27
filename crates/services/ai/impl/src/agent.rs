//! Manual, append-only client-tool turns over the shared request pipeline (D13).

use std::collections::BTreeSet;

use futures_util::{StreamExt, stream::FuturesUnordered};
use serde_json::{Value, json};
use tokio::time::Instant;
use wrapt_ai_api::{
    AgentInput, AgentOutcome, AgentStop, AiError, Halt, LoopLimits, OnTruncated, RouteSpec,
    StopReason, ToolOutcome, Toolbelt, Usage,
};
use wrapt_core::{Ctx, principal::DataClass};

use crate::{
    Ai,
    pipeline::{deadline, echo},
    provider::wire::{Message, Tool, ToolChoice},
    request::STREAM_THRESHOLD,
};

// G1's resume contract is Vec<Value>, with no separate classes_seen field. Keep local
// class metadata on messages, outside raw assistant blocks. Deserializing Message
// strips this field before transport; serialized outcomes retain the resume envelope.
const CLASSES: &str = "_wrapt_ai_classes";

pub(crate) async fn run(
    ai: &Ai,
    cx: &Ctx,
    route: &'static RouteSpec,
    belt: &dyn Toolbelt,
    limits: LoopLimits,
    input: AgentInput,
) -> Result<AgentOutcome, AiError> {
    if input.follow_up.is_some() && input.resume.is_none() {
        return Err(AiError::InvalidRequest);
    }
    let history: Option<Vec<Message>> = input
        .resume
        .as_ref()
        .map(|h| serde_json::from_value(json!(h)).map_err(|_| AiError::InvalidRequest))
        .transpose()?;
    let mut p = ai.prepare_with_history(route, input.call_input(), history.as_deref())?;
    let inner = ai.inner.as_ref().ok_or(AiError::NotConfigured)?;
    let follow_up = match &input.follow_up {
        Some(follow_up) => {
            let prompt = &inner.registry.lookup(route)?.prompt;
            Some(
                prompt
                    .render_follow_up(&follow_up.variables)
                    .map_err(|_| AiError::InvalidRequest)?,
            )
        }
        None => None,
    };
    let definitions = belt.tools();
    let mut names = BTreeSet::new();
    for tool in &definitions {
        tool.validate()?;
        if !names.insert(tool.name.as_str()) {
            return Err(AiError::InvalidRequest);
        }
        check_classes(&tool.data_classes, p.route.spec.allowed_classes)?;
    }
    let mut classes = input.classes.clone();
    let transcript = if let Some(history) = input.resume {
        for message in &history {
            if let Some(saved) = message.get(CLASSES) {
                let saved: Vec<DataClass> =
                    serde_json::from_value(saved.clone()).map_err(|_| AiError::InvalidRequest)?;
                check_classes(&saved, &input.classes)?;
                extend_classes(&mut classes, &saved);
            }
        }
        p.request.messages =
            serde_json::from_value(json!(history)).map_err(|_| AiError::InvalidRequest)?;
        if p.request.messages.is_empty() {
            return Err(AiError::InvalidRequest);
        }
        let mut history = history;
        if let Some(text) = follow_up {
            let message = Message {
                role: crate::provider::wire::Role::User,
                content: vec![json!({"type": "text", "text": text})],
            };
            history.push(saved_message(&message, &classes));
            p.request.messages.push(message);
        }
        history
    } else {
        p.request
            .messages
            .iter()
            .map(|m| saved_message(m, &classes))
            .collect()
    };
    p.request.tools = definitions.iter().map(Tool::from).collect();
    p.request.tool_choice = (!definitions.is_empty()).then_some(ToolChoice::Auto);
    let run_deadline = Instant::now() + limits.wall_clock;
    let mut out = AgentOutcome {
        stop: AgentStop::Completed,
        final_value: None,
        transcript,
        turns: 0,
        tool_calls: 0,
        usage: Usage::default(),
        call_ids: vec![],
        classes_seen: classes,
        provenance: None,
    };
    let mut pauses = 0;
    loop {
        if Instant::now() >= run_deadline {
            out.stop = AgentStop::WallClock;
            break;
        }
        if out.turns >= limits.max_turns {
            out.stop = AgentStop::TurnLimit;
            break;
        }
        if out.tool_calls >= limits.max_tool_calls {
            out.stop = AgentStop::ToolCallLimit;
            break;
        }
        p.input.classes.clone_from(&out.classes_seen);
        let turn_deadline = deadline(cx, p.route.spec.timeout).min(run_deadline);
        let (route_max_tokens, route_stream) = (p.request.max_tokens, p.request.stream);
        let mut retried = false;
        let mut kind = "agent_turn";
        let mut halted = false;
        // The admission hook runs right before every provider attempt (each turn, a truncation
        // retry, a continuation, and a retry after a rate-limit or transient failure), after any
        // wait, so a change while the run waits stops the next send (ADR-0129).
        let refused: std::sync::Mutex<Option<Halt>> = std::sync::Mutex::new(None);
        let seen = out.classes_seen.clone();
        let check = || -> futures_util::future::BoxFuture<'_, Result<(), AiError>> {
            Box::pin(async {
                belt.admit(&seen).await.map_err(|halt| {
                    *refused
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(halt);
                    AiError::Cancelled
                })
            })
        };
        let turn = loop {
            let turn = inner
                .turn(
                    cx,
                    &p,
                    kind,
                    turn_deadline,
                    Some(&check),
                    |response| match response.stop_reason {
                        Some(StopReason::PauseTurn) if pauses >= 3 => Err(AiError::InvalidRequest),
                        Some(StopReason::ToolUse | StopReason::PauseTurn) => Ok(()),
                        _ => inner.value(&p, response).map(|_| ()),
                    },
                )
                .await;
            let refusal = refused
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(halt) = refusal {
                if let Some(provenance) = &turn.provenance {
                    out.call_ids.push(provenance.ai_call_id);
                }
                out.stop = AgentStop::Halted {
                    reason: halt.reason,
                };
                halted = true;
                break None;
            }
            if let Some(provenance) = &turn.provenance {
                out.turns += 1;
                out.call_ids.push(provenance.ai_call_id);
                out.provenance = Some(provenance.clone());
            }
            if let Some(response) = &turn.response {
                add_usage(&mut out.usage, response.usage.tokens());
            }
            if let Err(AiError::Truncated {
                context_window: false,
            }) = &turn.result
                && let OnTruncated::RetryOnce { max_tokens } = p.route.spec.on_truncated
                && !retried
                // The retry is a provider request: it needs a turn of the budget.
                && out.turns < limits.max_turns
            {
                // The partial answer is dropped: the same messages are sent again.
                retried = true;
                kind = "truncation_retry";
                p.request.max_tokens = max_tokens;
                p.request.stream = max_tokens > STREAM_THRESHOLD;
                continue;
            }
            break Some(turn);
        };
        p.request.max_tokens = route_max_tokens;
        p.request.stream = route_stream;
        if halted {
            break;
        }
        let Some(turn) = turn else {
            out.stop = AgentStop::Interrupted(AiError::Internal);
            break;
        };
        if let Err(error) = turn.result {
            // Tool requests enter saved history only together with their safe results.
            // A persistence failure must leave a request that can be sent again on resume.
            if turn.persisted
                && let Some(response) = &turn.response
                && response.stop_reason != Some(StopReason::ToolUse)
            {
                out.transcript
                    .push(saved_message(&echo(response), &out.classes_seen));
            }
            out.stop = match error {
                AiError::Refused { category } => AgentStop::Refused { category },
                AiError::Truncated { context_window } => AgentStop::Truncated { context_window },
                AiError::Timeout if Instant::now() >= run_deadline => AgentStop::WallClock,
                error => AgentStop::Interrupted(error),
            };
            break;
        }
        let Some(response) = turn.response else {
            out.stop = AgentStop::Interrupted(AiError::Internal);
            break;
        };
        let assistant = echo(&response);
        match response.stop_reason.as_ref() {
            Some(StopReason::ToolUse) => {
                pauses = 0;
                if out.turns >= limits.max_turns {
                    out.stop = AgentStop::TurnLimit;
                    break;
                }
                let calls: Result<Vec<_>, AiError> = assistant
                    .content
                    .iter()
                    .filter(|b| b["type"] == "tool_use")
                    .map(|b| {
                        let id = b["id"].as_str().ok_or(AiError::InvalidRequest)?;
                        let name = b["name"].as_str().ok_or(AiError::InvalidRequest)?;
                        let args = b.get("input").cloned().ok_or(AiError::InvalidRequest)?;
                        Ok((id.to_owned(), name.to_owned(), args))
                    })
                    .collect();
                let calls = match calls {
                    Ok(calls) if !calls.is_empty() => calls,
                    _ => {
                        out.stop = AgentStop::Interrupted(AiError::InvalidRequest);
                        break;
                    }
                };
                let count = u32::try_from(calls.len()).unwrap_or(u32::MAX);
                if count > limits.max_tool_calls.saturating_sub(out.tool_calls) {
                    out.stop = AgentStop::ToolCallLimit;
                    break;
                }
                out.tool_calls += count;
                let mut pending: FuturesUnordered<_> = calls
                    .iter()
                    .enumerate()
                    .map(|(index, (_, name, args))| {
                        let offered = names.contains(name.as_str());
                        async move {
                            let outcome = if offered {
                                belt.call(cx, name, args.clone()).await
                            } else {
                                ToolOutcome {
                                    content: "Unknown tool".into(),
                                    is_error: true,
                                    data_classes: vec![],
                                }
                            };
                            (index, outcome)
                        }
                    })
                    .collect();
                let mut outcomes = vec![None; calls.len()];
                let mut tool_stop = None;
                while !pending.is_empty() {
                    match tokio::time::timeout_at(run_deadline, pending.next()).await {
                        Ok(Some((index, outcome))) => {
                            if let Err(AiError::ClassNotAllowed { class }) =
                                check_classes(&outcome.data_classes, p.route.spec.allowed_classes)
                            {
                                tool_stop = Some(AgentStop::ClassNotAllowed { class });
                                break;
                            }
                            outcomes[index] = Some(outcome);
                        }
                        _ => {
                            tool_stop = Some(AgentStop::WallClock);
                            break;
                        }
                    }
                }
                if let Some(stop) = tool_stop {
                    out.stop = stop;
                    break;
                }
                let mut results = Vec::with_capacity(calls.len());
                for ((id, _, _), outcome) in calls.iter().zip(outcomes.into_iter().flatten()) {
                    extend_classes(&mut out.classes_seen, &outcome.data_classes);
                    results.push(json!({"type":"tool_result", "tool_use_id":id, "content":outcome.content, "is_error":outcome.is_error}));
                }
                let results = Message {
                    role: crate::provider::wire::Role::User,
                    content: results,
                };
                out.transcript
                    .push(saved_message(&assistant, &out.classes_seen));
                out.transcript
                    .push(saved_message(&results, &out.classes_seen));
                p.request.messages.extend([assistant, results]);
            }
            Some(StopReason::PauseTurn) => {
                out.transcript
                    .push(saved_message(&assistant, &out.classes_seen));
                p.request.messages.push(assistant);
                if pauses >= 3 {
                    out.stop = AgentStop::Interrupted(AiError::InvalidRequest);
                    break;
                }
                pauses += 1;
            }
            _ => {
                out.transcript
                    .push(saved_message(&assistant, &out.classes_seen));
                match inner.value(&p, &response) {
                    Ok(value) => out.final_value = Some(value),
                    Err(error) => out.stop = AgentStop::Interrupted(error),
                }
                break;
            }
        }
    }
    Ok(out)
}

pub(crate) fn check_classes(classes: &[DataClass], allowed: &[DataClass]) -> Result<(), AiError> {
    for &class in classes {
        if class == DataClass::Secrets || !allowed.contains(&class) {
            return Err(AiError::ClassNotAllowed { class });
        }
    }
    Ok(())
}
fn extend_classes(target: &mut Vec<DataClass>, classes: &[DataClass]) {
    for &class in classes {
        if !target.contains(&class) {
            target.push(class);
        }
    }
}
fn saved_message(message: &Message, classes: &[DataClass]) -> Value {
    let mut saved = json!(message);
    if !classes.is_empty() {
        saved[CLASSES] = json!(classes);
    }
    saved
}
fn add_usage(total: &mut Usage, usage: Usage) {
    total.input_tokens = total.input_tokens.saturating_add(usage.input_tokens);
    total.output_tokens = total.output_tokens.saturating_add(usage.output_tokens);
    total.cache_read_tokens = total
        .cache_read_tokens
        .saturating_add(usage.cache_read_tokens);
    total.cache_creation_tokens = total
        .cache_creation_tokens
        .saturating_add(usage.cache_creation_tokens);
    total.web_search_requests = total
        .web_search_requests
        .saturating_add(usage.web_search_requests);
}
