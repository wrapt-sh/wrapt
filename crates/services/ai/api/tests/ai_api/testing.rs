#![allow(clippy::unwrap_used)]

use crate::common;

use std::collections::HashMap;
use std::future::{Future, poll_fn};

use serde::Deserialize;
use serde_json::{Value, json};
use wrapt_ai_api::testing::{
    Gate, Method, RecordedInput, ScriptEnd, ScriptStep, ScriptedAi, ScriptedLoop,
};
use wrapt_ai_api::{
    AgentInput, AgentStop, AiError, AiService, BatchCounts, BatchId, BatchItem, BatchItemResult,
    BatchProcessing, BatchStatus, FollowUp, Halt, RouteStatus, StreamEvent, ToolDef, ToolOutcome,
    Toolbelt, WebResult, WebSearch, call_json,
};
use wrapt_core::{Ctx, principal::DataClass};

use common::{ROUTE, block_on, ctx, input, limits, outcome, result};

struct EmptyTools;

#[async_trait::async_trait]
impl Toolbelt for EmptyTools {
    fn tools(&self) -> Vec<ToolDef> {
        vec![]
    }
    async fn call(&self, _: &Ctx, _: &str, _: Value) -> ToolOutcome {
        ToolOutcome {
            content: "Unknown tool".into(),
            is_error: true,
            data_classes: vec![],
        }
    }
}

#[test]
fn calls_return_fifo_results_and_errors_and_record_every_input() {
    let ai = ScriptedAi::default();
    ai.push_call(Ok(result(json!("first"))));
    ai.push_call(Err(AiError::Timeout));
    ai.push_call(Ok(result(json!("third"))));
    let service: &dyn AiService = &ai;
    assert_eq!(
        block_on(service.call(&ctx(), &ROUTE, input()))
            .unwrap()
            .value,
        json!("first")
    );
    assert_eq!(
        block_on(service.call(&ctx(), &ROUTE, input())),
        Err(AiError::Timeout)
    );
    assert_eq!(
        block_on(service.call(&ctx(), &ROUTE, input()))
            .unwrap()
            .value,
        json!("third")
    );
    let calls = ai.calls();
    assert_eq!(calls.len(), 3);
    for call in &calls {
        assert_eq!(call.method, Method::Call);
        assert_eq!(call.route_id, Some(ROUTE.id));
        assert_eq!(call.input, RecordedInput::Call(input()));
    }
    assert_eq!(
        block_on(service.call(&ctx(), &ROUTE, input())),
        Err(AiError::Internal)
    );
    assert_eq!(ai.calls().len(), 4);
}

#[test]
fn call_json_preserves_metadata_and_never_copies_deserializer_messages() {
    #[derive(Debug, Deserialize, PartialEq)]
    struct Summary {
        summary: String,
    }
    let ai = ScriptedAi::default();
    let original = result(json!({"summary":"Fictional pilot"}));
    ai.push_call(Ok(original.clone()));
    let typed = block_on(call_json::<Summary>(&ai, &ctx(), &ROUTE, input())).unwrap();
    assert_eq!(typed.value.summary, "Fictional pilot");
    assert_eq!(typed.provenance, original.provenance);
    assert_eq!(typed.usage, original.usage);
    assert_eq!(typed.stop_reason, original.stop_reason);
    assert_eq!(typed.served_model, original.served_model);
    ai.push_call(Ok(result(json!({"summary":{"secret":"canary.example"}}))));
    let error = block_on(call_json::<Summary>(&ai, &ctx(), &ROUTE, input())).unwrap_err();
    assert_eq!(
        error,
        AiError::SchemaInvalid {
            errors: vec!["/: type".into()]
        }
    );
    assert!(!format!("{error:?}").contains("canary.example"));
    assert!(
        !serde_json::to_string(&error)
            .unwrap()
            .contains("canary.example")
    );
    ai.push_call(Err(AiError::Refused { category: None }));
    assert_eq!(
        block_on(call_json::<Summary>(&ai, &ctx(), &ROUTE, input())),
        Err(AiError::Refused { category: None })
    );
}

#[test]
fn streams_yield_queued_events_and_end_after_errors() {
    let ai = ScriptedAi::default();
    let done = StreamEvent::Done(result(json!("complete")));
    ai.push_stream(Ok(vec![
        Ok(StreamEvent::TextDelta("com".into())),
        Ok(done.clone()),
    ]));
    let mut stream = block_on(ai.stream(&ctx(), &ROUTE, input())).unwrap();
    let next = block_on(poll_fn(|cx| stream.as_mut().poll_next(cx))).unwrap();
    assert_eq!(next, Ok(StreamEvent::TextDelta("com".into())));
    assert_eq!(
        block_on(poll_fn(|cx| stream.as_mut().poll_next(cx))),
        Some(Ok(done))
    );
    assert!(block_on(poll_fn(|cx| stream.as_mut().poll_next(cx))).is_none());
    ai.push_stream(Ok(vec![
        Err(AiError::Unavailable),
        Ok(StreamEvent::TextDelta("unreachable".into())),
    ]));
    let mut stream = block_on(ai.stream(&ctx(), &ROUTE, input())).unwrap();
    assert_eq!(
        block_on(poll_fn(|cx| stream.as_mut().poll_next(cx))),
        Some(Err(AiError::Unavailable))
    );
    assert!(block_on(poll_fn(|cx| stream.as_mut().poll_next(cx))).is_none());
    ai.push_stream(Err(AiError::NotConfigured));
    assert!(matches!(
        block_on(ai.stream(&ctx(), &ROUTE, input())),
        Err(AiError::NotConfigured)
    ));
    assert_eq!(ai.calls()[0].method, Method::Stream);
    assert_eq!(ai.calls()[0].input, RecordedInput::Call(input()));
}

#[test]
fn agent_calls_record_limits_tools_and_resume_input() {
    let ai = ScriptedAi::default();
    ai.push_agent_loop(Ok(outcome()));
    ai.push_agent_loop(Err(AiError::UnknownRoute));
    let mut agent = AgentInput::from(input());
    agent.resume = Some(vec![json!({"role":"assistant", "content":[]})]);
    assert_eq!(
        block_on(ai.agent_loop(&ctx(), &ROUTE, &EmptyTools, limits(), agent.clone())),
        Ok(outcome())
    );
    assert_eq!(
        block_on(ai.agent_loop(&ctx(), &ROUTE, &EmptyTools, limits(), agent.clone())),
        Err(AiError::UnknownRoute)
    );
    assert_eq!(ai.calls()[0].method, Method::AgentLoop);
    assert_eq!(ai.calls()[0].route_id, Some(ROUTE.id));
    assert_eq!(
        ai.calls()[0].input,
        RecordedInput::Agent {
            input: agent,
            limits: limits(),
            tools: vec![]
        }
    );
}

#[test]
fn batch_methods_have_independent_queues_and_record_inputs() {
    let ai = ScriptedAi::default();
    let batch = BatchId("batch_example".into());
    let items = vec![BatchItem {
        custom_id: "one".into(),
        input: input(),
    }];
    let status = BatchStatus {
        processing: BatchProcessing::InProgress,
        counts: BatchCounts {
            processing: 1,
            ..BatchCounts::default()
        },
        ended: None,
    };
    let results = vec![BatchItemResult {
        custom_id: "one".into(),
        result: Ok(result(json!("done"))),
    }];
    ai.push_batch_submit(Ok(batch.clone()));
    ai.push_batch_submit(Err(AiError::InvalidRequest));
    ai.push_batch_status(Ok(status.clone()));
    ai.push_batch_status(Err(AiError::Unavailable));
    ai.push_batch_results(Ok(results.clone()));
    ai.push_batch_results(Err(AiError::Cancelled));
    ai.push_batch_cancel(Ok(()));
    ai.push_batch_cancel(Err(AiError::Auth));
    let originals = HashMap::from([("one".into(), input())]);
    assert_eq!(
        block_on(ai.batch_submit(&ctx(), &ROUTE, items.clone())),
        Ok(batch.clone())
    );
    assert_eq!(block_on(ai.batch_status(&ctx(), &batch)), Ok(status));
    assert_eq!(
        block_on(ai.batch_results(&ctx(), &ROUTE, &batch, &originals)),
        Ok(results)
    );
    assert_eq!(block_on(ai.batch_cancel(&ctx(), &batch)), Ok(()));
    assert_eq!(
        block_on(ai.batch_submit(&ctx(), &ROUTE, items.clone())),
        Err(AiError::InvalidRequest)
    );
    assert_eq!(
        block_on(ai.batch_status(&ctx(), &batch)),
        Err(AiError::Unavailable)
    );
    assert_eq!(
        block_on(ai.batch_results(&ctx(), &ROUTE, &batch, &originals)),
        Err(AiError::Cancelled)
    );
    assert_eq!(
        block_on(ai.batch_cancel(&ctx(), &batch)),
        Err(AiError::Auth)
    );
    let calls = ai.calls();
    assert_eq!(calls[0].input, RecordedInput::BatchSubmit(items.clone()));
    assert_eq!(calls[0].route_id, Some(ROUTE.id));
    assert_eq!(calls[1].method, Method::BatchStatus);
    assert_eq!(calls[1].input, RecordedInput::Batch(batch.clone()));
    assert_eq!(calls[2].route_id, Some(ROUTE.id));
    assert_eq!(
        calls[2].input,
        RecordedInput::BatchResults {
            batch: batch.clone(),
            originals: items
        }
    );
    assert_eq!(calls[3].method, Method::BatchCancel);
    assert_eq!(calls[3].input, RecordedInput::Batch(batch));
}

#[test]
fn web_search_returns_queued_hits_or_errors_and_records_query_and_limit() {
    let ai = ScriptedAi::default();
    let hits = vec![WebResult {
        title: "Fictional pilot".into(),
        url: "https://northstar.example".into(),
        snippet: "Pilot".into(),
        age: None,
    }];
    ai.push_search(Ok(hits.clone()));
    ai.push_search(Err(AiError::Unavailable));
    let search: &dyn WebSearch = &ai;
    assert_eq!(
        block_on(search.search(&ctx(), "northstar.example", 5)),
        Ok(hits)
    );
    assert_eq!(
        block_on(search.search(&ctx(), "northstar.example", 2)),
        Err(AiError::Unavailable)
    );
    assert_eq!(ai.calls()[0].method, Method::Search);
    assert_eq!(ai.calls()[0].route_id, Some("ai.web_search"));
    assert_eq!(
        ai.calls()[0].input,
        RecordedInput::Search {
            query: "northstar.example".into(),
            limit: 5
        }
    );
    assert_eq!(
        ai.calls()[1].input,
        RecordedInput::Search {
            query: "northstar.example".into(),
            limit: 2
        }
    );
}

/// Offers `lookup`; records its calls and admissions, and refuses after `allow` admissions.
struct Recorder {
    allow: usize,
    log: std::sync::Mutex<Vec<String>>,
}
impl Recorder {
    fn new(allow: usize) -> Self {
        Self {
            allow,
            log: std::sync::Mutex::default(),
        }
    }
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}
#[async_trait::async_trait]
impl Toolbelt for Recorder {
    fn tools(&self) -> Vec<ToolDef> {
        vec![ToolDef {
            name: "lookup".into(),
            description: "Look up a fictional record".into(),
            input_schema: json!({"type":"object"}),
            data_classes: vec![],
        }]
    }
    async fn call(&self, _: &Ctx, name: &str, input: Value) -> ToolOutcome {
        self.log
            .lock()
            .unwrap()
            .push(format!("call {name} {input}"));
        ToolOutcome {
            content: format!("found {input}"),
            is_error: false,
            data_classes: vec![DataClass::CrmPii],
        }
    }
    async fn admit(&self, seen: &[DataClass]) -> Result<(), Halt> {
        let mut log = self.log.lock().unwrap();
        log.push(format!("admit {seen:?}"));
        if log.iter().filter(|l| l.starts_with("admit")).count() > self.allow {
            return Err(Halt {
                reason: "no more requests".into(),
            });
        }
        Ok(())
    }
}

#[test]
fn scripted_loop_drives_the_toolbelt_and_builds_the_transcript() {
    let ai = ScriptedAi::default();
    ai.push_scripted_loop(ScriptedLoop::answer(
        vec![
            ScriptStep::call("lookup", json!({"n": 1})),
            ScriptStep::call("missing", json!({})),
        ],
        "All done.",
    ));
    let belt = Recorder::new(10);
    let out = block_on(ai.agent_loop(&ctx(), &ROUTE, &belt, limits(), AgentInput::from(input())))
        .unwrap();
    assert_eq!(out.stop, AgentStop::Completed);
    assert_eq!(out.final_value, Some(json!("All done.")));
    assert_eq!((out.turns, out.tool_calls, out.call_ids.len()), (3, 2, 3));
    assert_eq!(out.classes_seen, vec![DataClass::CrmPii]);
    assert_eq!(
        belt.log(),
        [
            "admit []".to_owned(),
            "call lookup {\"n\":1}".to_owned(),
            "admit [CrmPii]".to_owned(),
            "admit [CrmPii]".to_owned(),
        ]
    );
    let roles: Vec<_> = out.transcript.iter().map(|m| m["role"].clone()).collect();
    assert_eq!(
        roles,
        [
            "user",
            "assistant",
            "user",
            "assistant",
            "user",
            "assistant"
        ]
    );
    assert_eq!(out.transcript[1]["content"][0]["type"], "tool_use");
    assert_eq!(out.transcript[1]["content"][0]["name"], "lookup");
    assert_eq!(
        out.transcript[2]["content"][0]["content"],
        "found {\"n\":1}"
    );
    assert_eq!(out.transcript[4]["content"][0]["content"], "Unknown tool");
    assert_eq!(out.transcript[4]["content"][0]["is_error"], true);
    assert_eq!(out.transcript[5]["content"][0]["text"], "All done.");
    let provenance = out.provenance.unwrap();
    assert_eq!(provenance.ai_call_id, out.call_ids[2]);
    assert_eq!(provenance.model, ROUTE.model.id());
    assert_eq!(provenance.prompt_id, ROUTE.prompt.id);
    assert_eq!(provenance.input_refs, vec!["N-12".to_owned()]);
}

#[test]
fn scripted_loop_records_the_follow_up_and_extends_the_resume_history() {
    let ai = ScriptedAi::default();
    ai.push_scripted_loop(ScriptedLoop::answer(vec![], "Because."));
    let history = vec![json!({"role": "assistant", "content": []})];
    let mut agent = AgentInput::from(input());
    agent.resume = Some(history.clone());
    agent.follow_up = Some(FollowUp {
        variables: json!({"question": "why?"}).as_object().unwrap().clone(),
    });
    let out =
        block_on(ai.agent_loop(&ctx(), &ROUTE, &EmptyTools, limits(), agent.clone())).unwrap();
    let RecordedInput::Agent {
        input: recorded, ..
    } = &ai.calls()[0].input
    else {
        panic!("an agent call");
    };
    assert_eq!(recorded.follow_up, agent.follow_up);
    assert_eq!(out.transcript.len(), 3);
    assert_eq!(out.transcript[0], history[0]);
    assert_eq!(out.transcript[1]["role"], "user");
    assert_eq!(
        out.transcript[1]["content"][0]["text"],
        r#"{"question":"why?"}"#
    );
    // Old JSON without the field still parses.
    let mut old = serde_json::to_value(AgentInput::from(input())).unwrap();
    old.as_object_mut().unwrap().remove("follow_up");
    assert_eq!(
        serde_json::from_value::<AgentInput>(old).unwrap().follow_up,
        None
    );
}

#[test]
fn scripted_loop_ends_halted_when_admission_refuses() {
    let ai = ScriptedAi::default();
    ai.push_scripted_loop(ScriptedLoop::answer(
        vec![
            ScriptStep::call("lookup", json!({})),
            ScriptStep::call("lookup", json!({})),
        ],
        "unreached",
    ));
    let belt = Recorder::new(2);
    let out = block_on(ai.agent_loop(&ctx(), &ROUTE, &belt, limits(), AgentInput::from(input())))
        .unwrap();
    assert_eq!(
        out.stop,
        AgentStop::Halted {
            reason: "no more requests".into()
        }
    );
    assert_eq!((out.turns, out.tool_calls, out.final_value), (2, 2, None));
    assert_eq!(out.transcript.len(), 5);
    // Refusal at the very start sends nothing.
    ai.push_scripted_loop(ScriptedLoop::answer(vec![], "unreached"));
    let out = block_on(ai.agent_loop(
        &ctx(),
        &ROUTE,
        &Recorder::new(0),
        limits(),
        AgentInput::from(input()),
    ))
    .unwrap();
    assert!(matches!(out.stop, AgentStop::Halted { .. }));
    assert_eq!((out.turns, out.provenance), (0, None));
}

#[test]
fn scripted_loop_honours_the_tool_call_limit_and_explicit_stops() {
    let ai = ScriptedAi::default();
    ai.push_scripted_loop(ScriptedLoop {
        steps: vec![
            ScriptStep::call("lookup", json!({})),
            ScriptStep::call("lookup", json!({})),
        ],
        end: ScriptEnd::Text("unreached".into()),
    });
    let belt = Recorder::new(10);
    let mut tight = limits();
    tight.max_tool_calls = 1;
    let out =
        block_on(ai.agent_loop(&ctx(), &ROUTE, &belt, tight, AgentInput::from(input()))).unwrap();
    assert_eq!((out.stop, out.tool_calls), (AgentStop::ToolCallLimit, 1));
    assert_eq!(
        belt.log().iter().filter(|l| l.starts_with("call")).count(),
        1
    );
    ai.push_scripted_loop(ScriptedLoop {
        steps: vec![],
        end: ScriptEnd::Stop(AgentStop::WallClock),
    });
    let out = block_on(ai.agent_loop(&ctx(), &ROUTE, &belt, limits(), AgentInput::from(input())))
        .unwrap();
    assert_eq!((out.stop, out.final_value), (AgentStop::WallClock, None));
}

#[test]
fn scripted_loop_holds_at_a_wait_until_the_gate_opens() {
    let ai = ScriptedAi::default();
    let gate = Gate::new();
    ai.push_scripted_loop(ScriptedLoop::answer(
        vec![
            ScriptStep::call("lookup", json!({})),
            ScriptStep::Wait(gate.clone()),
        ],
        "released",
    ));
    let belt = Recorder::new(10);
    let cx = ctx();
    let agent = AgentInput::from(input());
    let mut run = std::pin::pin!(ai.agent_loop(&cx, &ROUTE, &belt, limits(), agent));
    let mut reached = std::pin::pin!(gate.reached());
    let noop = &mut std::task::Context::from_waker(std::task::Waker::noop());
    assert!(reached.as_mut().poll(noop).is_pending());
    assert!(run.as_mut().poll(noop).is_pending());
    // The held double has made the call and the second admission, but is not answered.
    assert!(reached.as_mut().poll(noop).is_ready());
    assert_eq!(belt.log().len(), 3);
    assert!(run.as_mut().poll(noop).is_pending());
    gate.open();
    let std::task::Poll::Ready(out) = run.as_mut().poll(noop) else {
        panic!("the run must finish once the gate is open");
    };
    assert_eq!(out.unwrap().final_value, Some(json!("released")));
}

#[test]
fn route_status_is_ready_unless_set() {
    let ai = ScriptedAi::default();
    assert_eq!(ai.route_status("tasks.summarize"), RouteStatus::Ready);
    ai.set_route_status("tasks.summarize", RouteStatus::Disabled);
    assert_eq!(ai.route_status("tasks.summarize"), RouteStatus::Disabled);
    assert_eq!(ai.route_status("tasks.other"), RouteStatus::Ready);
    assert_eq!(
        serde_json::to_string(&RouteStatus::NotConfigured).unwrap(),
        "\"not_configured\""
    );
}
