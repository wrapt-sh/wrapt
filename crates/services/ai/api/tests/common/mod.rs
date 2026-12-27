#![allow(dead_code)]

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use serde_json::{Value, json};
use wrapt_ai_api::{
    AgentOutcome, AgentStop, AiResult, CachePolicy, CallInput, Effort, Fallback, Lane, LoopLimits,
    Model, OnTruncated, Output, PromptRef, Provenance, Residency, RouteSpec, StopReason, Usage,
};
use wrapt_core::Ctx;
use wrapt_core::time::ManualClock;

pub const ROUTE: RouteSpec = RouteSpec {
    id: "tasks.summarize",
    prompt: PromptRef {
        id: "tasks.summarize",
        version: 1,
    },
    model: Model::Opus5_5,
    effort: Effort::Medium,
    max_tokens: 4_000,
    output: Output::Text,
    cache: CachePolicy::None,
    fallback: Fallback::ServerDefault,
    on_truncated: OnTruncated::Fail,
    residency: Residency::Default,
    allowed_classes: &[],
    lane: Lane::Pipeline,
    batchable: true,
    timeout: Duration::from_secs(60),
};

pub fn input() -> CallInput {
    CallInput {
        variables: json!({"domain": "northstar.example"})
            .as_object()
            .unwrap()
            .clone(),
        classes: vec![],
        input_refs: vec!["N-12".into()],
        subject_ref: Some("T-7".into()),
        run_ref: Some("L-3".into()),
        thread_ref: Some("TH-9".into()),
    }
}

pub fn provenance() -> Provenance {
    Provenance {
        ai_call_id: "0192cafe-0000-7000-8000-000000000001".parse().unwrap(),
        model: "claude-opus-5-5".into(),
        prompt_id: "tasks.summarize".into(),
        prompt_version: 1,
        input_refs: vec!["N-12".into()],
        created_at: "2026-10-25T12:00:00Z".parse().unwrap(),
    }
}

pub fn usage() -> Usage {
    Usage {
        input_tokens: 100,
        output_tokens: 20,
        cache_read_tokens: 60,
        cache_creation_tokens: 40,
        web_search_requests: 1,
    }
}

pub fn result(value: Value) -> AiResult<Value> {
    AiResult {
        value,
        provenance: provenance(),
        usage: usage(),
        stop_reason: StopReason::EndTurn,
        served_model: "claude-opus-5-5".into(),
    }
}

pub fn limits() -> LoopLimits {
    LoopLimits {
        max_turns: 5,
        max_tool_calls: 10,
        wall_clock: Duration::from_secs(120),
    }
}

pub fn outcome() -> AgentOutcome {
    AgentOutcome {
        stop: AgentStop::Completed,
        final_value: Some(json!({"summary": "A fictional pilot."})),
        transcript: vec![json!({"role": "assistant", "content": []})],
        turns: 1,
        tool_calls: 0,
        usage: usage(),
        call_ids: vec![provenance().ai_call_id],
        classes_seen: vec![],
        provenance: Some(provenance()),
    }
}

pub fn ctx() -> Ctx {
    Ctx::system(
        "ai_contract_test",
        Arc::new(ManualClock::new("2026-10-25T12:00:00Z".parse().unwrap())),
    )
}

// Scripted futures and streams are ready immediately; a pending future is a test failure.
pub fn block_on<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("a scripted future must be ready immediately"),
    }
}
