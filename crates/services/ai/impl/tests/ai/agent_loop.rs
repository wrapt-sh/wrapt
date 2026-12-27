#![allow(clippy::unwrap_used)]
use crate::pipeline_support;
use async_trait::async_trait;
use http::HeaderMap;
use pipeline_support::*;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Barrier, Notify};
use wrapt_ai::{OverrideSource, overrides::RouteOverride, testing::ScriptedResponse};
use wrapt_ai_api::{
    AgentInput, AgentStop, AiError, AiService, FollowUp, Halt, Lane, LoopLimits, OnTruncated,
    Output, RouteSpec, RouteStatus, ToolDef, ToolOutcome, Toolbelt,
};
use wrapt_core::{Ctx, principal::DataClass};

struct Belt {
    declared: Vec<DataClass>,
    actual: Vec<DataClass>,
    error: bool,
    barrier: Option<Arc<Barrier>>,
    wait: Option<Arc<Notify>>,
    blocked_index: Option<u64>,
    calls: AtomicUsize,
    name: String,
}
impl Default for Belt {
    fn default() -> Self {
        Self {
            declared: vec![],
            actual: vec![],
            error: false,
            barrier: None,
            wait: None,
            blocked_index: None,
            calls: AtomicUsize::new(0),
            name: "sample_lookup".into(),
        }
    }
}
#[async_trait]
impl Toolbelt for Belt {
    fn tools(&self) -> Vec<ToolDef> {
        vec![ToolDef {
            name: self.name.clone(),
            description: "Look up fictional records".into(),
            input_schema: json!({"type":"object", "properties":{}}),
            data_classes: self.declared.clone(),
        }]
    }
    async fn call(&self, _: &Ctx, _: &str, input: Value) -> ToolOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(b) = &self.barrier {
            b.wait().await;
        }
        if let Some(n) = &self.wait
            && self
                .blocked_index
                .is_none_or(|i| input["index"].as_u64() == Some(i))
        {
            n.notified().await;
        }
        ToolOutcome {
            content: if self.actual.is_empty() {
                input.to_string()
            } else {
                "TOOL_PII_CANARY_71".into()
            },
            is_error: self.error,
            data_classes: self.actual.clone(),
        }
    }
}
fn limits() -> LoopLimits {
    LoopLimits {
        max_turns: 8,
        max_tool_calls: 8,
        wall_clock: Duration::from_secs(20),
    }
}
fn reply(stop: &str, content: Value) -> ScriptedResponse {
    let mut m = wire::message(stop);
    m["content"] = content;
    if stop == "refusal" {
        m["stop_details"] = json!({"category":"policy"});
    }
    ScriptedResponse::json(200, HeaderMap::new(), m)
}
fn tools(n: usize) -> ScriptedResponse {
    reply("tool_use", Value::Array((0..n).map(|i| json!({"type":"tool_use","id":format!("t{i}"),"name":"sample_lookup","input":{"index":i}})).collect()))
}

#[tokio::test]
async fn single_tool_is_strict_echoed_and_recorded_with_run_ref() {
    let db = database().await;
    let p = fake(vec![tools(1), answer("end_turn", "finished")]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let out = ai
        .agent_loop(&cx(), r, &Belt::default(), limits(), input().into())
        .await
        .unwrap();
    assert_eq!(out.stop, AgentStop::Completed);
    assert_eq!(out.final_value, Some(json!("finished")));
    assert_eq!((out.turns, out.tool_calls, out.call_ids.len()), (2, 1, 2));
    assert_eq!(out.usage.input_tokens, 24);
    assert_eq!(out.provenance.unwrap().ai_call_id, out.call_ids[1]);
    let requests = p.requests();
    assert_eq!(requests[0]["tools"][0]["strict"], true);
    assert_eq!(requests[0]["tool_choice"], json!({"type":"auto"}));
    assert!(requests[0]["tools"][0].get("type").is_none());
    assert_eq!(
        requests[1]["messages"][1]["content"][0],
        json!({"type":"tool_use","id":"t0","name":"sample_lookup","input":{"index":0}})
    );
    assert_eq!(
        requests[1]["messages"][2]["content"][0]["tool_use_id"],
        "t0"
    );
    let rows = rows(&db).await;
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["kind"], "agent_turn");
        assert_eq!(row["run_ref"], "L-3/run-2");
    }
    db.close().await.unwrap();
}
#[tokio::test]
async fn parallel_tools_meet_barrier_and_return_one_ordered_message_with_errors() {
    let db = database().await;
    let p = fake(vec![tools(3), answer("end_turn", "finished")]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let belt = Belt {
        error: true,
        barrier: Some(Arc::new(Barrier::new(3))),
        ..Belt::default()
    };
    let out = tokio::time::timeout(
        Duration::from_secs(5),
        ai.agent_loop(&cx(), r, &belt, limits(), input().into()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out.tool_calls, 3);
    let requests = p.requests();
    let messages = requests[1]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    let results = messages[2]["content"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    for (i, result) in results.iter().enumerate() {
        assert_eq!(result["tool_use_id"], format!("t{i}"));
        assert_eq!(result["is_error"], true);
    }
    db.close().await.unwrap();
}
#[tokio::test]
async fn turn_and_tool_limits_stop_without_a_summary_or_overexecuting_tools() {
    for (max_turns, max_tools, n, expected, executed) in [
        (0, 8, 1, AgentStop::TurnLimit, 0),
        (1, 8, 1, AgentStop::TurnLimit, 0),
        (8, 0, 1, AgentStop::ToolCallLimit, 0),
        (8, 2, 2, AgentStop::ToolCallLimit, 2),
        (8, 1, 2, AgentStop::ToolCallLimit, 0),
    ] {
        let db = database().await;
        let p = fake(vec![tools(n)]);
        let (ai, r) = make(&db, p.clone(), g3::ROUTE);
        let belt = Belt::default();
        let out = ai
            .agent_loop(
                &cx(),
                r,
                &belt,
                LoopLimits {
                    max_turns,
                    max_tool_calls: max_tools,
                    ..limits()
                },
                input().into(),
            )
            .await
            .unwrap();
        assert_eq!(out.stop, expected);
        assert_eq!(belt.calls.load(Ordering::SeqCst), executed);
        assert!(p.requests().len() <= 1);
        db.close().await.unwrap();
    }
}
#[tokio::test]
async fn wall_clock_cancels_a_blocked_tool_and_zero_budget_sends_nothing() {
    let db = database().await;
    let p = fake(vec![tools(1)]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let belt = Belt {
        wait: Some(Arc::new(Notify::new())),
        ..Belt::default()
    };
    let zero = ai
        .agent_loop(
            &cx(),
            r,
            &belt,
            LoopLimits {
                wall_clock: Duration::ZERO,
                ..limits()
            },
            input().into(),
        )
        .await
        .unwrap();
    assert_eq!(zero.stop, AgentStop::WallClock);
    assert!(p.requests().is_empty());
    let out = ai
        .agent_loop(
            &cx(),
            r,
            &belt,
            LoopLimits {
                wall_clock: Duration::from_secs(1),
                ..limits()
            },
            input().into(),
        )
        .await
        .unwrap();
    assert_eq!(out.stop, AgentStop::WallClock);
    assert_eq!(p.requests().len(), 1);
    db.close().await.unwrap();
}
#[tokio::test]
async fn refusal_and_both_truncations_mid_loop_are_typed_stops() {
    for (stop, expected) in [
        (
            "refusal",
            AgentStop::Refused {
                category: Some("policy".into()),
            },
        ),
        (
            "max_tokens",
            AgentStop::Truncated {
                context_window: false,
            },
        ),
        (
            "model_context_window_exceeded",
            AgentStop::Truncated {
                context_window: true,
            },
        ),
    ] {
        let db = database().await;
        let p = fake(vec![
            tools(1),
            reply(stop, json!([{"type":"text","text":"discard"}])),
        ]);
        let (ai, r) = make(&db, p.clone(), g3::ROUTE);
        let out = ai
            .agent_loop(&cx(), r, &Belt::default(), limits(), input().into())
            .await
            .unwrap();
        assert_eq!(out.stop, expected);
        assert_eq!(out.final_value, None);
        assert_eq!(p.requests().len(), 2);
        assert_eq!(rows(&db).await.len(), 2);
        db.close().await.unwrap();
    }
}
#[tokio::test]
async fn rate_limit_interrupts_and_resume_preserves_raw_history_and_signatures() {
    let db = database().await;
    let raw = json!([{"type":"thinking","thinking":"","signature":"opaque_signature","future":{"x":1}}, {"type":"tool_use","id":"t0","name":"sample_lookup","input":{}}]);
    let p = fake(vec![
        reply("tool_use", raw.clone()),
        error(429, "7"),
        answer("end_turn", "resumed"),
    ]);
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            lane: Lane::Pipeline,
            ..g3::ROUTE
        },
    );
    let clock = wrapt_testkit::manual_clock();
    let cx = wrapt_testkit::user_ctx(clock.clone());
    let out = ai
        .agent_loop(&cx, r, &Belt::default(), limits(), input().into())
        .await
        .unwrap();
    assert_eq!(
        out.stop,
        AgentStop::Interrupted(AiError::RateLimited {
            retry_after: Duration::from_secs(7)
        })
    );
    assert_eq!(out.call_ids.len(), 2);
    assert_eq!(out.transcript[1]["content"], raw);
    clock.advance(jiff::SignedDuration::from_secs(7));
    let resumed = ai
        .agent_loop(
            &cx,
            r,
            &Belt::default(),
            limits(),
            AgentInput {
                resume: Some(out.transcript.clone()),
                ..input().into()
            },
        )
        .await
        .unwrap();
    assert_eq!(resumed.stop, AgentStop::Completed);
    assert_eq!(resumed.transcript[..out.transcript.len()], out.transcript);
    assert_eq!(p.requests()[1]["messages"], p.requests()[2]["messages"]);
    db.close().await.unwrap();
}
#[tokio::test]
async fn fallback_echo_drops_only_abandoned_blocks_and_executes_only_live_tools() {
    let db = database().await;
    let raw = json!([
        {"type":"thinking","signature":"old"}, {"type":"redacted_thinking","data":"old"},
        {"type":"tool_use","id":"abandoned","name":"sample_lookup","input":{}},
        {"type":"server_tool_use","id":"unpaired"}, {"type":"server_tool_use","id":"paired"},
        {"type":"web_search_tool_result","tool_use_id":"paired","content":[]},
        {"type":"text","text":"retain"}, {"type":"fallback","model":"claude-sonnet-5-5"},
        {"type":"thinking","signature":"new"}, {"type":"tool_use","id":"live","name":"sample_lookup","input":{}}
    ]);
    let p = fake(vec![
        reply("tool_use", raw.clone()),
        answer("end_turn", "ok"),
    ]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let belt = Belt::default();
    let out = ai
        .agent_loop(&cx(), r, &belt, limits(), input().into())
        .await
        .unwrap();
    assert_eq!(out.stop, AgentStop::Completed);
    assert_eq!(out.tool_calls, 1);
    let echoed = p.requests()[1]["messages"][1]["content"].clone();
    assert_eq!(
        echoed,
        json!([raw[4], raw[5], raw[6], raw[7], raw[8], raw[9]])
    );
    db.close().await.unwrap();
}
#[tokio::test]
async fn pause_turn_is_unchanged_and_bounded_to_three_continuations() {
    let db = database().await;
    let raw = json!([{"type":"future","opaque":[1,2,3]}]);
    let p = fake((0..4).map(|_| reply("pause_turn", raw.clone())).collect());
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let out = ai
        .agent_loop(&cx(), r, &Belt::default(), limits(), input().into())
        .await
        .unwrap();
    assert_eq!(out.stop, AgentStop::Interrupted(AiError::InvalidRequest));
    assert_eq!(p.requests().len(), 4);
    assert_eq!(p.requests()[1]["messages"][1]["content"], raw);
    db.close().await.unwrap();
}
#[tokio::test]
async fn class_envelope_blocks_declared_actual_and_underdeclared_resume_classes() {
    let db = database().await;
    let p = fake(vec![]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let declared = Belt {
        declared: vec![DataClass::CrmPii],
        ..Belt::default()
    };
    assert_eq!(
        ai.agent_loop(&cx(), r, &declared, limits(), input().into())
            .await
            .unwrap_err(),
        AiError::ClassNotAllowed {
            class: DataClass::CrmPii
        }
    );
    let mut classified: AgentInput = input().into();
    classified.classes = vec![DataClass::CrmPii];
    assert_eq!(
        ai.agent_loop(&cx(), r, &Belt::default(), limits(), classified)
            .await
            .unwrap_err(),
        AiError::ClassNotAllowed {
            class: DataClass::CrmPii
        }
    );
    assert!(p.requests().is_empty());
    p.push(tools(1));
    let actual = Belt {
        actual: vec![DataClass::CrmPii],
        ..Belt::default()
    };
    let out = ai
        .agent_loop(&cx(), r, &actual, limits(), input().into())
        .await
        .unwrap();
    assert_eq!(
        out.stop,
        AgentStop::ClassNotAllowed {
            class: DataClass::CrmPii
        }
    );
    assert_eq!(out.transcript.len(), 1);
    assert!(
        !serde_json::to_string(&p.requests())
            .unwrap()
            .contains("TOOL_PII_CANARY")
    );
    assert!(
        !serde_json::to_string(&out.transcript)
            .unwrap()
            .contains("TOOL_PII_CANARY")
    );
    let p2 = fake(vec![tools(1)]);
    let (ai2, r2) = make(
        &db,
        p2.clone(),
        RouteSpec {
            allowed_classes: &[DataClass::CrmPii],
            ..g3::ROUTE
        },
    );
    let out = ai2
        .agent_loop(
            &cx(),
            r2,
            &actual,
            LoopLimits {
                max_tool_calls: 1,
                ..limits()
            },
            input().into(),
        )
        .await
        .unwrap();
    assert!(out.classes_seen.contains(&DataClass::CrmPii));
    let saved = serde_json::from_value(serde_json::to_value(&out.transcript).unwrap()).unwrap();
    assert_eq!(
        ai2.agent_loop(
            &cx(),
            r2,
            &actual,
            limits(),
            AgentInput {
                resume: Some(saved),
                ..input().into()
            }
        )
        .await
        .unwrap_err(),
        AiError::ClassNotAllowed {
            class: DataClass::CrmPii
        }
    );
    assert_eq!(p2.requests().len(), 1);
    db.close().await.unwrap();
}
#[tokio::test]
async fn preflight_unknown_disabled_unconfigured_and_invalid_tool_send_nothing() {
    let db = database().await;
    let p = fake(vec![]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let belt = Belt::default();
    assert_eq!(
        wrapt_ai::Ai::disabled()
            .agent_loop(&cx(), r, &belt, limits(), input().into())
            .await
            .unwrap_err(),
        AiError::NotConfigured
    );
    static UNKNOWN: RouteSpec = RouteSpec {
        id: "tasks.unknown",
        ..g3::ROUTE
    };
    assert_eq!(
        ai.agent_loop(&cx(), &UNKNOWN, &belt, limits(), input().into())
            .await
            .unwrap_err(),
        AiError::UnknownRoute
    );
    let invalid = Belt {
        name: "sample.invalid".into(),
        ..Belt::default()
    };
    assert_eq!(
        ai.agent_loop(&cx(), r, &invalid, limits(), input().into())
            .await
            .unwrap_err(),
        AiError::InvalidRequest
    );
    let mut overrides = wrapt_ai::RouteOverrides::default();
    overrides.0.insert(
        r.id.into(),
        RouteOverride {
            disabled: true,
            ..RouteOverride::default()
        },
    );
    let (disabled, r) = configured(
        &db,
        p.clone(),
        g3::ROUTE,
        OverrideSource::Fixed(overrides),
        Arc::new(wrapt_ai::NoopBodySink),
        Arc::new(wrapt_ai::metrics::Metrics::default()),
        wrapt_ai::AiConfig::default(),
    );
    assert_eq!(
        disabled
            .agent_loop(&cx(), r, &belt, limits(), input().into())
            .await
            .unwrap_err(),
        AiError::RouteDisabled
    );
    assert!(p.requests().is_empty());
    db.close().await.unwrap();
}
#[tokio::test]
async fn json_final_value_is_validated() {
    let db = database().await;
    let p = fake(vec![
        answer("end_turn", r#"{"answer":"valid"}"#),
        answer("end_turn", r#"{"answer":"x"}"#),
    ]);
    let (ai, r) = make(
        &db,
        p,
        RouteSpec {
            output: Output::Json(g3::schema),
            ..g3::ROUTE
        },
    );
    let out = ai
        .agent_loop(&cx(), r, &Belt::default(), limits(), input().into())
        .await
        .unwrap();
    assert_eq!(out.final_value, Some(json!({"answer":"valid"})));
    let out = ai
        .agent_loop(&cx(), r, &Belt::default(), limits(), input().into())
        .await
        .unwrap();
    assert!(matches!(
        out.stop,
        AgentStop::Interrupted(AiError::SchemaInvalid { .. })
    ));
    db.close().await.unwrap();
}

#[tokio::test]
async fn resume_needs_no_new_prompt_variables_and_checks_stored_input_classes() {
    let db = database().await;
    let p = fake(vec![
        answer("pause_turn", "paused"),
        answer("end_turn", "done"),
    ]);
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            allowed_classes: &[DataClass::CrmPii],
            ..g3::ROUTE
        },
    );
    let mut start: AgentInput = input().into();
    start.classes = vec![DataClass::CrmPii];
    let saved = ai
        .agent_loop(
            &cx(),
            r,
            &Belt::default(),
            LoopLimits {
                max_turns: 1,
                ..limits()
            },
            start,
        )
        .await
        .unwrap();
    let missing = AgentInput {
        resume: Some(saved.transcript.clone()),
        ..AgentInput::default()
    };
    assert_eq!(
        ai.agent_loop(&cx(), r, &Belt::default(), limits(), missing)
            .await
            .unwrap_err(),
        AiError::ClassNotAllowed {
            class: DataClass::CrmPii
        }
    );
    let resumed = ai
        .agent_loop(
            &cx(),
            r,
            &Belt::default(),
            limits(),
            AgentInput {
                classes: vec![DataClass::CrmPii],
                resume: Some(saved.transcript.clone()),
                ..AgentInput::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(resumed.stop, AgentStop::Completed);
    assert_eq!(
        &resumed.transcript[..saved.transcript.len()],
        &saved.transcript
    );
    assert_eq!(
        p.requests()[1]["messages"][1]["content"],
        saved.transcript[1]["content"]
    );
    assert!(!p.requests()[1].to_string().contains("_wrapt_ai_classes"));
    db.close().await.unwrap();
}
#[tokio::test]
async fn disallowed_parallel_result_stops_while_another_tool_is_still_blocked() {
    let db = database().await;
    let p = fake(vec![tools(2)]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let belt = Belt {
        actual: vec![DataClass::CrmPii],
        wait: Some(Arc::new(Notify::new())),
        blocked_index: Some(0),
        ..Belt::default()
    };
    let out = tokio::time::timeout(
        Duration::from_secs(5),
        ai.agent_loop(&cx(), r, &belt, limits(), input().into()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        out.stop,
        AgentStop::ClassNotAllowed {
            class: DataClass::CrmPii
        }
    );
    assert_eq!(out.transcript.len(), 1);
    assert_eq!(p.requests().len(), 1);
    db.close().await.unwrap();
}

#[tokio::test]
async fn strict_client_tool_http_shape_uses_real_provider() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let db = database().await;
    let server = MockServer::start().await;
    let mut tool = wire::message("tool_use");
    tool["content"] = json!([{"type":"tool_use","id":"t0","name":"sample_lookup","input":{}}]);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(tool))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let (ai, r) = make(&db, Arc::new(wire::provider(&server.uri())), g3::ROUTE);
    let out = ai
        .agent_loop(
            &cx(),
            r,
            &Belt::default(),
            LoopLimits {
                max_tool_calls: 1,
                ..limits()
            },
            input().into(),
        )
        .await
        .unwrap();
    assert_eq!(out.stop, AgentStop::ToolCallLimit);
    let mut requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let request = requests.pop().unwrap();
    let sent: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(sent["tools"][0]["strict"], true);
    assert_eq!(sent["tool_choice"], json!({"type":"auto"}));
    assert_eq!(request.headers.get("user-agent").unwrap(), "wrapt-ai");
    db.close().await.unwrap();
}

#[tokio::test]
async fn persistence_interruption_does_not_save_an_unpaired_tool_turn_for_resume() {
    let db = database().await;
    sqlx::query("ALTER TABLE ai.call ADD CONSTRAINT fail_finish CHECK (outcome <> 'succeeded')")
        .execute(db.admin())
        .await
        .unwrap();
    let p = fake(vec![tools(1), answer("end_turn", "resumed")]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let out = ai
        .agent_loop(&cx(), r, &Belt::default(), limits(), input().into())
        .await
        .unwrap();
    assert_eq!(out.stop, AgentStop::Interrupted(AiError::Unavailable));
    assert_eq!(out.transcript.len(), 1);
    sqlx::query("ALTER TABLE ai.call DROP CONSTRAINT fail_finish")
        .execute(db.admin())
        .await
        .unwrap();
    let resumed = ai
        .agent_loop(
            &cx(),
            r,
            &Belt::default(),
            limits(),
            AgentInput {
                resume: Some(out.transcript),
                ..AgentInput::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(resumed.stop, AgentStop::Completed);
    assert_eq!(p.requests()[0]["messages"], p.requests()[1]["messages"]);
    db.close().await.unwrap();
}

#[rstest::rstest]
#[case("end_turn")]
#[case("stop_sequence")]
#[case("refusal")]
#[case("max_tokens")]
#[case("model_context_window_exceeded")]
#[case("pause_turn")]
#[case("future_stop")]
#[tokio::test]
async fn persistence_interruption_replays_pre_request_history(#[case] stop: &str) {
    let db = database().await;
    sqlx::query("ALTER TABLE ai.call ADD CONSTRAINT fail_finish CHECK (finished_at IS NULL)")
        .execute(db.admin())
        .await
        .unwrap();
    let p = fake(vec![
        answer(stop, "unrecorded turn"),
        answer("end_turn", "resumed"),
    ]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let out = ai
        .agent_loop(&cx(), r, &Belt::default(), limits(), input().into())
        .await
        .unwrap();
    assert_eq!(out.stop, AgentStop::Interrupted(AiError::Unavailable));
    assert_eq!(out.transcript.last().unwrap()["role"], "user");
    assert_eq!(out.transcript.len(), 1);
    sqlx::query("ALTER TABLE ai.call DROP CONSTRAINT fail_finish")
        .execute(db.admin())
        .await
        .unwrap();
    let resumed = ai
        .agent_loop(
            &cx(),
            r,
            &Belt::default(),
            limits(),
            AgentInput {
                resume: Some(out.transcript),
                ..AgentInput::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(resumed.stop, AgentStop::Completed);
    let requests = p.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1]["messages"].as_array().unwrap().last().unwrap()["role"],
        "user"
    );
    assert_eq!(requests[0]["messages"], requests[1]["messages"]);
    db.close().await.unwrap();
}

/// A belt that admits `allow` provider requests, then refuses; it records the classes it saw.
struct Admit {
    inner: Belt,
    allow: usize,
    seen: std::sync::Mutex<Vec<Vec<DataClass>>>,
}
impl Admit {
    fn new(inner: Belt, allow: usize) -> Self {
        Self {
            inner,
            allow,
            seen: std::sync::Mutex::default(),
        }
    }
    fn seen(&self) -> Vec<Vec<DataClass>> {
        self.seen.lock().unwrap().clone()
    }
}
#[async_trait]
impl Toolbelt for Admit {
    fn tools(&self) -> Vec<ToolDef> {
        self.inner.tools()
    }
    async fn call(&self, cx: &Ctx, name: &str, input: Value) -> ToolOutcome {
        self.inner.call(cx, name, input).await
    }
    async fn admit(&self, seen: &[DataClass]) -> Result<(), Halt> {
        let mut log = self.seen.lock().unwrap();
        log.push(seen.to_vec());
        if log.len() > self.allow {
            return Err(Halt {
                reason: "budget spent".into(),
            });
        }
        Ok(())
    }
}

fn follow_up(question: &str) -> FollowUp {
    FollowUp {
        variables: json!({"question": question}).as_object().unwrap().clone(),
    }
}

#[tokio::test]
async fn follow_up_is_rendered_and_appended_to_the_stored_history() {
    let db = database().await;
    let p = fake(vec![
        answer("end_turn", "first"),
        answer("end_turn", "second"),
    ]);
    let (ai, r) = make_with_prompts(&db, p.clone(), g3::FOLLOW_ROUTE, g3::FOLLOW_PROMPTS);
    let first = ai
        .agent_loop(&cx(), r, &Belt::default(), limits(), input().into())
        .await
        .unwrap();
    assert_eq!(first.stop, AgentStop::Completed);
    let resumed = ai
        .agent_loop(
            &cx(),
            r,
            &Belt::default(),
            limits(),
            AgentInput {
                resume: Some(first.transcript.clone()),
                follow_up: Some(follow_up("why?")),
                ..input().into()
            },
        )
        .await
        .unwrap();
    assert_eq!(resumed.stop, AgentStop::Completed);
    let message =
        json!({"role":"user","content":[{"type":"text","text":"Follow-up question: why?"}]});
    let sent = p.requests()[1]["messages"].as_array().unwrap().clone();
    let mut expected = first.transcript.clone();
    expected.push(message.clone());
    assert_eq!(sent, expected);
    assert_eq!(resumed.transcript[..expected.len()], expected);
    assert_eq!(resumed.transcript[expected.len() - 1], message);
    db.close().await.unwrap();
}
#[tokio::test]
async fn follow_up_without_resume_or_block_or_variables_is_invalid_before_any_request() {
    let db = database().await;
    let p = fake(vec![]);
    let (ai, r) = make_with_prompts(&db, p.clone(), g3::FOLLOW_ROUTE, g3::FOLLOW_PROMPTS);
    let history = vec![
        json!({"role":"user","content":[{"type":"text","text":"hi"}]}),
        json!({"role":"assistant","content":[{"type":"text","text":"hello"}]}),
    ];
    for bad in [
        AgentInput {
            follow_up: Some(follow_up("why?")),
            ..input().into()
        },
        AgentInput {
            resume: Some(history.clone()),
            follow_up: Some(FollowUp::default()),
            ..input().into()
        },
    ] {
        assert_eq!(
            ai.agent_loop(&cx(), r, &Belt::default(), limits(), bad)
                .await
                .unwrap_err(),
            AiError::InvalidRequest
        );
    }
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let err = ai
        .agent_loop(
            &cx(),
            r,
            &Belt::default(),
            limits(),
            AgentInput {
                resume: Some(history),
                follow_up: Some(follow_up("why?")),
                ..input().into()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err, AiError::InvalidRequest);
    assert!(p.requests().is_empty());
    db.close().await.unwrap();
}
#[tokio::test]
async fn admission_refusal_ends_the_run_before_the_next_request() {
    let db = database().await;
    let p = fake(vec![tools(1), answer("end_turn", "never sent")]);
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            allowed_classes: &[DataClass::CrmPii],
            ..g3::ROUTE
        },
    );
    let belt = Admit::new(
        Belt {
            actual: vec![DataClass::CrmPii],
            ..Belt::default()
        },
        1,
    );
    let out = ai
        .agent_loop(&cx(), r, &belt, limits(), input().into())
        .await
        .unwrap();
    assert_eq!(
        out.stop,
        AgentStop::Halted {
            reason: "budget spent".into()
        }
    );
    assert_eq!(p.requests().len(), 1);
    assert_eq!(belt.seen(), vec![vec![], vec![DataClass::CrmPii]]);
    assert_eq!(out.classes_seen, vec![DataClass::CrmPii]);
    assert_eq!((out.turns, out.tool_calls, out.transcript.len()), (1, 1, 3));
    assert_eq!(out.final_value, None);
    // A refusal before the first request sends nothing at all.
    let refused = Admit::new(Belt::default(), 0);
    let out = ai
        .agent_loop(&cx(), r, &refused, limits(), input().into())
        .await
        .unwrap();
    assert!(matches!(out.stop, AgentStop::Halted { .. }));
    assert_eq!((out.turns, p.requests().len()), (0, 1));
    assert!(out.provenance.is_none());
    db.close().await.unwrap();
}
#[tokio::test]
async fn truncation_is_retried_once_with_more_tokens_and_the_route_limit_returns() {
    let db = database().await;
    let partial = || reply("max_tokens", json!([{"type":"text","text":"cut of"}]));
    let p = fake(vec![partial(), tools(1), answer("end_turn", "done")]);
    let route = RouteSpec {
        on_truncated: OnTruncated::RetryOnce { max_tokens: 16_000 },
        ..g3::ROUTE
    };
    let (ai, r) = make(&db, p.clone(), route);
    let out = ai
        .agent_loop(&cx(), r, &Belt::default(), limits(), input().into())
        .await
        .unwrap();
    assert_eq!(out.stop, AgentStop::Completed);
    let requests = p.requests();
    assert_eq!(requests.len(), 3);
    let tokens: Vec<_> = requests.iter().map(|r| r["max_tokens"].clone()).collect();
    assert_eq!(tokens, [json!(4_000), json!(16_000), json!(4_000)]);
    assert_eq!(requests[0]["messages"], requests[1]["messages"]);
    assert!(
        !serde_json::to_string(&out.transcript)
            .unwrap()
            .contains("cut of")
    );
    assert_eq!((out.turns, out.call_ids.len()), (3, 3));
    let kinds: Vec<_> = rows(&db).await.iter().map(|r| r["kind"].clone()).collect();
    assert_eq!(kinds, ["agent_turn", "truncation_retry", "agent_turn"]);
    db.close().await.unwrap();

    let db = database().await;
    let p = fake(vec![partial(), partial()]);
    let (ai, r) = make(&db, p.clone(), route);
    let out = ai
        .agent_loop(&cx(), r, &Belt::default(), limits(), input().into())
        .await
        .unwrap();
    assert_eq!(
        out.stop,
        AgentStop::Truncated {
            context_window: false
        }
    );
    assert_eq!(p.requests().len(), 2);
    db.close().await.unwrap();

    // The retry is a provider request, so it is admitted first.
    let db = database().await;
    let p = fake(vec![partial(), answer("end_turn", "never sent")]);
    let (ai, r) = make(&db, p.clone(), route);
    let belt = Admit::new(Belt::default(), 1);
    let out = ai
        .agent_loop(&cx(), r, &belt, limits(), input().into())
        .await
        .unwrap();
    assert!(matches!(out.stop, AgentStop::Halted { .. }));
    assert_eq!(p.requests().len(), 1);
    db.close().await.unwrap();
}
#[tokio::test]
async fn route_status_answers_from_configuration_and_overrides() {
    let db = database().await;
    assert_eq!(
        wrapt_ai::Ai::disabled().route_status(g3::ROUTE.id),
        RouteStatus::NotConfigured
    );
    let (ai, r) = make(&db, fake(vec![]), g3::ROUTE);
    assert_eq!(ai.route_status(r.id), RouteStatus::Ready);
    assert_eq!(ai.route_status("tasks.other"), RouteStatus::NotConfigured);
    let overrides = wrapt_ai::overrides::RouteOverrides(
        [(
            r.id.to_owned(),
            RouteOverride {
                disabled: true,
                ..RouteOverride::default()
            },
        )]
        .into(),
    );
    let (ai, r) = configured(
        &db,
        fake(vec![]),
        g3::ROUTE,
        OverrideSource::Fixed(overrides),
        Arc::new(wrapt_ai::body::NoopBodySink),
        Arc::new(wrapt_ai::metrics::Metrics::default()),
        wrapt_ai::AiConfig::default(),
    );
    assert_eq!(ai.route_status(r.id), RouteStatus::Disabled);
    db.close().await.unwrap();
}

/// A retry after a transient failure is a provider request too. It is admitted
/// after the backoff, so a refusal while the run waits sends nothing more.
#[tokio::test]
async fn a_retry_after_a_transient_failure_is_admitted_before_it_is_sent() {
    let db = database().await;
    let p = fake(vec![error(529, "0"), answer("end_turn", "never sent")]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let belt = Admit::new(Belt::default(), 1);
    let out = ai
        .agent_loop(&cx(), r, &belt, limits(), input().into())
        .await
        .unwrap();
    assert_eq!(
        out.stop,
        AgentStop::Halted {
            reason: "budget spent".into()
        }
    );
    assert_eq!(p.requests().len(), 1, "the retry is not sent");
    assert_eq!(belt.seen().len(), 2, "admitted before each attempt");
    assert_eq!(out.final_value, None);
    db.close().await.unwrap();
}

/// The truncation retry is a provider request, so it needs a turn of the
/// budget; on the last permitted turn the run ends truncated instead.
#[tokio::test]
async fn a_truncation_on_the_last_permitted_turn_is_not_retried() {
    let db = database().await;
    let partial = reply("max_tokens", json!([{"type":"text","text":"cut of"}]));
    let p = fake(vec![partial, answer("end_turn", "never sent")]);
    let route = RouteSpec {
        on_truncated: OnTruncated::RetryOnce { max_tokens: 16_000 },
        ..g3::ROUTE
    };
    let (ai, r) = make(&db, p.clone(), route);
    let out = ai
        .agent_loop(
            &cx(),
            r,
            &Belt::default(),
            LoopLimits {
                max_turns: 1,
                ..limits()
            },
            input().into(),
        )
        .await
        .unwrap();
    assert_eq!(
        out.stop,
        AgentStop::Truncated {
            context_window: false
        }
    );
    assert_eq!((p.requests().len(), out.turns), (1, 1));
    db.close().await.unwrap();
}
