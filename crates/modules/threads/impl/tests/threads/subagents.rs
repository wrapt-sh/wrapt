//! Subagents (TC7): the `parent` of an event, the `threads.subagent` projection the ingest
//! writes, its domain events, the approval tie, the summary and `GET /events?subagent=`.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::NewEvent;
use wrapt_threads_api::{SUBAGENTS_IN_SUMMARY, SubagentStatus};

use super::stream::{batch, ev, live};
use super::support::http::Api;
use super::support::*;

const EVENTS: &str = "/api/v1/threads/{key}/events";

fn child(kind: &str, data: Value, parent: &str) -> NewEvent {
    let mut e = ev(kind, data);
    e.parent = Some(parent.to_owned());
    e
}

fn start(id: &str, kind: &str, description: &str) -> NewEvent {
    ev(
        "tool.started",
        json!({"call_id": id, "family": "subagent", "name": "Agent",
               "input": {"subagent_type": kind, "description": description, "prompt": "Look around"}}),
    )
}

fn finish(id: &str, status: &str) -> NewEvent {
    ev(
        "tool.completed",
        json!({"call_id": id, "status": status, "family": "subagent", "name": "Agent"}),
    )
}

async fn ingest(fx: &Fx, events: Vec<NewEvent>) {
    sandbox::ingest(&fx.deps, "th-1", &batch(1, events))
        .await
        .unwrap();
}

/// `(tool_use_id, status, started_seq, finished_seq)` of every projection row, by start.
async fn rows(fx: &Fx) -> Vec<(String, String, i64, Option<i64>)> {
    sqlx::query_as(
        "SELECT tool_use_id, status, started_seq, finished_seq FROM threads.subagent
         ORDER BY started_seq",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn outbox(fx: &Fx) -> Vec<(String, Value)> {
    sqlx::query_as("SELECT type, payload FROM events.outbox WHERE subject_ref = 'TH-1' ORDER BY id")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

async fn summary(fx: &Fx) -> wrapt_threads_api::ThreadSummary {
    fx.service
        .get(&fx.cx(member(1)), "TH-1")
        .await
        .unwrap()
        .summary
}

fn with(statements: &[String], needle: &str) -> usize {
    statements.iter().filter(|s| s.contains(needle)).count()
}

#[tokio::test]
async fn parent_is_stored_published_and_served() {
    let api = Api::new().await;
    let fx = &api.fx;
    let key = live(fx).await;
    ingest(
        fx,
        vec![
            start("toolu_a", "Explore", "Map the repo"),
            child("reasoning", json!({"summary": "x"}), "toolu_a"),
        ],
    )
    .await;
    let stored: Vec<Option<String>> =
        sqlx::query_scalar("SELECT parent FROM threads.event ORDER BY seq")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, vec![None, Some("toolu_a".to_owned())]);
    let outputs = fx.sink.outputs();
    assert!(outputs[0].2.get("parent").is_none());
    assert_eq!(outputs[1].2["parent"], "toolu_a");
    let page = api
        .call(
            "tok-ann",
            "GET",
            EVENTS,
            &format!("/api/v1/threads/{key}/events"),
            &[],
            None,
        )
        .await;
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(page.body["events"][0].get("parent").is_none());
    assert_eq!(page.body["events"][1]["parent"], "toolu_a");
}

#[tokio::test]
async fn an_over_long_or_empty_parent_is_treated_as_absent() {
    let fx = Fx::new().await;
    live(&fx).await;
    ingest(
        &fx,
        vec![
            child("reasoning", json!({}), &"p".repeat(201)),
            child("reasoning", json!({}), ""),
            child("reasoning", json!({}), &"p".repeat(200)),
        ],
    )
    .await;
    let stored: Vec<Option<String>> =
        sqlx::query_scalar("SELECT parent FROM threads.event ORDER BY seq")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, vec![None, None, Some("p".repeat(200))]);
    assert!(fx.sink.outputs()[0].2.get("parent").is_none());
}

#[tokio::test]
async fn the_projection_follows_the_start_and_the_end_of_a_subagent() {
    let fx = Fx::new().await;
    live(&fx).await;
    ingest(&fx, vec![start("a", "Explore", "Map the repo")]).await;
    assert_eq!(
        rows(&fx).await,
        vec![("a".into(), "running".into(), 1, None)]
    );
    let (kind, title): (String, String) =
        sqlx::query_as("SELECT kind, title FROM threads.subagent")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!((kind.as_str(), title.as_str()), ("Explore", "Map the repo"));

    // A finish for a start of an earlier batch updates it.
    ingest(&fx, vec![finish("a", "ok")]).await;
    assert_eq!(
        rows(&fx).await,
        vec![("a".into(), "done".into(), 1, Some(2))]
    );

    // An error is failed; start and finish in one batch give one done row.
    ingest(
        &fx,
        vec![
            start("b", "general-purpose", "Fix it"),
            start("c", "Explore", "Read it"),
            finish("c", "ok"),
            finish("b", "error"),
        ],
    )
    .await;
    assert_eq!(
        rows(&fx).await,
        vec![
            ("a".into(), "done".into(), 1, Some(2)),
            ("b".into(), "failed".into(), 3, Some(6)),
            ("c".into(), "done".into(), 4, Some(5)),
        ]
    );
}

#[tokio::test]
async fn kind_and_title_fall_back_and_are_cut() {
    let fx = Fx::new().await;
    live(&fx).await;
    ingest(
        &fx,
        vec![
            ev(
                "tool.started",
                json!({"call_id": "p", "family": "subagent", "name": "Task",
                       "input": {"prompt": "\n  First line\nsecond"}}),
            ),
            ev(
                "tool.started",
                json!({"call_id": "q", "family": "subagent", "input": {}}),
            ),
            ev(
                "tool.started",
                json!({"call_id": "", "family": "subagent", "name": "Task"}),
            ),
        ],
    )
    .await;
    let got: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT tool_use_id, kind, title FROM threads.subagent ORDER BY started_seq",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        got,
        vec![
            ("p".into(), "Task".into(), "First line".into()),
            ("q".into(), "subagent".into(), "subagent".into()),
        ]
    );
}

#[tokio::test]
async fn a_batch_without_a_subagent_or_a_bad_turn_end_never_touches_the_projection() {
    let fx = Fx::new().await;
    live(&fx).await;
    let capture = wrapt_testkit::statements::capture();
    ingest(
        &fx,
        vec![
            ev("turn.started", json!({})),
            ev(
                "tool.started",
                json!({"call_id": "s", "family": "shell", "name": "Bash"}),
            ),
            ev("tool.completed", json!({"call_id": "s", "status": "ok"})),
            ev("turn.completed", json!({"status": "done"})),
        ],
    )
    .await;
    assert_eq!(with(&capture.finish(), "threads.subagent"), 0);
}

#[tokio::test]
async fn an_interrupted_turn_stops_the_running_subagents_and_says_so() {
    let fx = Fx::new().await;
    live(&fx).await;
    ingest(
        &fx,
        vec![
            ev("turn.started", json!({})),
            start("a", "Explore", "One"),
            start("b", "Explore", "Two"),
            finish("b", "ok"),
        ],
    )
    .await;
    let capture = wrapt_testkit::statements::capture();
    ingest(
        &fx,
        vec![ev("turn.completed", json!({"status": "interrupted"}))],
    )
    .await;
    let statements = capture.finish();
    // The sweep, and one outbox write for what it announces after the turn's own.
    assert_eq!(with(&statements, "SET status = 'stopped'"), 1);
    assert_eq!(with(&statements, "wrapt_api_v1.event_publish"), 2);
    let got = rows(&fx).await;
    assert_eq!(got[0].1, "stopped");
    assert_eq!(got[1].1, "done");
    let finished: Vec<Value> = outbox(&fx)
        .await
        .into_iter()
        .filter(|(t, p)| t == "threads.subagent.finished" && p["status"] == "stopped")
        .map(|(_, p)| p)
        .collect();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0]["tool_use_id"], "a");
    assert_eq!(finished[0]["seq"], 5);
    // A turn that ended done sweeps nothing.
    ingest(
        &fx,
        vec![
            start("c", "Explore", "Three"),
            ev("turn.completed", json!({"status": "done"})),
        ],
    )
    .await;
    assert_eq!(rows(&fx).await[2].1, "running");
}

async fn version(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT version FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

/// The thread version each `threads.subagent.*` event of the outbox carries, in order.
async fn subject_versions(fx: &Fx) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT type, subject_version FROM events.outbox
         WHERE type LIKE 'threads.subagent.%' ORDER BY id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_subagents_start_and_end_are_new_versions_of_the_thread() {
    // The list and the detail carry the subagents, so each change is a new version of the thread
    // and its event carries it: realtime skips a change at the version a client already holds,
    // which would leave the nested rows and the card where they were.
    let fx = Fx::new().await;
    live(&fx).await;
    ingest(&fx, vec![ev("turn.started", json!({}))]).await;
    let before = version(&fx).await;

    ingest(&fx, vec![start("a", "Explore", "Map the repo")]).await;
    let started = version(&fx).await;
    assert!(started > before, "{started} > {before}");
    assert_eq!(
        subject_versions(&fx).await,
        vec![("threads.subagent.started".to_owned(), started)]
    );

    ingest(&fx, vec![finish("a", "ok")]).await;
    let finished = version(&fx).await;
    assert!(finished > started, "{finished} > {started}");
    assert_eq!(
        subject_versions(&fx).await[1],
        ("threads.subagent.finished".to_owned(), finished)
    );
    let t = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    assert_eq!(t.summary.version.get(), finished);

    // A batch without subagent events leaves the version alone.
    ingest(&fx, vec![ev("reasoning", json!({"summary": "s"}))]).await;
    assert_eq!(version(&fx).await, finished);
}

#[tokio::test]
async fn an_interrupted_turns_stopped_subagents_reach_clients_at_a_new_version() {
    let fx = Fx::new().await;
    live(&fx).await;
    ingest(
        &fx,
        vec![ev("turn.started", json!({})), start("a", "Explore", "One")],
    )
    .await;
    let before = version(&fx).await;
    ingest(
        &fx,
        vec![ev("turn.completed", json!({"status": "interrupted"}))],
    )
    .await;
    let after = version(&fx).await;
    assert!(after > before, "{after} > {before}");
    let stopped = subject_versions(&fx).await;
    assert_eq!(stopped.last().unwrap().0, "threads.subagent.finished");
    assert!(
        stopped.last().unwrap().1 > before,
        "{stopped:?} after {before}"
    );
    assert!(
        stopped.last().unwrap().1 <= after,
        "{stopped:?} up to {after}"
    );
}

#[tokio::test]
async fn a_stale_generation_batch_writes_no_projection_row() {
    let fx = Fx::new().await;
    live(&fx).await;
    ingest(&fx, vec![ev("turn.started", json!({}))]).await;
    fx.service
        .suspend(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let ack = sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![start("a", "Explore", "Late"), finish("a", "ok")]),
    )
    .await
    .unwrap();
    assert!(ack.stale);
    assert!(rows(&fx).await.is_empty());
    assert!(
        outbox(&fx)
            .await
            .iter()
            .all(|(t, _)| !t.starts_with("threads.subagent"))
    );
}

#[tokio::test]
async fn domain_events_follow_the_projection_in_event_order() {
    let fx = Fx::new().await;
    live(&fx).await;
    ingest(
        &fx,
        vec![
            ev("message.agent", json!({"text": "going"})),
            start("a", "Explore", "Map the repo"),
            child("message.agent", json!({"text": "inner"}), "a"),
            finish("a", "error"),
            ev("message.agent", json!({"text": "back"})),
        ],
    )
    .await;
    let got = outbox(&fx).await;
    let names: Vec<&str> = got.iter().map(|(t, _)| t.as_str()).collect();
    let tail: Vec<&str> = names
        .iter()
        .copied()
        .filter(|t| t.starts_with("threads.subagent") || *t == "threads.message.posted")
        .collect();
    assert_eq!(
        tail,
        vec![
            "threads.message.posted",
            "threads.subagent.started",
            "threads.subagent.finished",
            "threads.message.posted",
        ]
    );
    let started = &got
        .iter()
        .find(|(t, _)| t == "threads.subagent.started")
        .unwrap()
        .1;
    assert_eq!(
        started,
        &json!({"tool_use_id": "a", "kind": "Explore", "title": "Map the repo", "seq": 2})
    );
    let finished = &got
        .iter()
        .find(|(t, _)| t == "threads.subagent.finished")
        .unwrap()
        .1;
    assert_eq!(
        finished,
        &json!({"tool_use_id": "a", "status": "failed", "seq": 4})
    );
    // The subagent's message (seq 3) is not the thread's.
    let posted: Vec<i64> = got
        .iter()
        .filter(|(t, _)| t == "threads.message.posted")
        .map(|(_, p)| p["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(posted, vec![1, 5]);
}

#[tokio::test]
async fn an_approval_of_a_subagent_is_tied_to_it_and_makes_it_wait() {
    let api = Api::new().await;
    let fx = &api.fx;
    let key = live(fx).await;
    let id = Uuid::now_v7();
    ingest(
        fx,
        vec![
            ev("turn.started", json!({})),
            start("a", "Explore", "Map the repo"),
            {
                let mut b = start("b", "Explore", "Other");
                b.at = wrapt_core::Timestamp::from_jiff(
                    jiff::Timestamp::from_second(1_800_000_100).unwrap(),
                );
                b
            },
            child(
                "approval.requested",
                json!({"approval_id": id, "call_id": "c_1", "kind": "tool", "details": {"tool": "bash"}}),
                "a",
            ),
        ],
    )
    .await;
    let stored: Option<String> = sqlx::query_scalar("SELECT subagent FROM threads.approval")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(stored.as_deref(), Some("a"));
    let list = api
        .call(
            "tok-ann",
            "GET",
            "/api/v1/threads/{key}/approvals",
            &format!("/api/v1/threads/{key}/approvals"),
            &[],
            None,
        )
        .await;
    assert_eq!(list.body[0]["subagent"], "a");
    let states = |s: &wrapt_threads_api::ThreadSummary| {
        s.subagents
            .iter()
            .map(|x| (x.id.clone(), x.status))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        states(&summary(fx).await),
        vec![
            ("a".to_owned(), SubagentStatus::Waiting),
            ("b".to_owned(), SubagentStatus::Running)
        ]
    );
    ingest(
        fx,
        vec![ev(
            "approval.resolved",
            json!({"approval_id": id, "decision": "allow_once"}),
        )],
    )
    .await;
    // The newest started comes first among the running ones.
    assert_eq!(
        states(&summary(fx).await),
        vec![
            ("b".to_owned(), SubagentStatus::Running),
            ("a".to_owned(), SubagentStatus::Running)
        ]
    );
}

#[tokio::test]
async fn a_subagent_still_waits_once_its_approval_has_left_the_thread_idle() {
    // After the approval timeout the thread is idle, waiting for the person (TC2), and the
    // approval is still pending: the subagent that asked waits too, until the thread ends.
    let fx = Fx::new().await;
    live(&fx).await;
    ingest(
        &fx,
        vec![
            ev("turn.started", json!({})),
            start("a", "General", "Run the e2e suite"),
            start("b", "Explore", "Read the notes"),
            child(
                "approval.requested",
                json!({"approval_id": Uuid::now_v7(), "call_id": "c_1", "kind": "tool",
                       "details": {"tool": "bash"}}),
                "a",
            ),
        ],
    )
    .await;
    let status = |s: &wrapt_threads_api::ThreadSummary, id: &str| {
        s.subagents.iter().find(|x| x.id == id).map(|x| x.status)
    };
    for (thread, a, b) in [
        ("idle", SubagentStatus::Waiting, SubagentStatus::Stopped),
        ("done", SubagentStatus::Stopped, SubagentStatus::Stopped),
    ] {
        sqlx::query(
            "UPDATE threads.thread SET status = $1,
                 waiting_reason = CASE WHEN $1 = 'idle' THEN 'approval' END
             WHERE number = 1",
        )
        .bind(thread)
        .execute(fx.test.admin())
        .await
        .unwrap();
        let got = summary(&fx).await;
        assert_eq!(status(&got, "a"), Some(a), "{thread}");
        assert_eq!(status(&got, "b"), Some(b), "{thread}");
    }
}

#[tokio::test]
async fn the_summary_caps_at_twenty_and_counts_all() {
    let fx = Fx::new().await;
    live(&fx).await;
    let mut events = vec![ev("turn.started", json!({}))];
    for i in 0..25 {
        let mut s = start(&format!("u{i:02}"), "Explore", &format!("Job {i}"));
        s.at = wrapt_core::Timestamp::from_jiff(
            jiff::Timestamp::from_second(1_800_000_000 + i64::from(i)).unwrap(),
        );
        events.push(s);
    }
    // The first four ended; the rest run.
    for i in 0..4 {
        events.push(finish(&format!("u{i:02}"), "ok"));
    }
    ingest(&fx, events).await;
    let s = summary(&fx).await;
    assert_eq!(s.subagent_count, 25);
    assert_eq!(s.subagents.len(), SUBAGENTS_IN_SUMMARY);
    // Running ones first, newest first; the done ones do not fit.
    assert_eq!(s.subagents[0].id, "u24");
    assert!(
        s.subagents
            .iter()
            .all(|x| x.status == SubagentStatus::Running)
    );
    assert_eq!(s.subagents[19].id, "u05");

    // Once the thread is idle, what still runs reads stopped.
    ingest(&fx, vec![ev("turn.completed", json!({"status": "done"}))]).await;
    let s = summary(&fx).await;
    assert!(
        s.subagents
            .iter()
            .all(|x| x.status == SubagentStatus::Stopped)
    );
    assert_eq!(s.subagent_count, 25);
}

#[tokio::test]
async fn the_events_of_one_subagent_come_with_its_start_and_finish_and_nothing_else() {
    let api = Api::new().await;
    let fx = &api.fx;
    let key = live(fx).await;
    ingest(
        fx,
        vec![
            ev("message.agent", json!({"text": "before"})),
            start("a", "Explore", "A"),
            start("b", "Explore", "B"),
            child("reasoning", json!({"summary": "a1"}), "a"),
            child("reasoning", json!({"summary": "b1"}), "b"),
            child("reasoning", json!({"summary": "a2"}), "a"),
            ev("reasoning", json!({"summary": "main"})),
            finish("a", "ok"),
            child("reasoning", json!({"summary": "late"}), "a"),
        ],
    )
    .await;
    let get = |q: String| {
        let api = &api;
        let key = key.clone();
        async move {
            api.call(
                "tok-ann",
                "GET",
                EVENTS,
                &format!("/api/v1/threads/{key}/events{q}"),
                &[],
                None,
            )
            .await
        }
    };
    let all = get("?subagent=a".to_owned()).await;
    assert_eq!(all.status, 200, "{}", all.body);
    let seqs: Vec<i64> = all.body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(seqs, vec![2, 4, 6, 8]);
    assert!(all.body.get("next_from").is_none() || all.body["next_from"].is_null());
    assert_eq!(all.body["head"], 9);

    let first = get("?subagent=a&limit=2".to_owned()).await;
    assert_eq!(first.body["events"].as_array().unwrap().len(), 2);
    assert_eq!(first.body["next_from"], 5);
    let rest = get("?subagent=a&limit=2&from=5".to_owned()).await;
    let seqs: Vec<i64> = rest.body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(seqs, vec![6, 8]);

    // A running one has no end yet: everything it produced since it started.
    let b = get("?subagent=b".to_owned()).await;
    assert_eq!(b.body["events"].as_array().unwrap().len(), 2);

    let unknown = get("?subagent=nope".to_owned()).await;
    assert_eq!(unknown.status, 200);
    assert_eq!(unknown.body["events"], json!([]));
    assert_eq!(unknown.body["head"], 9);

    for bad in [
        "?subagent=".to_owned(),
        format!("?subagent={}", "x".repeat(201)),
    ] {
        let r = get(bad).await;
        assert_eq!(r.status, 422, "{}", r.body);
        assert_eq!(r.body["errors"][0]["pointer"], "/subagent");
    }
}

#[tokio::test]
async fn a_subagent_of_an_ended_session_stays_stopped_once_the_thread_runs_again() {
    // Suspending starts a new sandbox generation: the old driver's end of its subagents is
    // stale and never reaches the projection, so the new generation stops them for good, as it
    // expires their approvals.
    let fx = Fx::new().await;
    live(&fx).await;
    ingest(
        &fx,
        vec![ev("turn.started", json!({})), start("a", "Explore", "One")],
    )
    .await;
    let owner = fx.cx(member(1));
    fx.service.suspend(&owner, "TH-1", None).await.unwrap();
    assert_eq!(
        summary(&fx).await.subagents[0].status,
        SubagentStatus::Stopped
    );
    // It is announced, at the thread's last event.
    let finished: Vec<Value> = outbox(&fx)
        .await
        .into_iter()
        .filter(|(t, _)| t == "threads.subagent.finished")
        .map(|(_, p)| p)
        .collect();
    assert_eq!(
        finished,
        vec![json!({"tool_use_id": "a", "status": "stopped", "seq": 2})]
    );
    fx.report_sandbox("TH-1", "suspended_hot").await;
    fx.service.resume(&owner, "TH-1", None).await.unwrap();
    let generation: i64 =
        sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = (SELECT id FROM threads.thread WHERE number = 1)")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let generation = u64::try_from(generation).unwrap();
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &wrapt_threads_api::internal::StepReport {
            epoch: None,
            generation,
            steps: vec![wrapt_threads_api::internal::StepItem {
                key: "start_agent".to_owned(),
                state: wrapt_threads_api::StepState::Done,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(generation, vec![ev("turn.started", json!({}))]),
    )
    .await
    .unwrap();
    let s = summary(&fx).await;
    assert_eq!(s.status, wrapt_threads_api::ThreadStatus::Running);
    assert_eq!(s.subagents[0].status, SubagentStatus::Stopped);
    assert_eq!(rows(&fx).await[0].1, "stopped");
}

#[tokio::test]
async fn an_interrupted_subagents_transcript_ends_with_the_turn_end_that_stopped_it() {
    // Its span is closed at the turn's end, so `?subagent=` serves the event that stopped it and
    // nothing produced later.
    let api = Api::new().await;
    let fx = &api.fx;
    let key = live(fx).await;
    ingest(
        fx,
        vec![
            ev("turn.started", json!({})),
            start("a", "Explore", "One"),
            child("reasoning", json!({"summary": "a1"}), "a"),
            ev("turn.completed", json!({"status": "interrupted"})),
            child("reasoning", json!({"summary": "late"}), "a"),
        ],
    )
    .await;
    assert_eq!(
        rows(fx).await[0],
        ("a".to_owned(), "stopped".to_owned(), 2, Some(4))
    );
    let page = api
        .call(
            "tok-ann",
            "GET",
            EVENTS,
            &format!("/api/v1/threads/{key}/events?subagent=a"),
            &[],
            None,
        )
        .await;
    assert_eq!(page.status, 200, "{}", page.body);
    let got: Vec<(i64, String)> = page.body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["seq"].as_i64().unwrap(),
                e["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (2, "tool.started".to_owned()),
            (3, "reasoning".to_owned()),
            (4, "turn.completed".to_owned())
        ]
    );
}
