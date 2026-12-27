//! The `agent` class (AG7 D9, D15): the toolbelt, the outcome mapping, limits, retries, the
//! no-resume rule and the per-call grant check.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_ai_api::{AgentStop, AiError};
use wrapt_core::ErrorCode;
use wrapt_core::id::GrantId;
use wrapt_core::principal::DataClass;
use wrapt_loops_api::{LimitsDecl, LoopClass, LoopDefinition};
use wrapt_mcp_api::{Outcome, ToolError, ToolOutput};

use super::support::Fx;
use super::support::agent::{Act, outcome};
use super::support::runs::{
    col, counters, number, outputs, published, run_and_drain, run_test, status,
};

fn agent_def(writes: &[&str]) -> LoopDefinition {
    LoopDefinition {
        class: Some(LoopClass::Agent),
        instructions: "Look at the open tasks and report what you find.".to_owned(),
        writes: writes.iter().map(|w| (*w).to_owned()).collect(),
        ..LoopDefinition::default()
    }
}

fn call(tool: &'static str, args: Value) -> Act {
    Act::Call(tool, args)
}

/// The run log of run `n` as (kind, payload), oldest first.
async fn events(f: &Fx, key: &str, n: i64) -> Vec<(String, Value)> {
    sqlx::query(
        "SELECT e.kind, e.payload FROM loops.run_event e
         JOIN loops.run r ON r.id = e.run_id JOIN loops.loop l ON l.id = r.loop_id
         WHERE l.number = $1 AND r.number = $2 ORDER BY e.seq",
    )
    .bind(number(key))
    .bind(n)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get("kind"), r.get("payload")))
    .collect()
}

fn kinds(events: &[(String, Value)], kind: &str) -> Vec<Value> {
    events
        .iter()
        .filter(|(k, _)| k == kind)
        .map(|(_, p)| p.clone())
        .collect()
}

#[tokio::test]
async fn a_completed_loop_records_its_calls_as_events_and_an_output_and_the_report() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&["tasks.create"])).await;
    f.ai.push(
        vec![
            call("tasks_search", json!({"query": "open"})),
            call("tasks_create", json!({"title": "Fictional follow-up"})),
            call(
                "loops_report_run",
                json!({"summary": "Found 0 open tasks; made 1."}),
            ),
        ],
        Ok(outcome(AgentStop::Completed, "All done.")),
    );
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    // The agent's own summary wins over the final text.
    assert_eq!(
        col(&f, &key, n, "summary").await,
        "Found 0 open tasks; made 1."
    );
    // Every dispatch was made as the run's agent.
    let dispatched = f.tools.dispatched.lock().unwrap().clone();
    assert_eq!(dispatched.len(), 3);
    assert!(dispatched.iter().all(|(_, _, actor)| actor == "Agent"));
    // The write is an output under its effect identity.
    let rows = outputs(&f, &key, n).await;
    let write = rows
        .iter()
        .find(|o| o.tool.as_deref() == Some("tasks.create"))
        .unwrap();
    assert_eq!(
        (write.kind.as_str(), write.state.as_str()),
        ("entity_create", "applied")
    );
    assert_eq!(write.target_ref.as_deref(), Some("T-501"));
    let log = events(&f, &key, n).await;
    let calls = kinds(&log, "tool.call");
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1]["tool"], "tasks.create");
    assert_eq!(calls[1]["effect"].as_str().unwrap().len(), 64);
    assert_eq!(kinds(&log, "tool.result").len(), 3);
    // The call is recorded before its result.
    let call_at = log.iter().position(|(k, _)| k == "tool.call").unwrap();
    let result_at = log.iter().position(|(k, _)| k == "tool.result").unwrap();
    assert!(call_at < result_at);
    assert_eq!(kinds(&log, "message.agent")[0]["text"], "All done.");
    // Counters, turns and token use are stored.
    let (writes, _, _, tool_calls) = counters(&f, &key, n).await;
    assert_eq!((writes, tool_calls), (1, 3));
    assert_eq!(col(&f, &key, n, "turns").await, 1);
    assert_eq!(col(&f, &key, n, "usage").await["input_tokens"], 100);
    assert_eq!(col(&f, &key, n, "usage").await["cache_read_tokens"], 5);
}

#[tokio::test]
async fn the_final_text_becomes_the_report_when_the_agent_did_not_report() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&[])).await;
    f.ai.push(vec![], Ok(outcome(AgentStop::Completed, &"x".repeat(900))));
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    assert_eq!(
        col(&f, &key, n, "summary").await.as_str().unwrap().len(),
        500
    );
    let rows = outputs(&f, &key, n).await;
    assert_eq!(rows.iter().filter(|o| o.kind == "run_report").count(), 1);
}

#[tokio::test]
async fn the_loop_gets_the_instructions_the_route_and_what_is_left_of_its_limits() {
    let f = Fx::new().await;
    let def = LoopDefinition {
        effort: Some("high".to_owned()),
        limits: LimitsDecl {
            iterations: Some(12),
            tool_calls: Some(30),
            ..LimitsDecl::default()
        },
        ..agent_def(&[])
    };
    let key = published(&f, def).await;
    f.ai.push(vec![], Ok(outcome(AgentStop::Completed, "ok")));
    let n = run_and_drain(&f, &key).await;
    let calls = f.ai.inner.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].route_id, Some("loops.agent_run.high"));
    let wrapt_ai_api::testing::RecordedInput::Agent {
        input,
        limits,
        tools,
    } = &calls[0].input
    else {
        panic!("an agent call");
    };
    assert_eq!((limits.max_turns, limits.max_tool_calls), (12, 30));
    assert!(
        limits.wall_clock <= Duration::from_secs(1_800)
            && limits.wall_clock > Duration::from_secs(1_790),
        "{:?}",
        limits.wall_clock
    );
    assert_eq!(
        input.variables["instructions"],
        "Look at the open tasks and report what you find."
    );
    assert_eq!(input.variables["loop_key"], key.as_str());
    assert_eq!(input.variables["run_ref"], format!("{key}/run-{n}"));
    assert_eq!(input.variables["trigger_kind"], "manual");
    assert_eq!(input.variables["last_successful_run_at"], "never");
    assert_eq!(
        input.run_ref.as_deref(),
        Some(format!("{key}/run-{n}").as_str())
    );
    assert!(input.resume.is_none());
    // The list: core, the read toolset of every company module (the fake gateway has two), the
    // report tool, nothing else.
    let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "wrapt_whoami",
            "tasks_search",
            "notes_search",
            "loops_report_run"
        ]
    );
}

#[tokio::test]
async fn an_undeclared_write_tool_in_an_allowed_toolset_is_neither_listed_nor_callable() {
    let f = Fx::new().await;
    // `tasks.create` is declared; `tasks.update` is in the same write toolset and is not.
    let key = published(&f, agent_def(&["tasks.create"])).await;
    f.ai.push(
        vec![
            call("tasks_update", json!({"key": "T-1", "title": "Changed"})),
            call("internet_fetch", json!({"url": "https://news.example/"})),
            call("tasks_create", json!({"title": "Declared"})),
        ],
        Ok(outcome(AgentStop::Completed, "ok")),
    );
    let n = run_and_drain(&f, &key).await;
    let calls = f.ai.inner.calls();
    let wrapt_ai_api::testing::RecordedInput::Agent { tools, .. } = &calls[0].input else {
        panic!("an agent call");
    };
    let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
    assert!(names.contains(&"tasks_create"), "{names:?}");
    // Every company module's read tools are listed now (D9).
    assert!(names.contains(&"notes_search"), "{names:?}");
    for hidden in ["tasks_update", "internet_fetch"] {
        assert!(!names.contains(&hidden), "{hidden} is listed: {names:?}");
    }
    let answers = f.ai.answers.lock().unwrap().clone();
    assert!(answers[0].1 && answers[1].1, "{answers:?}");
    assert!(!answers[2].1);
    // Nothing was dispatched for the refused names, and they were not charged.
    assert_eq!(f.tools.count("tasks_update"), 0);
    assert_eq!(f.tools.count("internet_fetch"), 0);
    assert_eq!(f.tools.count("tasks_create"), 1);
    assert_eq!(counters(&f, &key, n).await.3, 1);
}

#[tokio::test]
async fn a_proxied_tool_the_invoker_lists_is_filtered_by_the_frozen_list_like_any_tool() {
    let f = Fx::new().await;
    f.tools
        .offer_plugin_tool("acme-sync.run", wrapt_mcp_api::Access::Read);
    // The loop does not declare it and its frozen list holds no plugin toolset entry.
    let key = published(&f, agent_def(&["tasks.create"])).await;
    f.ai.push(
        vec![call("acme-sync_run", json!({"q": "x"}))],
        Ok(outcome(AgentStop::Completed, "ok")),
    );
    run_and_drain(&f, &key).await;
    let calls = f.ai.inner.calls();
    let wrapt_ai_api::testing::RecordedInput::Agent { tools, .. } = &calls[0].input else {
        panic!("an agent call");
    };
    let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
    assert!(names.contains(&"tasks_search"), "{names:?}");
    assert!(!names.contains(&"acme-sync_run"), "{names:?}");
    assert_eq!(f.tools.count("acme-sync_run"), 0);
}

#[tokio::test]
async fn a_test_run_records_a_write_and_dispatches_nothing() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&["tasks.create"])).await;
    f.ai.push(
        vec![
            call("tasks_search", json!({"query": "open"})),
            call("tasks_create", json!({"title": "Would be created"})),
            call("loops_report_run", json!({"summary": "A test summary."})),
        ],
        Ok(outcome(AgentStop::Completed, "done")),
    );
    let run = run_test(&f, &key).await;
    f.drain().await;
    let n = run.number;
    assert_eq!(status(&f, &key, n).await, "test");
    // The read ran; the write and the report did not go to the gateway.
    assert_eq!(f.tools.count("tasks_search"), 1);
    assert_eq!(f.tools.count("tasks_create"), 0);
    assert_eq!(f.tools.count("loops_report_run"), 0);
    let answers = f.ai.answers.lock().unwrap().clone();
    assert!(
        answers[1].0.contains("test run, not applied"),
        "{answers:?}"
    );
    let rows = outputs(&f, &key, n).await;
    let write = rows
        .iter()
        .find(|o| o.tool.as_deref() == Some("tasks.create"))
        .unwrap();
    assert_eq!(write.state, "test");
    assert_eq!(
        write.preview.as_ref().unwrap()["args"]["title"],
        "Would be created"
    );
    // The report is recorded as a test output and sets the summary.
    assert_eq!(col(&f, &key, n, "summary").await, "A test summary.");
    assert!(
        rows.iter()
            .any(|o| o.kind == "run_report" && o.state == "test")
    );
}

#[tokio::test]
async fn the_same_write_twice_is_dispatched_once_and_answers_with_the_recorded_result() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&["tasks.create"])).await;
    let args = json!({"title": "Once", "priority": 2});
    f.ai.push(
        vec![
            call("tasks_create", args.clone()),
            // Same arguments, members in another order.
            call("tasks_create", json!({"priority": 2, "title": "Once"})),
            call("tasks_create", json!({"title": "Another"})),
        ],
        Ok(outcome(AgentStop::Completed, "ok")),
    );
    let n = run_and_drain(&f, &key).await;
    assert_eq!(f.tools.count("tasks_create"), 2);
    let answers = f.ai.answers.lock().unwrap().clone();
    assert!(answers[1].0.contains("Already done"), "{answers:?}");
    assert_eq!(
        outputs(&f, &key, n)
            .await
            .iter()
            .filter(|o| o.tool.as_deref() == Some("tasks.create"))
            .count(),
        2
    );
    // The identity is the run's, the tool's and the canonical arguments'.
    let log = events(&f, &key, n).await;
    let calls = kinds(&log, "tool.call");
    assert_eq!(calls[0]["effect"], calls[1]["effect"]);
    assert_ne!(calls[0]["effect"], calls[2]["effect"]);
    assert_eq!(calls[1]["replayed"], true);
}

#[tokio::test]
async fn a_proposed_write_is_pending_with_its_proposal() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&["tasks.create"])).await;
    f.tools.answer(
        "tasks_create",
        Ok(ToolOutput::with_outcome(
            json!({"proposal": {"key": "PC-9", "state": "pending"}}),
            Outcome::Proposed,
        )),
    );
    f.ai.push(
        vec![call("tasks_create", json!({"title": "Needs a look"}))],
        Ok(outcome(AgentStop::Completed, "ok")),
    );
    let n = run_and_drain(&f, &key).await;
    let rows = outputs(&f, &key, n).await;
    let write = rows
        .iter()
        .find(|o| o.tool.as_deref() == Some("tasks.create"))
        .unwrap();
    assert_eq!(write.state, "pending");
    assert_eq!(write.proposal_ref.as_deref(), Some("PC-9"));
    assert_eq!(status(&f, &key, n).await, "needs_review");
}

#[tokio::test]
async fn a_refused_tool_call_is_recorded_failed_and_the_model_sees_the_error() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&["tasks.create"])).await;
    f.tools.answer(
        "tasks_create",
        Err(ToolError::new(ErrorCode::Forbidden, "not allowed")),
    );
    f.ai.push(
        vec![call("tasks_create", json!({"title": "Refused"}))],
        Ok(outcome(AgentStop::Completed, "ok")),
    );
    let n = run_and_drain(&f, &key).await;
    let answers = f.ai.answers.lock().unwrap().clone();
    assert!(
        answers[0].1 && answers[0].0.contains("not allowed"),
        "{answers:?}"
    );
    let rows = outputs(&f, &key, n).await;
    let write = rows
        .iter()
        .find(|o| o.tool.as_deref() == Some("tasks.create"))
        .unwrap();
    assert_eq!(write.state, "failed");
}

#[tokio::test]
async fn a_classed_tool_result_widens_the_runs_content_classes() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&[])).await;
    f.tools.classify("tasks_search", &[DataClass::Revenue]);
    f.ai.push(
        vec![call("tasks_search", json!({"query": "arr"}))],
        Ok(outcome(AgentStop::Completed, "ok")),
    );
    let n = run_and_drain(&f, &key).await;
    let classes = col(&f, &key, n, "content_classes").await;
    assert!(
        classes.as_array().unwrap().iter().any(|c| c == "revenue"),
        "{classes}"
    );
}

// ----- how the loop ended ----------------------------------------------------------------------

async fn failed_with(f: &Fx, key: &str, n: i64, status_: &str, class: &str) -> String {
    assert_eq!(status(f, key, n).await, status_);
    assert_eq!(col(f, key, n, "error_class").await, class);
    col(f, key, n, "error_message")
        .await
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn a_refusal_fails_the_run_with_its_category() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&[])).await;
    f.ai.push(
        vec![],
        Ok(outcome(
            AgentStop::Refused {
                category: Some("policy".to_owned()),
            },
            "",
        )),
    );
    let n = run_and_drain(&f, &key).await;
    let message = failed_with(&f, &key, n, "failed", "refusal").await;
    assert!(message.contains("policy"), "{message}");
}

#[tokio::test]
async fn the_turn_limit_and_the_tool_call_limit_end_the_run_limit_exceeded() {
    for stop in [AgentStop::TurnLimit, AgentStop::ToolCallLimit] {
        let f = Fx::new().await;
        let key = published(&f, agent_def(&[])).await;
        f.ai.push(vec![], Ok(outcome(stop, "")));
        let n = run_and_drain(&f, &key).await;
        failed_with(&f, &key, n, "failed", "limit_exceeded").await;
    }
}

#[tokio::test]
async fn the_wall_clock_ends_the_run_timed_out() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&[])).await;
    f.ai.push(vec![], Ok(outcome(AgentStop::WallClock, "")));
    let n = run_and_drain(&f, &key).await;
    failed_with(&f, &key, n, "timed_out", "timeout").await;
}

#[tokio::test]
async fn truncation_a_class_violation_and_a_missing_key_end_the_run_executor_error() {
    let cases: Vec<(Result<_, AiError>, &str)> = vec![
        (
            Ok(outcome(
                AgentStop::Truncated {
                    context_window: false,
                },
                "",
            )),
            "cut off",
        ),
        (
            Ok(outcome(
                AgentStop::ClassNotAllowed {
                    class: DataClass::CrmPii,
                },
                "",
            )),
            "crm.pii",
        ),
        (Err(AiError::NotConfigured), "not configured"),
        (Err(AiError::RouteDisabled), "disabled"),
    ];
    for (result, needle) in cases {
        let f = Fx::new().await;
        let key = published(&f, agent_def(&[])).await;
        f.ai.push(vec![], result);
        let n = run_and_drain(&f, &key).await;
        let message = failed_with(&f, &key, n, "failed", "executor_error").await;
        assert!(message.contains(needle), "{message}");
    }
}

#[tokio::test]
async fn a_rate_limit_without_a_write_is_retried_and_the_second_loop_completes() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&["tasks.create"])).await;
    f.ai.push(
        vec![call("tasks_search", json!({"query": "open"}))],
        Ok(outcome(
            AgentStop::Interrupted(AiError::RateLimited {
                retry_after: Duration::from_secs(120),
            }),
            "",
        )),
    );
    f.ai.push(
        vec![call("tasks_search", json!({"query": "open"}))],
        Ok(outcome(AgentStop::Completed, "Second time.")),
    );
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    assert_eq!(f.ai.loop_calls(), 2);
    let log = events(&f, &key, n).await;
    assert_eq!(kinds(&log, "retry").len(), 1);
    // The counter is cumulative across the two attempts.
    assert_eq!(counters(&f, &key, n).await.3, 2);
    // Tokens add up.
    assert_eq!(col(&f, &key, n, "usage").await["input_tokens"], 200);
    assert_eq!(col(&f, &key, n, "turns").await, 2);
}

#[tokio::test]
async fn a_rate_limit_after_a_write_is_not_retried() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&["tasks.create"])).await;
    f.ai.push(
        vec![call("tasks_create", json!({"title": "Written"}))],
        Ok(outcome(
            AgentStop::Interrupted(AiError::RateLimited {
                retry_after: Duration::from_secs(120),
            }),
            "",
        )),
    );
    let n = run_and_drain(&f, &key).await;
    failed_with(&f, &key, n, "failed", "executor_error").await;
    assert_eq!(f.ai.loop_calls(), 1);
    assert_eq!(f.tools.count("tasks_create"), 1);
}

#[tokio::test]
async fn a_pre_flight_rate_limit_is_retried_like_an_interruption() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&[])).await;
    f.ai.push(
        vec![],
        Err(AiError::RateLimited {
            retry_after: Duration::from_secs(60),
        }),
    );
    f.ai.push(vec![], Ok(outcome(AgentStop::Completed, "ok")));
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    assert_eq!(f.ai.loop_calls(), 2);
}

// ----- limits across attempts --------------------------------------------------------------------

#[tokio::test]
async fn the_tool_call_limit_is_cumulative_across_attempts() {
    let f = Fx::new().await;
    let def = LoopDefinition {
        limits: LimitsDecl {
            tool_calls: Some(3),
            ..LimitsDecl::default()
        },
        ..agent_def(&[])
    };
    let key = published(&f, def).await;
    let search = || call("tasks_search", json!({"query": "open"}));
    let limited = || Ok(outcome(AgentStop::Interrupted(AiError::Unavailable), ""));
    // Two calls, then the provider fails: the retry has one call left.
    f.ai.push(vec![search(), search()], limited());
    // The retry's loop tries to make two calls; the second is over the limit.
    f.ai.push(
        vec![search(), call("tasks_search", json!({"query": "more"}))],
        Ok(outcome(AgentStop::Completed, "never reached")),
    );
    let n = run_and_drain(&f, &key).await;
    let calls = f.ai.inner.calls();
    let limits_of = |i: usize| match &calls[i].input {
        wrapt_ai_api::testing::RecordedInput::Agent { limits, .. } => *limits,
        _ => panic!("an agent call"),
    };
    assert_eq!(limits_of(0).max_tool_calls, 3);
    assert_eq!(limits_of(1).max_tool_calls, 1);
    failed_with(&f, &key, n, "failed", "limit_exceeded").await;
    assert_eq!(counters(&f, &key, n).await.3, 3);
}

#[tokio::test]
async fn the_turn_limit_is_cumulative_across_attempts() {
    let f = Fx::new().await;
    let def = LoopDefinition {
        limits: LimitsDecl {
            iterations: Some(3),
            ..LimitsDecl::default()
        },
        ..agent_def(&[])
    };
    let key = published(&f, def).await;
    // Two of the three turns are used, then the provider fails before any write.
    let mut first = outcome(AgentStop::Interrupted(AiError::Unavailable), "");
    first.turns = 2;
    f.ai.push(vec![], Ok(first));
    f.ai.push(vec![], Ok(outcome(AgentStop::Completed, "done")));
    let n = run_and_drain(&f, &key).await;
    let calls = f.ai.inner.calls();
    let max_turns = |i: usize| match &calls[i].input {
        wrapt_ai_api::testing::RecordedInput::Agent { limits, .. } => limits.max_turns,
        _ => panic!("an agent call"),
    };
    assert_eq!(max_turns(0), 3);
    assert_eq!(max_turns(1), 1, "the retry has what the first attempt left");
    assert_eq!(status(&f, &key, n).await, "succeeded");
    assert_eq!(col(&f, &key, n, "turns").await, 3);
}

#[tokio::test]
async fn a_retry_with_no_turns_left_ends_limit_exceeded_without_calling_the_model() {
    let f = Fx::new().await;
    let def = LoopDefinition {
        limits: LimitsDecl {
            iterations: Some(2),
            ..LimitsDecl::default()
        },
        ..agent_def(&[])
    };
    let key = published(&f, def).await;
    let mut first = outcome(AgentStop::Interrupted(AiError::Unavailable), "");
    first.turns = 2;
    f.ai.push(vec![], Ok(first));
    f.ai.push(vec![], Ok(outcome(AgentStop::Completed, "never reached")));
    let n = run_and_drain(&f, &key).await;
    let message = failed_with(&f, &key, n, "failed", "limit_exceeded").await;
    assert!(message.contains("2 turns"), "{message}");
    assert_eq!(f.ai.loop_calls(), 1, "the model was not called again");
    assert_eq!(col(&f, &key, n, "turns").await, 2);
}

// ----- no resume, grants ---------------------------------------------------------------------------

/// Makes the first update of `turns` fail, so the step's transaction cannot commit after the
/// loop: the job engine retries the step (attempt 2).
async fn fail_the_first_commit(f: &Fx) {
    sqlx::query(
        "CREATE FUNCTION loops.test_fail_turns() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'test: the step cannot commit'; END $$",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER test_fail_turns BEFORE UPDATE OF turns ON loops.run
         FOR EACH ROW EXECUTE FUNCTION loops.test_fail_turns()",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_second_attempt_after_a_committed_effect_ends_executor_error_and_records_it_once() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&["tasks.create"])).await;
    fail_the_first_commit(&f).await;
    f.ai.push(
        vec![call("tasks_create", json!({"title": "Committed once"}))],
        Ok(outcome(AgentStop::Completed, "done")),
    );
    // The model must not be called again; an unscripted call would be an Internal error.
    let n = run_and_drain(&f, &key).await;
    let message = failed_with(&f, &key, n, "failed", "executor_error").await;
    assert!(message.contains("not resumed"), "{message}");
    assert_eq!(f.ai.loop_calls(), 1, "the model was not called again");
    assert_eq!(f.tools.count("tasks_create"), 1);
    let rows = outputs(&f, &key, n).await;
    assert_eq!(
        rows.iter()
            .filter(|o| o.tool.as_deref() == Some("tasks.create"))
            .count(),
        1
    );
    assert_eq!(counters(&f, &key, n).await.3, 1);
}

#[tokio::test]
async fn a_grant_revoked_between_two_tool_calls_stops_the_second_and_ends_the_run() {
    let f = Fx::new().await;
    let key = published(&f, agent_def(&[])).await;
    let identity = f.deps.identity.clone();
    let pool = f.test.admin().clone();
    let clock = f.clock.clone();
    f.ai.push(
        vec![
            call("tasks_search", json!({"query": "first"})),
            Act::Hook(Arc::new(move |run_ref: String| {
                let (identity, pool, clock) = (identity.clone(), pool.clone(), clock.clone());
                Box::pin(async move {
                    let id: Uuid = sqlx::query_scalar(
                        "SELECT r.grant_id FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id
                         WHERE 'L-' || l.number || '/run-' || r.number = $1",
                    )
                    .bind(&run_ref)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                    identity
                        .agent_grants()
                        .revoke(
                            &wrapt_core::Ctx::system("loops.tests", clock),
                            GrantId::from_uuid(id),
                            "revoked in the test",
                        )
                        .await
                        .unwrap();
                })
            })),
            call("tasks_search", json!({"query": "second"})),
        ],
        Ok(outcome(AgentStop::Completed, "never reached")),
    );
    let n = run_and_drain(&f, &key).await;
    assert_eq!(
        f.tools.count("tasks_search"),
        1,
        "the second call was not dispatched"
    );
    failed_with(&f, &key, n, "failed", "permission_revoked").await;
    assert_eq!(f.loop_col(&key, "status").await, "paused");
    assert_eq!(f.loop_col(&key, "paused_cause").await, "permission_revoked");
}
