//! Event ingest and the stream's source (plan AG6a D5, D17, G7): contiguous `seq`, retried
//! batches, deltas, blobs, unknown kinds, status from `turn.*`, usage, stale generations and the
//! committed-but-unpublished case.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_threads::{sandbox, stream};
use wrapt_threads_api::events::v1::EventKind;
use wrapt_threads_api::internal::{EventBatch, NewEvent, StepItem, StepReport};
use wrapt_threads_api::{EventOrigin, StepState, ThreadStatus};

use super::support::*;

/// A started thread whose driver is up: `TH-1`, idle, generation 1.
pub async fn live(fx: &Fx) -> String {
    let t = fx.start("a goal").await;
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    t.summary.key
}

pub fn ev(kind: &str, data: Value) -> NewEvent {
    NewEvent {
        parent: None,
        event_id: Uuid::now_v7(),
        at: Timestamp::from_jiff(jiff::Timestamp::from_second(1_800_000_000).unwrap()),
        turn: Some("tu_1".to_owned()),
        origin: EventOrigin::Chat,
        kind: EventKind::from_wire(kind),
        data,
    }
}

pub fn batch(generation: u64, events: Vec<NewEvent>) -> EventBatch {
    EventBatch {
        epoch: None,
        generation,
        events,
    }
}

async fn status(fx: &Fx) -> String {
    sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn stored(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM threads.event")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_batch_gets_contiguous_seqs_and_a_retry_gets_the_same_ones() {
    let fx = Fx::new().await;
    live(&fx).await;
    let b = batch(
        1,
        vec![
            ev("message.agent", json!({"msg_id": "m1", "text": "hello"})),
            ev("reasoning", json!({"summary": "thinking"})),
            ev("message.agent", json!({"msg_id": "m2", "text": "again"})),
        ],
    );
    let first = sandbox::ingest(&fx.deps, "th-1", &b).await.unwrap();
    let seqs: Vec<_> = first.assigned.iter().map(|a| a.seq).collect();
    assert_eq!(seqs, vec![Some(1), Some(2), Some(3)]);
    assert!(!first.stale);
    assert_eq!(stored(&fx).await, 3);

    // The sender did not see the answer and retries: same seqs, nothing new, nothing published
    // twice.
    let again = sandbox::ingest(&fx.deps, "th-1", &b).await.unwrap();
    assert_eq!(again, first);
    assert_eq!(stored(&fx).await, 3);
    assert_eq!(fx.sink.seqs(), vec![1, 2, 3]);

    // A new event continues the sequence; a batch mixing old and new ids answers both.
    let mixed = batch(1, vec![b.events[2].clone(), ev("reasoning", json!({}))]);
    let ack = sandbox::ingest(&fx.deps, "th-1", &mixed).await.unwrap();
    assert_eq!(
        ack.assigned.iter().map(|a| a.seq).collect::<Vec<_>>(),
        vec![Some(3), Some(4)]
    );
    let head: i64 = sqlx::query_scalar("SELECT last_seq FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(head, 4);
}

#[tokio::test]
async fn concurrent_batches_for_one_thread_never_interleave() {
    let fx = Fx::new().await;
    live(&fx).await;
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let deps = fx.deps.clone();
        tasks.push(tokio::spawn(async move {
            let events = (0..5).map(|_| ev("reasoning", json!({}))).collect();
            sandbox::ingest(&deps, "th-1", &batch(1, events))
                .await
                .unwrap()
        }));
    }
    let mut all = Vec::new();
    for t in tasks {
        let ack = t.await.unwrap();
        let seqs: Vec<u64> = ack.assigned.iter().map(|a| a.seq.unwrap()).collect();
        assert!(
            seqs.windows(2).all(|w| w[1] == w[0] + 1),
            "a batch holds a contiguous range: {seqs:?}"
        );
        all.extend(seqs);
    }
    all.sort_unstable();
    assert_eq!(all, (1..=20).collect::<Vec<u64>>());
}

#[tokio::test]
async fn deltas_are_not_stored_and_reach_the_delta_stream() {
    let fx = Fx::new().await;
    live(&fx).await;
    let ack = sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                ev("message.agent.delta", json!({"msg_id": "m1", "text": "he"})),
                ev(
                    "tool.output.delta",
                    json!({"call_id": "c1", "chunk": "line\n"}),
                ),
                ev("message.agent", json!({"msg_id": "m1", "text": "hello"})),
            ],
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        ack.assigned.iter().map(|a| a.seq).collect::<Vec<_>>(),
        vec![None, None, Some(1)]
    );
    assert_eq!(stored(&fx).await, 1);
    let deltas = fx.sink.deltas.lock().unwrap().clone();
    assert_eq!(deltas.len(), 2);
    assert_eq!(deltas[0].0, "TH-1");
    assert_eq!(deltas[0].1["kind"], "message.agent.delta");
    assert_eq!(deltas[0].1["data"]["text"], "he");
    assert!(deltas[0].1.get("seq").is_none());
    assert_eq!(fx.sink.seqs(), vec![1]);
}

#[tokio::test]
async fn stored_events_reach_the_output_stream_with_offset_seq_and_replay_serves_them() {
    let fx = Fx::new().await;
    live(&fx).await;
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                ev("message.agent", json!({"msg_id": "m1", "text": "one"})),
                ev("message.agent", json!({"msg_id": "m2", "text": "two"})),
                ev("message.agent", json!({"msg_id": "m3", "text": "three"})),
            ],
        ),
    )
    .await
    .unwrap();
    let out = fx.sink.outputs();
    assert_eq!(out.iter().map(|o| o.1).collect::<Vec<_>>(), vec![1, 2, 3]);
    let first = &out[0].2;
    assert_eq!(first["v"], 1);
    assert_eq!(first["thread"], "TH-1");
    assert_eq!(first["seq"], 1);
    assert_eq!(first["kind"], "message.agent");
    assert_eq!(first["origin"], "chat");
    assert_eq!(first["turn"], "tu_1");
    assert_eq!(first["data"]["text"], "one");

    // The persisted stream's source serves from a seq (inclusive), ascending.
    let page = wrapt_threads::stream::replay(&fx.deps, "TH-1", 2, 10)
        .await
        .unwrap();
    assert_eq!(page.iter().map(|c| c.0).collect::<Vec<_>>(), vec![2, 3]);
    assert_eq!(page[0].1["data"]["text"], "two");
    let limited = wrapt_threads::stream::replay(&fx.deps, "TH-1", 1, 2)
        .await
        .unwrap();
    assert_eq!(limited.len(), 2);
    assert_eq!(
        wrapt_threads::stream::head(&fx.deps, "TH-1").await.unwrap(),
        3
    );
}

#[tokio::test]
async fn a_commit_without_publication_is_still_served_by_head_and_replay() {
    // The process dies between the commit and the publish. The subscriber is not told
    // by a chunk, but `head` moved, so the hub's reconciliation replays the missing range.
    let fx = Fx::new().await;
    live(&fx).await;
    fx.sink
        .mute
        .store(true, std::sync::atomic::Ordering::SeqCst);
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![ev(
                "message.agent",
                json!({"msg_id": "m1", "text": "lost?"}),
            )],
        ),
    )
    .await
    .unwrap();
    assert!(fx.sink.seqs().is_empty(), "nothing was published");
    assert_eq!(
        wrapt_threads::stream::head(&fx.deps, "TH-1").await.unwrap(),
        1
    );
    let page = wrapt_threads::stream::replay(&fx.deps, "TH-1", 1, 10)
        .await
        .unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].1["data"]["text"], "lost?");
}

#[tokio::test]
async fn large_fields_become_blobs_and_unknown_kinds_are_kept_verbatim() {
    let fx = Fx::new().await;
    live(&fx).await;
    let big = "x".repeat(70 * 1024);
    let small = "y".repeat(60 * 1024);
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                ev(
                    "tool.completed",
                    json!({"call_id": "c1", "status": "ok", "output": big, "summary": "ok"}),
                ),
                ev(
                    "file.changed",
                    json!({"path": "a.rs", "change": "modified", "diff": small}),
                ),
                ev(
                    "future.thing",
                    json!({"anything": [1, 2, {"deep": true}], "n": 7}),
                ),
            ],
        ),
    )
    .await
    .unwrap();
    let rows = wrapt_threads::stream::replay(&fx.deps, "TH-1", 1, 10)
        .await
        .unwrap();
    let tool = &rows[0].1["data"];
    assert!(tool.get("output").is_none());
    let reference = tool["output_ref"].as_str().unwrap();
    assert!(reference.starts_with("blob:"));
    assert_eq!(tool["summary"], "ok");
    let id: Uuid = reference.trim_start_matches("blob:").parse().unwrap();
    let (bytes, thread_seq): (Vec<u8>, i64) =
        sqlx::query_as("SELECT content, seq FROM threads.event_blob WHERE id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(bytes.len(), 70 * 1024);
    assert_eq!(thread_seq, 1);
    // 60 KB stays inline.
    assert_eq!(rows[1].1["data"]["diff"].as_str().unwrap().len(), 60 * 1024);
    // The unknown kind round-trips byte for byte.
    assert_eq!(rows[2].1["kind"], "future.thing");
    assert_eq!(
        rows[2].1["data"],
        json!({"anything": [1, 2, {"deep": true}], "n": 7})
    );
}

#[tokio::test]
async fn the_status_follows_turn_events() {
    let fx = Fx::new().await;
    live(&fx).await;
    assert_eq!(status(&fx).await, "idle");
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![ev("turn.started", json!({}))]),
    )
    .await
    .unwrap();
    assert_eq!(status(&fx).await, "running");
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![ev("turn.completed", json!({"status": "done"}))]),
    )
    .await
    .unwrap();
    assert_eq!(status(&fx).await, "idle");
    let reason: Option<String> =
        sqlx::query_scalar("SELECT waiting_reason FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(reason.as_deref(), Some("reply"));
    let t = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    assert_eq!(t.summary.status, ThreadStatus::Idle);
    assert!(t.last_activity_at.is_some());
}

#[tokio::test]
async fn a_stale_generation_batch_is_stored_and_changes_nothing_else() {
    // History is kept, but a late batch of an old generation never moves the status,
    // the driver, the usage or the approvals of the live one.
    let fx = Fx::new().await;
    live(&fx).await;
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![ev("turn.started", json!({}))]),
    )
    .await
    .unwrap();
    // The thread is suspended (generation 2 now); the old generation flushes its transcript.
    fx.service
        .suspend(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let before = status(&fx).await;
    assert_eq!(before, "suspended");
    let gen_now: i64 = sqlx::query_scalar("SELECT generation FROM threads.sandbox")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(gen_now, 2);
    let approval = Uuid::now_v7();
    let ack = sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                ev("message.agent", json!({"msg_id": "m1", "text": "flushed"})),
                ev("turn.started", json!({})),
                ev(
                    "usage",
                    json!({"model": "claude-opus-5-5", "input": 100, "output": 5}),
                ),
                ev(
                    "approval.requested",
                    json!({"approval_id": approval, "kind": "tool", "details": {"tool": "bash"}}),
                ),
                ev(
                    "system",
                    json!({"code": "driver.switched", "text": "x", "to": "console"}),
                ),
                ev("message.agent.delta", json!({"msg_id": "m1", "text": "d"})),
            ],
        ),
    )
    .await
    .unwrap();
    assert!(ack.stale);
    assert_eq!(ack.assigned.iter().filter(|a| a.seq.is_some()).count(), 5);
    assert_eq!(
        stored(&fx).await,
        6,
        "the transcript is kept (1 earlier + 5)"
    );
    assert_eq!(status(&fx).await, "suspended");
    let driver: String = sqlx::query_scalar("SELECT driver FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_ne!(driver, "console");
    let usage: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.thread_usage")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(usage, 0);
    let approvals: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.approval")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(approvals, 0);
    assert!(fx.events("threads.approval.requested").await.is_empty());
    assert!(fx.events("threads.message.posted").await.is_empty());
    assert!(
        fx.sink.deltas.lock().unwrap().is_empty(),
        "stale deltas are dropped"
    );
}

#[tokio::test]
async fn usage_accumulates_per_model_and_shows_in_the_detail() {
    let fx = Fx::new().await;
    live(&fx).await;
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                ev(
                    "usage",
                    json!({"model": "claude-opus-5-5", "input": 100, "cache_read": 50, "cache_write": 10, "output": 5}),
                ),
                ev("usage", json!({"model": "claude-opus-5-5", "input": 20, "output": 1})),
                ev("usage", json!({"model": "claude-sonnet-5-5", "input": 7})),
            ],
        ),
    )
    .await
    .unwrap();
    let t = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    let opus = t
        .usage
        .models
        .iter()
        .find(|m| m.model == "claude-opus-5-5")
        .unwrap();
    assert_eq!(
        (opus.input, opus.cache_read, opus.cache_write, opus.output),
        (120, 50, 10, 6)
    );
    assert_eq!(t.usage.models.len(), 2);
}

#[tokio::test]
async fn driver_changes_are_taken_from_the_driver_and_announced() {
    let fx = Fx::new().await;
    live(&fx).await;
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![ev(
                "system",
                json!({"code": "driver.switched", "text": "Console has the agent", "to": "console"}),
            )],
        ),
    )
    .await
    .unwrap();
    let t = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    assert_eq!(t.driver, wrapt_threads_api::DriverMode::Console);
    assert_eq!(fx.events("threads.thread.driver_changed").await.len(), 1);
    // The chat card carries the target driver for the screens.
    let card = fx
        .sink
        .outputs()
        .into_iter()
        .map(|o| o.2)
        .find(|e| e["kind"] == "system" && e["data"]["code"] == "driver.switched")
        .expect("the driver.switched card");
    assert_eq!(card["data"]["to"], "console");
}

#[tokio::test]
async fn messages_from_the_driver_are_announced_as_posted() {
    let fx = Fx::new().await;
    live(&fx).await;
    let by = user(1);
    let mut console = ev(
        "message.user",
        json!({"text": "from the console", "by": by.as_uuid()}),
    );
    console.origin = EventOrigin::Console;
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                console,
                ev("message.agent", json!({"msg_id": "m1", "text": "reply"})),
            ],
        ),
    )
    .await
    .unwrap();
    let posted = fx.events("threads.message.posted").await;
    assert_eq!(posted.len(), 2);
    let payloads: Vec<Value> = posted
        .iter()
        .map(|r| sqlx::Row::try_get::<Value, _>(r, "payload").unwrap())
        .collect();
    assert_eq!(payloads[0]["role"], "user");
    assert_eq!(payloads[0]["origin"], "console");
    assert_eq!(payloads[0]["seq"], 1);
    assert_eq!(payloads[1]["role"], "agent");
    assert!(payloads[1].get("text").is_none(), "events carry no content");
}

#[tokio::test]
async fn an_unknown_sandbox_and_an_oversized_batch_are_refused() {
    let fx = Fx::new().await;
    live(&fx).await;
    let err = sandbox::ingest(
        &fx.deps,
        "th-99",
        &batch(1, vec![ev("reasoning", json!({}))]),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.code,
        wrapt_threads_api::internal::InternalErrorCode::NotFound
    );
    let many = (0..=sandbox::MAX_BATCH)
        .map(|_| ev("reasoning", json!({})))
        .collect();
    let err = sandbox::ingest(&fx.deps, "th-1", &batch(1, many))
        .await
        .unwrap_err();
    assert_eq!(
        err.code,
        wrapt_threads_api::internal::InternalErrorCode::InvalidRequest
    );
}

#[tokio::test]
async fn system_notes_use_the_same_path_and_are_published() {
    let fx = Fx::new().await;
    live(&fx).await;
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![ev("reasoning", json!({}))]),
    )
    .await
    .unwrap();
    let seq = wrapt_threads::chat::post_system(
        &fx.deps,
        "TH-1",
        "rotated",
        "Switched to another account",
        None,
    )
    .await
    .unwrap();
    assert_eq!(seq, 2, "continues the sequence of ingested events");
    let out = fx.sink.outputs();
    assert_eq!(out.last().unwrap().1, 2);
    let note = &out.last().unwrap().2;
    assert_eq!(note["kind"], "system");
    assert_eq!(note["origin"], "system");
    assert_eq!(note["data"]["code"], "rotated");
}

fn delta(kind: &str, data: &Value) -> Value {
    json!({"v": 1, "thread": "TH-1", "origin": "agent", "kind": kind, "data": data})
}

#[test]
fn merge_hook_concatenates_consecutive_deltas_of_one_message_and_one_call() {
    let mut pending = delta(
        "message.agent.delta",
        &json!({"msg_id": "m1", "text": "he"}),
    );
    let next = delta(
        "message.agent.delta",
        &json!({"msg_id": "m1", "text": "llo"}),
    );
    assert!(stream::merge_delta(&mut pending, &next));
    assert_eq!(pending["data"], json!({"msg_id": "m1", "text": "hello"}));

    let mut pending = delta(
        "tool.output.delta",
        &json!({"call_id": "c1", "chunk": "a\n"}),
    );
    let next = delta(
        "tool.output.delta",
        &json!({"call_id": "c1", "chunk": "b\n"}),
    );
    assert!(stream::merge_delta(&mut pending, &next));
    assert_eq!(pending["data"], json!({"call_id": "c1", "chunk": "a\nb\n"}));
}

#[test]
fn merge_hook_refuses_everything_else_and_leaves_pending_untouched() {
    let a = delta(
        "message.agent.delta",
        &json!({"msg_id": "m1", "text": "he"}),
    );
    let cases = [
        // another message
        delta("message.agent.delta", &json!({"msg_id": "m2", "text": "x"})),
        // another kind
        delta("tool.output.delta", &json!({"call_id": "m1", "chunk": "x"})),
        // not a delta at all
        delta("message.agent", &json!({"msg_id": "m1", "text": "x"})),
        // malformed
        delta("message.agent.delta", &json!({"msg_id": "m1"})),
    ];
    for next in cases {
        let mut pending = a.clone();
        assert!(!stream::merge_delta(&mut pending, &next), "{next}");
        assert_eq!(pending, a);
    }
    let mut other = delta("tool.output.delta", &json!({"call_id": "c1", "chunk": "a"}));
    let next = delta("tool.output.delta", &json!({"call_id": "c2", "chunk": "b"}));
    assert!(!stream::merge_delta(&mut other, &next));
    assert_eq!(other["data"]["chunk"], "a");
}

async fn session_of(fx: &Fx, number: i64) -> Option<Uuid> {
    sqlx::query_scalar("SELECT agent_session_id FROM threads.thread WHERE number = $1")
        .bind(number)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

/// A Codex thread (`TH-1`, no session id yet) whose driver is up.
async fn live_codex(fx: &Fx) {
    fx.set("threads.codex_enabled", json!(true)).await;
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "a goal", "agent": "codex"})),
        )
        .await
        .unwrap();
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: None,
                finished_at: None,
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
}

fn started(session_id: &Value) -> NewEvent {
    ev(
        "system",
        json!({"code": "session.started", "text": "Session started", "session_id": session_id}),
    )
}

#[tokio::test]
async fn session_started_sets_the_codex_session_id_once_and_the_binding_carries_it() {
    let fx = Fx::new().await;
    live_codex(&fx).await;
    assert_eq!(session_of(&fx, 1).await, None);
    let first = Uuid::now_v7();
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![started(&json!(first.to_string()))]),
    )
    .await
    .unwrap();
    assert_eq!(session_of(&fx, 1).await, Some(first));
    let binding = sandbox::binding(&fx.deps, "th-1").await.unwrap();
    assert_eq!(binding.session_id, Some(first.to_string()));
    // A later one never overwrites.
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![started(&json!(Uuid::now_v7().to_string()))]),
    )
    .await
    .unwrap();
    assert_eq!(session_of(&fx, 1).await, Some(first));
}

#[tokio::test]
async fn a_malformed_session_id_is_ignored_but_the_event_is_stored() {
    let fx = Fx::new().await;
    live_codex(&fx).await;
    let before = stored(&fx).await;
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![started(&json!("not-a-uuid")), started(&json!(7))]),
    )
    .await
    .unwrap();
    assert_eq!(session_of(&fx, 1).await, None);
    assert_eq!(stored(&fx).await, before + 2);
}

#[tokio::test]
async fn a_claude_session_id_is_never_overwritten() {
    let fx = Fx::new().await;
    live(&fx).await;
    let own = session_of(&fx, 1).await.expect("Claude threads have one");
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![started(&json!(Uuid::now_v7().to_string()))]),
    )
    .await
    .unwrap();
    assert_eq!(session_of(&fx, 1).await, Some(own));
}

#[tokio::test]
async fn a_stale_generation_session_started_does_not_set_the_id() {
    let fx = Fx::new().await;
    live_codex(&fx).await;
    fx.service
        .suspend(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let ack = sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![started(&json!(Uuid::now_v7().to_string()))]),
    )
    .await
    .unwrap();
    assert!(ack.stale);
    assert_eq!(session_of(&fx, 1).await, None);
}

pub(super) async fn post(fx: &Fx, text: &str) {
    fx.service
        .post_message(
            &fx.cx(member(1)),
            "TH-1",
            serde_json::from_value(json!({"text": text})).unwrap(),
        )
        .await
        .unwrap();
}

async fn user_rows(fx: &Fx) -> Vec<(String, Option<String>, bool)> {
    sqlx::query_as(
        "SELECT payload->>'text', turn, payload ? 'by' FROM threads.event
         WHERE kind = 'message.user' ORDER BY seq",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn an_old_driver_echo_of_a_chat_message_is_dropped_without_event_or_title() {
    let fx = Fx::new().await;
    live(&fx).await;
    post(&fx, "Fix the build").await;
    // The title belongs to the first message; reopen it to see that the echo does not claim it.
    sqlx::query("UPDATE threads.thread SET untitled = true WHERE number = 1")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let posted = fx.events("threads.message.posted").await.len();
    let echo = ev(
        "message.user",
        json!({"text": "Fix the build", "attachments": []}),
    );
    let echo_id = echo.event_id;
    let ack = sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![ev("turn.started", json!({})), echo]),
    )
    .await
    .unwrap();
    let rows = user_rows(&fx).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].2, "only the core's own row, which has `by`");
    assert_eq!(fx.events("threads.message.posted").await.len(), posted);
    let untitled: bool = sqlx::query_scalar("SELECT untitled FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(untitled, "the echo must not set the title");
    let assigned = ack.assigned.iter().find(|a| a.event_id == echo_id).unwrap();
    assert_eq!(
        assigned.seq, None,
        "answered, so the driver does not retry it"
    );
}

#[tokio::test]
async fn a_console_message_and_a_different_chat_text_are_kept() {
    let fx = Fx::new().await;
    live(&fx).await;
    post(&fx, "Fix the build").await;
    let mut console = ev(
        "message.user",
        json!({"text": "Fix the build", "attachments": []}),
    );
    console.origin = EventOrigin::Console;
    let other = ev(
        "message.user",
        json!({"text": "Another", "attachments": []}),
    );
    sandbox::ingest(&fx.deps, "th-1", &batch(1, vec![console, other]))
        .await
        .unwrap();
    assert_eq!(user_rows(&fx).await.len(), 3);
}
