//! The agent service of Boards (BD6 task 4, ADR-0103) on the real leader runtime: the policy
//! order and matrix, ACL, the agent ceiling, the rate limit, idempotent replay, the size of a
//! gated payload, `create_board` under every token policy, the read paths and the revert.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_boards::BoardDocs as _;
use wrapt_boards_api::{
    AgentBatch, AgentEditStatus, AgentPolicy, AgentUpdate, AgentWriteOptions, BoardPatch,
    BoardRole, BoardVisibility, BoardsAgent, BoardsError, CreateAgentBoard, CreateBoard,
    ListBoards, ReadFormat, ReadItems,
};
use wrapt_core::agent::Confidence;
use wrapt_core::principal::PolicyMode;
use wrapt_core::time::Clock as _;
use wrapt_shell_api::{Applied, GateOutcome, ShellError};

use crate::agent_actor::World;
use crate::support::{ADMIN, FakeGate, user};

const MAYA: u128 = 2;
const NOOR: u128 = 3;
const OTHER: u128 = 4;

fn svc(w: &World) -> Arc<dyn BoardsAgent> {
    wrapt_boards::boards_agent(w.fx.deps.clone())
}

fn batch(v: Value) -> AgentBatch {
    serde_json::from_value(v).unwrap()
}

fn update(v: Value) -> AgentUpdate {
    serde_json::from_value(v).unwrap()
}

fn key(k: &str) -> AgentWriteOptions {
    AgentWriteOptions {
        idempotency_key: Some(k.to_owned()),
        confidence: None,
    }
}

fn none() -> AgentWriteOptions {
    AgentWriteOptions::default()
}

fn sticky(text: &str) -> AgentBatch {
    batch(json!({"items": [{"t": "sticky", "x": 0.0, "y": 0.0, "text": text}]}))
}

fn gate(w: &World) -> Arc<FakeGate> {
    let gate = Arc::new(FakeGate::default());
    w.fx.deps.gate.set(gate.clone());
    gate
}

fn mode_name(mode: PolicyMode) -> &'static str {
    mode.as_str()
}

/// A board of MAYA with the given agent policy; returns its key and id.
async fn board_with(w: &World, policy: AgentPolicy) -> (String, Uuid) {
    let record = w.fx.board(MAYA, "Plan").await;
    if policy != AgentPolicy::Direct {
        let cx = w.fx.cx_of(MAYA).await;
        w.fx.service
            .update(
                &cx,
                &record.key,
                BoardPatch {
                    agent_policy: Some(policy),
                    ..BoardPatch::default()
                },
                None,
            )
            .await
            .unwrap();
    }
    (record.key.clone(), record.id.as_uuid())
}

fn denied_with(error: &BoardsError, text: &str) -> bool {
    matches!(error, BoardsError::Denied(m) if m.contains(text))
}

// ---------------------------------------------------------------- the policy matrix

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_policy_matrix_follows_the_token_then_the_board() {
    use AgentPolicy::{Direct, ReadOnly, Review};
    let w = World::new().await;
    let gate = gate(&w);
    let svc = svc(&w);
    let above = PolicyMode::DirectAbove {
        min_confidence: Confidence::from_f64(0.9).unwrap(),
    };
    // (board policy, token mode, outcome)
    // outcome: "applied", "gate:<review_required>", "deny", "read_only"
    let cases = [
        (Direct, PolicyMode::Direct, "applied"),
        (Direct, above, "gate:false"),
        (Direct, PolicyMode::Review, "gate:false"),
        (Direct, PolicyMode::RecordOnly, "gate:false"),
        (Direct, PolicyMode::Deny, "deny"),
        (Review, PolicyMode::Direct, "gate:true"),
        (Review, above, "gate:true"),
        (Review, PolicyMode::Review, "gate:true"),
        (Review, PolicyMode::RecordOnly, "gate:true"),
        (Review, PolicyMode::Deny, "deny"),
        (ReadOnly, PolicyMode::Direct, "read_only"),
        (ReadOnly, PolicyMode::Review, "read_only"),
        (ReadOnly, PolicyMode::RecordOnly, "read_only"),
        (ReadOnly, PolicyMode::Deny, "deny"),
    ];
    for (n, (board_policy, token, expected)) in cases.into_iter().enumerate() {
        let (key, id) = board_with(&w, board_policy).await;
        let cx = w.fx.agent_cx_as(MAYA, "TH-1", token, None);
        let before_drafts = gate.drafts.lock().unwrap().len();
        let items_before = w.items(id).await.len();
        let result = svc
            .add_items(&cx, &key, sticky(&format!("case {n}")), none())
            .await;
        let label = format!("{board_policy:?} x {}", mode_name(token));
        let drafts = gate.drafts.lock().unwrap().len() - before_drafts;
        let items_after = w.items(id).await.len();
        match expected {
            "applied" => {
                let outcome = result.unwrap_or_else(|e| panic!("{label}: {e:?}"));
                assert_eq!(outcome.status, AgentEditStatus::Applied, "{label}");
                assert_eq!(items_after, items_before + 1, "{label}");
                assert_eq!(drafts, 0, "{label}");
            }
            gated if gated.starts_with("gate:") => {
                let outcome = result.unwrap_or_else(|e| panic!("{label}: {e:?}"));
                assert_eq!(outcome.status, AgentEditStatus::Proposed, "{label}");
                assert_eq!(outcome.proposal.as_deref(), Some("PC-1"), "{label}");
                assert_eq!(drafts, 1, "{label}");
                assert_eq!(items_after, items_before, "{label}: nothing applied");
                let draft = gate.drafts.lock().unwrap().last().cloned().unwrap();
                assert_eq!(draft.kind, "boards.edit", "{label}");
                assert_eq!(
                    draft.review_required,
                    gated == "gate:true",
                    "{label}: review_required"
                );
                assert_eq!(draft.target_ref.unwrap().to_string(), key, "{label}");
                assert!(draft.payload["base_version"].is_i64(), "{label}");
                assert_eq!(draft.payload["ops"]["kind"], "add", "{label}");
            }
            "deny" => {
                let error = result.unwrap_err();
                assert!(denied_with(&error, "deny"), "{label}: {error:?}");
                assert_eq!(drafts, 0, "{label}");
                assert_eq!(items_after, items_before, "{label}");
            }
            "read_only" => {
                let error = result.unwrap_err();
                assert!(denied_with(&error, "agent_read_only"), "{label}: {error:?}");
                assert_eq!(drafts, 0, "{label}");
                assert_eq!(items_after, items_before, "{label}");
            }
            other => panic!("unknown expectation {other}"),
        }
    }
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deny_is_refused_before_the_board_is_even_looked_at() {
    let w = World::new().await;
    let svc = svc(&w);
    let cx = w.fx.agent_cx_as(MAYA, "TH-1", PolicyMode::Deny, None);
    // A board that does not exist: a denied token still answers 403, not 404.
    let error = svc.add_items(&cx, "B-999", sticky("x"), none()).await;
    assert!(denied_with(&error.unwrap_err(), "deny"));
    let created = svc
        .create_board(&cx, CreateAgentBoard::default(), none())
        .await;
    assert!(denied_with(&created.unwrap_err(), "deny"));
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gate_that_applies_at_once_returns_the_actors_result() {
    let w = World::new().await;
    let gate = gate(&w);
    let svc = svc(&w);
    let (key, _) = board_with(&w, AgentPolicy::Direct).await;
    let cx = w.fx.agent_cx_as(MAYA, "TH-1", PolicyMode::Review, None);
    let outcome = json!({
        "status": "applied",
        "added": [{"id": "abcdefghijkl", "hash": "0123456789ab"}],
        "revert_token": "00000000-0000-7000-8000-000000000001",
        "doc_seq": 4
    });
    *gate.answer.lock().unwrap() = Some(Ok(GateOutcome::Applied {
        key: "PC-7".parse().unwrap(),
        applied: Applied {
            version: wrapt_core::Version::try_from(4).ok(),
            created_ref: None,
            created_id: None,
            at: w.fx.clock.now(),
            inverse: json!({"agent_edit_id": "00000000-0000-7000-8000-000000000001", "result": outcome}),
        },
    }));
    let done = svc.add_items(&cx, &key, sticky("x"), none()).await.unwrap();
    assert_eq!(done.status, AgentEditStatus::Applied);
    assert_eq!(done.proposal.as_deref(), Some("PC-7"));
    assert_eq!(done.added[0].id, "abcdefghijkl");
    assert_eq!(
        done.revert_token.as_deref(),
        Some("00000000-0000-7000-8000-000000000001")
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gate_answers_map_to_outcomes_and_errors() {
    let w = World::new().await;
    let gate = gate(&w);
    let svc = svc(&w);
    let (key, _) = board_with(&w, AgentPolicy::Review).await;
    let cx = w.fx.agent_cx_as(MAYA, "TH-1", PolicyMode::Direct, None);
    let ask = |answer: Result<GateOutcome, ShellError>| {
        *gate.answer.lock().unwrap() = Some(answer);
        let svc = svc.clone();
        let (cx, key) = (cx.clone(), key.clone());
        async move { svc.add_items(&cx, &key, sticky("x"), none()).await }
    };
    let recorded = ask(Ok(GateOutcome::Recorded("PC-2".parse().unwrap())))
        .await
        .unwrap();
    assert_eq!(recorded.status, AgentEditStatus::Recorded);
    let pending = ask(Ok(GateOutcome::Pending("PC-3".parse().unwrap())))
        .await
        .unwrap();
    assert_eq!(pending.status, AgentEditStatus::Proposed);
    assert!(matches!(
        ask(Ok(GateOutcome::Denied)).await.unwrap_err(),
        BoardsError::Denied(_)
    ));
    assert_eq!(
        ask(Err(ShellError::TooLarge))
            .await
            .unwrap_err()
            .to_string(),
        "invalid input (1 problem(s))"
    );
    let stale = ask(Err(ShellError::Stale {
        current: json!({"conflicts": [{"id": "abcdefghijkl", "expected": "aaaaaaaaaaaa",
            "hash": "bbbbbbbbbbbb", "current": null}]}),
    }))
    .await
    .unwrap_err();
    assert!(
        matches!(&stale, BoardsError::EditConflict(c) if c.len() == 1 && c[0].id == "abcdefghijkl")
    );
    assert_eq!(
        ask(Err(ShellError::Invalid(
            "unregistered proposal kind boards.edit".into()
        )))
        .await
        .unwrap_err(),
        BoardsError::Unavailable
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unbound_gate_fails_closed_for_a_held_write() {
    let w = World::new().await;
    let svc = svc(&w);
    let (key, id) = board_with(&w, AgentPolicy::Review).await;
    let cx = w.fx.agent_cx(MAYA);
    assert_eq!(
        svc.add_items(&cx, &key, sticky("x"), none())
            .await
            .unwrap_err(),
        BoardsError::Unavailable
    );
    assert!(w.items(id).await.is_empty());
    w.stop().await;
}

// ---------------------------------------------------------------- ACL and the agent ceiling

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acl_applies_to_every_tool_restricted_limited_and_viewer() {
    let w = World::new().await;
    let svc = svc(&w);
    // A restricted board of NOOR: MAYA's agent cannot see it.
    let noor = w.fx.cx_of(NOOR).await;
    let hidden =
        w.fx.service
            .create(
                &noor,
                CreateBoard {
                    title: Some("Secret".into()),
                    visibility: Some(BoardVisibility::Restricted),
                    ..CreateBoard::default()
                },
            )
            .await
            .unwrap();
    let cx = w.fx.agent_cx(MAYA);
    assert_eq!(
        svc.add_items(&cx, &hidden.key, sticky("x"), none())
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    assert_eq!(
        svc.get(&cx, &hidden.key).await.unwrap_err(),
        BoardsError::NotFound
    );
    assert_eq!(
        svc.read_items(&cx, &hidden.key, ReadItems::default())
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    assert!(
        !svc.list(&cx, ListBoards::default())
            .await
            .unwrap()
            .items
            .iter()
            .any(|b| b.key == hidden.key)
    );

    // A viewer reads but cannot write.
    let viewed =
        w.fx.service
            .create(
                &noor,
                CreateBoard {
                    title: Some("Read only for all".into()),
                    org_role: Some(BoardRole::Viewer),
                    ..CreateBoard::default()
                },
            )
            .await
            .unwrap();
    assert!(svc.get(&cx, &viewed.key).await.is_ok());
    assert_eq!(
        svc.add_items(&cx, &viewed.key, sticky("x"), none())
            .await
            .unwrap_err(),
        BoardsError::Forbidden
    );

    // A grant limited to one board sees no other.
    let (key_a, id_a) = board_with(&w, AgentPolicy::Direct).await;
    let (key_b, _) = board_with(&w, AgentPolicy::Direct).await;
    let limited = w.fx.agent_cx_limited(MAYA, &[(id_a, key_a.as_str())]);
    assert!(
        svc.add_items(&limited, &key_a, sticky("a"), none())
            .await
            .is_ok()
    );
    assert_eq!(
        svc.add_items(&limited, &key_b, sticky("b"), none())
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    assert_eq!(
        svc.get(&limited, &key_b).await.unwrap_err(),
        BoardsError::NotFound
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_ceiling_has_no_delete_and_a_token_scope_gates_reads() {
    let w = World::new().await;
    let svc = svc(&w);
    let (key, _) = board_with(&w, AgentPolicy::Direct).await;
    let cx = w.fx.agent_cx(MAYA);
    // The REST delete with an agent token is 403 (ADR-0009: no Delete for agents).
    assert_eq!(
        w.fx.service.delete(&cx, &key, None).await.unwrap_err(),
        BoardsError::Forbidden
    );
    // Without a boards scope an agent reads nothing.
    let blind =
        w.fx.agent_cx_as(MAYA, "TH-1", PolicyMode::Direct, Some(&["notes:read"]));
    assert_eq!(
        svc.get(&blind, &key).await.unwrap_err(),
        BoardsError::NotFound
    );
    // Read scope alone does not write.
    let reader =
        w.fx.agent_cx_as(MAYA, "TH-1", PolicyMode::Direct, Some(&["boards:read"]));
    assert!(svc.get(&reader, &key).await.is_ok());
    assert!(
        svc.add_items(&reader, &key, sticky("x"), none())
            .await
            .is_err()
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_kill_switch_stops_every_call() {
    let w = World::new().await;
    let svc = svc(&w);
    let (key, _) = board_with(&w, AgentPolicy::Direct).await;
    w.fx.gate(false).await;
    let cx = w.fx.agent_cx(MAYA);
    assert_eq!(svc.get(&cx, &key).await.unwrap_err(), BoardsError::Disabled);
    assert_eq!(
        svc.add_items(&cx, &key, sticky("x"), none())
            .await
            .unwrap_err(),
        BoardsError::Disabled
    );
    w.stop().await;
}

// ---------------------------------------------------------------- limits and replay

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_31st_batch_in_a_minute_is_rate_limited_and_replays_do_not_count() {
    let w = World::new().await;
    let svc = svc(&w);
    let (key, id) = board_with(&w, AgentPolicy::Direct).await;
    let cx = w.fx.agent_cx(MAYA);
    for n in 0..30 {
        svc.add_items(&cx, &key, sticky(&format!("n{n}")), key_n(n))
            .await
            .unwrap_or_else(|e| panic!("batch {n}: {e:?}"));
    }
    let error = svc
        .add_items(&cx, &key, sticky("one too many"), key_n(30))
        .await
        .unwrap_err();
    assert!(
        matches!(error, BoardsError::RateLimited { retry_after_secs } if (1..=60).contains(&retry_after_secs))
    );
    assert_eq!(
        w.items(id).await.len(),
        30,
        "the refused batch changed nothing"
    );
    // A replay of an earlier call returns its result without counting.
    let replay = svc
        .add_items(&cx, &key, sticky("n3"), key_n(3))
        .await
        .unwrap();
    assert_eq!(replay.status, AgentEditStatus::Applied);
    assert_eq!(w.items(id).await.len(), 30);
    // The window moves on.
    w.fx.clock.advance(jiff::SignedDuration::from_secs(61));
    svc.add_items(&cx, &key, sticky("later"), key_n(31))
        .await
        .unwrap();
    w.stop().await;
}

fn key_n(n: usize) -> AgentWriteOptions {
    key(&format!("call-{n}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeated_call_returns_the_first_result_and_a_changed_one_is_refused() {
    let w = World::new().await;
    let svc = svc(&w);
    let (key_ref, id) = board_with(&w, AgentPolicy::Direct).await;
    let cx = w.fx.agent_cx(MAYA);
    let first = svc
        .add_items(&cx, &key_ref, sticky("once"), key("k-1"))
        .await
        .unwrap();
    let second = svc
        .add_items(&cx, &key_ref, sticky("once"), key("k-1"))
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(w.items(id).await.len(), 1, "applied once");
    assert_eq!(w.edits(id).await, 1);
    assert_eq!(
        svc.add_items(&cx, &key_ref, sticky("different"), key("k-1"))
            .await
            .unwrap_err(),
        BoardsError::IdempotencyKeyReused
    );
    // A gated call is replayed from the ledger too: the gate sees it once.
    let gate = gate(&w);
    let (held, _) = board_with(&w, AgentPolicy::Review).await;
    let a = svc
        .add_items(&cx, &held, sticky("hold"), key("k-2"))
        .await
        .unwrap();
    let b = svc
        .add_items(&cx, &held, sticky("hold"), key("k-2"))
        .await
        .unwrap();
    assert_eq!(a, b);
    assert_eq!(gate.drafts.lock().unwrap().len(), 1);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_batches_are_refused_before_anything_happens() {
    let w = World::new().await;
    let svc = svc(&w);
    let gate = gate(&w);
    let (key_ref, id) = board_with(&w, AgentPolicy::Direct).await;
    let cx = w.fx.agent_cx(MAYA);
    // An update without `expect` is 428 (ADR-0004).
    let seeded = svc
        .add_items(&cx, &key_ref, sticky("seed"), none())
        .await
        .unwrap();
    let item = &seeded.added[0].id;
    assert_eq!(
        svc.update_items(
            &cx,
            &key_ref,
            update(json!({"patches": [{"id": item, "text": "new"}]})),
            none()
        )
        .await
        .unwrap_err(),
        BoardsError::PreconditionRequired
    );
    // More than 20 items.
    let many: Vec<Value> = (0..21)
        .map(|n| json!({"t": "sticky", "x": f64::from(n) * 10.0, "y": 0.0, "text": "x"}))
        .collect();
    assert!(matches!(
        svc.add_items(&cx, &key_ref, batch(json!({"items": many})), none())
            .await
            .unwrap_err(),
        BoardsError::Invalid(_)
    ));
    // A confidence out of range.
    assert!(matches!(
        svc.add_items(
            &cx,
            &key_ref,
            sticky("x"),
            AgentWriteOptions {
                idempotency_key: None,
                confidence: Some(1.5)
            }
        )
        .await
        .unwrap_err(),
        BoardsError::Invalid(_)
    ));
    assert_eq!(w.items(id).await.len(), 1);
    assert!(gate.drafts.lock().unwrap().is_empty());
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_at_48kb_fits_the_64kb_proposal_payload() {
    let w = World::new().await;
    let svc = svc(&w);
    let gate = gate(&w);
    let (key_ref, _) = board_with(&w, AgentPolicy::Review).await;
    let cx = w.fx.agent_cx(MAYA);
    // 20 items, about 2,300 characters each: near the 48 KB cap.
    let items: Vec<Value> = (0..20)
        .map(|n| {
            json!({"t": "text", "x": f64::from(n) * 10.0, "y": 0.0, "text": "q".repeat(2300),
                   "id": format!("tmp:{n}")})
        })
        .collect();
    let big = batch(json!({"items": items, "reason": "r".repeat(1500)}));
    let size = serde_json::to_vec(&big).unwrap().len();
    assert!(size > 44 * 1024 && size <= 48 * 1024, "{size}");
    let outcome = svc.add_items(&cx, &key_ref, big, none()).await.unwrap();
    assert_eq!(outcome.status, AgentEditStatus::Proposed);
    let draft = gate.drafts.lock().unwrap().last().cloned().unwrap();
    let payload = serde_json::to_vec(&draft.payload).unwrap().len();
    assert!(payload < 64 * 1024, "{payload}");
    // One byte over the batch cap is refused up front.
    let too_big: Vec<Value> = (0..20)
        .map(|n| json!({"t": "text", "x": f64::from(n) * 10.0, "y": 0.0, "text": "q".repeat(2500)}))
        .collect();
    assert!(matches!(
        svc.add_items(&cx, &key_ref, batch(json!({"items": too_big})), none())
            .await
            .unwrap_err(),
        BoardsError::Invalid(_)
    ));
    w.stop().await;
}

// ---------------------------------------------------------------- create_board

fn first_items() -> AgentBatch {
    batch(json!({"items": [
        {"id": "tmp:f", "t": "frame", "x": 0.0, "y": 0.0, "w": 600.0, "h": 400.0, "d": {"title": "Start"}},
        {"t": "sticky", "p": "tmp:f", "x": 20.0, "y": 20.0, "text": "First"},
    ]}))
}

async fn board_count(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM boards.board")
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_board_follows_the_token_policy_and_restricts_the_board_to_the_person() {
    let w = World::new().await;
    let svc = svc(&w);
    let gate = gate(&w);
    let input = || CreateAgentBoard {
        title: Some("Roadmap".into()),
        items: Some(first_items()),
        reason: Some("planning".into()),
        ..CreateAgentBoard::default()
    };

    // direct: created, owned by the person, restricted, with its first items.
    let cx = w.fx.agent_cx_as(MAYA, "TH-1", PolicyMode::Direct, None);
    let before = board_count(&w).await;
    let made = svc.create_board(&cx, input(), key("c-1")).await.unwrap();
    assert_eq!(made.status, AgentEditStatus::Applied);
    let reference = made.reference.clone().unwrap();
    assert_eq!(made.added.len(), 2);
    assert_eq!(board_count(&w).await, before + 1);
    let maya = w.fx.cx_of(MAYA).await;
    let record = w.fx.service.get(&maya, &reference).await.unwrap();
    assert_eq!(record.owner_id, user(MAYA));
    assert_eq!(record.visibility, BoardVisibility::Restricted);
    assert_eq!(record.source.as_ref().unwrap()["kind"], "agent");
    assert_eq!(record.source.as_ref().unwrap()["ref"], "TH-1");
    let id = record.id.as_uuid();
    let items = w.items(id).await;
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|i| i.by.as_deref() == Some("agent:TH-1")));
    let sticky = items.iter().find(|i| i.t == "sticky").unwrap();
    assert_eq!(
        sticky.p.as_deref(),
        Some(items.iter().find(|i| i.t == "frame").unwrap().id.as_str())
    );
    assert_eq!(
        made.added.iter().find(|a| a.id == sticky.id).unwrap().hash,
        wrapt_boards_api::item_hash(sticky)
    );
    // Other people do not see it until shared.
    let noor = w.fx.cx_of(NOOR).await;
    assert_eq!(
        w.fx.service.get(&noor, &reference).await.unwrap_err(),
        BoardsError::NotFound
    );
    // A repeated call finds the same board.
    let again = svc.create_board(&cx, input(), key("c-1")).await.unwrap();
    assert_eq!(again, made);
    assert_eq!(board_count(&w).await, before + 1);

    // direct_above, review and record_only go to the gate and create nothing.
    for (token, answer, status) in [
        (
            PolicyMode::Review,
            GateOutcome::Proposed("PC-4".parse().unwrap()),
            AgentEditStatus::Proposed,
        ),
        (
            PolicyMode::DirectAbove {
                min_confidence: Confidence::from_f64(0.9).unwrap(),
            },
            GateOutcome::Proposed("PC-5".parse().unwrap()),
            AgentEditStatus::Proposed,
        ),
        (
            PolicyMode::RecordOnly,
            GateOutcome::Recorded("PC-6".parse().unwrap()),
            AgentEditStatus::Recorded,
        ),
    ] {
        let cx = w.fx.agent_cx_as(MAYA, "TH-1", token, None);
        *gate.answer.lock().unwrap() = Some(Ok(answer));
        let count = board_count(&w).await;
        let done = svc.create_board(&cx, input(), none()).await.unwrap();
        assert_eq!(done.status, status, "{}", mode_name(token));
        assert!(done.reference.is_none());
        assert_eq!(
            board_count(&w).await,
            count,
            "{}: nothing created",
            mode_name(token)
        );
        let draft = gate.drafts.lock().unwrap().last().cloned().unwrap();
        assert_eq!(draft.kind, "boards.create");
        assert!(draft.target_ref.is_none());
        assert_eq!(draft.payload["title"], "Roadmap");
        assert_eq!(draft.payload["items"]["items"].as_array().unwrap().len(), 2);
        let acl = draft.acl.unwrap();
        assert_eq!(acl.visibility, wrapt_authz::Visibility::Restricted);
        assert_eq!(acl.acl_principals, vec![user(MAYA).as_uuid()]);
    }

    // deny: refused, the gate never asked.
    let drafts = gate.drafts.lock().unwrap().len();
    let cx = w.fx.agent_cx_as(MAYA, "TH-1", PolicyMode::Deny, None);
    let count = board_count(&w).await;
    assert!(denied_with(
        &svc.create_board(&cx, input(), none()).await.unwrap_err(),
        "deny"
    ));
    assert_eq!(gate.drafts.lock().unwrap().len(), drafts);
    assert_eq!(board_count(&w).await, count);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_board_from_a_template_and_a_person_gets_an_org_board() {
    let w = World::new().await;
    let svc = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    let made = svc
        .create_board(
            &cx,
            CreateAgentBoard {
                template: Some("retro".into()),
                items: Some(sticky("extra")),
                ..CreateAgentBoard::default()
            },
            none(),
        )
        .await
        .unwrap();
    let maya = w.fx.cx_of(MAYA).await;
    let record =
        w.fx.service
            .get(&maya, made.reference.as_ref().unwrap())
            .await
            .unwrap();
    assert!(
        w.items(record.id.as_uuid()).await.len() > 1,
        "the template's items came too"
    );
    assert_eq!(made.added.len(), 1);
    assert!(matches!(
        svc.create_board(
            &cx,
            CreateAgentBoard {
                template: Some("no-such-template".into()),
                ..CreateAgentBoard::default()
            },
            none()
        )
        .await
        .unwrap_err(),
        BoardsError::Invalid(_)
    ));
    // A person (a session) is not restricted.
    let person = svc
        .create_board(&maya, CreateAgentBoard::default(), none())
        .await
        .unwrap();
    let record =
        w.fx.service
            .get(&maya, person.reference.as_ref().unwrap())
            .await
            .unwrap();
    assert_eq!(record.visibility, BoardVisibility::Org);
    w.stop().await;
}

// ---------------------------------------------------------------- reads and writes

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_stamps_the_board_emits_its_event_and_is_read_at_once() {
    let w = World::new().await;
    let svc = svc(&w);
    let (key_ref, id) = board_with(&w, AgentPolicy::Direct).await;
    let cx = w.fx.agent_cx(MAYA);
    w.fx.clock.advance(jiff::SignedDuration::from_secs(90));
    let done = svc
        .add_items(
            &cx,
            &key_ref,
            batch(json!({"items": [
                {"id": "tmp:a", "t": "sticky", "x": 0.0, "y": 0.0, "text": "Alpha"},
                {"id": "tmp:b", "t": "sticky", "x": 300.0, "y": 0.0, "text": "Beta"},
            ]})),
            none(),
        )
        .await
        .unwrap();
    // Read-your-writes, and the projection ran (the item count moved).
    let outline = svc.get(&cx, &key_ref).await.unwrap();
    assert_eq!(outline.counts["sticky"], 2);
    assert_eq!(outline.board.item_count, 2);
    assert_eq!(outline.board.updated_at, w.fx.clock.now());
    assert_eq!(outline.board.updated_by, user(MAYA));
    assert_eq!(outline.doc_seq, done.doc_seq.unwrap());
    let events = w.fx.events_of("boards.board.agent_edited").await;
    assert_eq!(events.len(), 1);
    let payload = &events[0]["payload"];
    assert_eq!(payload["kind"], "add");
    assert_eq!(payload["added"], 2);
    assert_eq!(payload["source_ref"], "TH-1");
    assert_eq!(payload["edit_id"], done.revert_token.clone().unwrap());
    assert!(
        payload.to_string().find("Alpha").is_none(),
        "no item content in the event"
    );
    let updated_via: Value =
        sqlx::query_scalar("SELECT updated_via FROM boards.board WHERE id = $1")
            .bind(id)
            .fetch_one(w.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(updated_via["type"], "agent");
    // A replay emits nothing more.
    svc.add_items(&cx, &key_ref, sticky("one"), key("e-1"))
        .await
        .unwrap();
    svc.add_items(&cx, &key_ref, sticky("one"), key("e-1"))
        .await
        .unwrap();
    assert_eq!(w.fx.events_of("boards.board.agent_edited").await.len(), 2);
    w.stop().await;
}

async fn seeded(w: &World) -> (String, Uuid, Vec<String>) {
    let (key_ref, id) = board_with(w, AgentPolicy::Direct).await;
    let svc = svc(w);
    let cx = w.fx.agent_cx(MAYA);
    let done = svc
        .add_items(
            &cx,
            &key_ref,
            batch(json!({"items": [
                {"id": "tmp:f1", "t": "frame", "x": 0.0, "y": 0.0, "w": 600.0, "h": 400.0, "d": {"title": "Went well"}},
                {"id": "tmp:f2", "t": "frame", "x": 800.0, "y": 0.0, "w": 600.0, "h": 400.0, "d": {"title": "To improve"}},
                {"id": "tmp:a", "t": "sticky", "p": "tmp:f1", "x": 10.0, "y": 10.0, "text": "Fast reviews"},
                {"id": "tmp:b", "t": "sticky", "p": "tmp:f1", "x": 10.0, "y": 150.0, "text": "Pairing"},
                {"id": "tmp:c", "t": "sticky", "p": "tmp:f2", "x": 10.0, "y": 10.0, "text": "Slow builds"},
                {"t": "connector", "c": {"a": {"i": "tmp:a"}, "b": {"i": "tmp:b"}}},
            ]})),
            none(),
        )
        .await
        .unwrap();
    let ids = done.added.iter().map(|a| a.id.clone()).collect();
    (key_ref, id, ids)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_read_paths_select_by_ids_frame_region_type_and_text() {
    let w = World::new().await;
    let svc = svc(&w);
    let (key_ref, _, ids) = seeded(&w).await;
    let cx = w.fx.agent_cx(MAYA);
    let read = |q: Value| {
        let svc = svc.clone();
        let (cx, key_ref) = (cx.clone(), key_ref.clone());
        async move {
            svc.read_items(&cx, &key_ref, serde_json::from_value(q).unwrap())
                .await
                .unwrap()
        }
    };
    let outline = svc.get(&cx, &key_ref).await.unwrap();
    assert_eq!(outline.frames.len(), 2);
    assert_eq!(outline.frames[0].title.as_deref(), Some("Went well"));
    assert_eq!(outline.frames[0].counts["sticky"], 2);
    assert_eq!(outline.frames[1].counts["sticky"], 1);
    assert_eq!(outline.loose["connector"], 1);
    assert_eq!(outline.board.my_role, Some(BoardRole::Owner));

    let by_ids = read(json!({"ids": [ids[2].clone(), ids[4].clone()]})).await;
    assert_eq!(by_ids.items.len(), 2);
    assert!(
        by_ids
            .items
            .iter()
            .all(|v| v.hash == wrapt_boards_api::item_hash(&v.item))
    );
    let in_frame = read(json!({"frame": ids[0].clone()})).await;
    assert_eq!(in_frame.items.len(), 2);
    let by_type = read(json!({"types": ["frame"]})).await;
    assert_eq!(by_type.items.len(), 2);
    let by_text = read(json!({"q": "slow"})).await;
    assert_eq!(by_text.items.len(), 1);
    assert_eq!(by_text.items[0].item.text.as_deref(), Some("Slow builds"));
    let region = read(
        json!({"region": {"x": 790.0, "y": 0.0, "w": 700.0, "h": 300.0}, "types": ["sticky"]}),
    )
    .await;
    assert_eq!(region.items.len(), 1);
    let with_connectors = read(json!({"ids": [ids[2].clone()], "include_connectors": true})).await;
    assert_eq!(with_connectors.items.len(), 2);
    let md = read(json!({"format": "markdown"})).await;
    let text = md.markdown.unwrap();
    assert!(text.contains("## Went well"));
    assert!(text.contains("Fast reviews"));
    assert!(md.items.is_empty());
    assert_eq!(
        svc.read_items(
            &cx,
            &key_ref,
            ReadItems {
                format: ReadFormat::Json,
                frame: Some("nosuchframe1".into()),
                ..ReadItems::default()
            }
        )
        .await
        .unwrap_err()
        .to_string(),
        "invalid input (1 problem(s))"
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_is_capped_at_24k_characters_and_continue_returns_the_rest() {
    let w = World::new().await;
    let svc = svc(&w);
    let (key_ref, _) = board_with(&w, AgentPolicy::Direct).await;
    let cx = w.fx.agent_cx(MAYA);
    for round in 0..3 {
        let items: Vec<Value> = (0..20)
            .map(|n| {
                json!({"t": "text", "x": f64::from(n) * 10.0, "y": f64::from(round) * 100.0,
                            "text": "w".repeat(1200)})
            })
            .collect();
        svc.add_items(&cx, &key_ref, batch(json!({"items": items})), none())
            .await
            .unwrap();
    }
    let mut total = 0;
    let mut cursor = None;
    let mut pages = 0;
    loop {
        let page = svc
            .read_items(
                &cx,
                &key_ref,
                ReadItems {
                    cursor: cursor.clone(),
                    ..ReadItems::default()
                },
            )
            .await
            .unwrap();
        let size: usize = page
            .items
            .iter()
            .map(|v| serde_json::to_string(v).unwrap().chars().count())
            .sum();
        assert!(size <= 24_000, "{size}");
        total += page.items.len();
        pages += 1;
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
        assert!(pages < 10);
    }
    assert_eq!(total, 60);
    assert!(pages >= 3);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_items_needs_a_fresh_expect_and_a_stale_one_changes_nothing() {
    let w = World::new().await;
    let svc = svc(&w);
    let (key_ref, id, ids) = seeded(&w).await;
    let cx = w.fx.agent_cx(MAYA);
    let page = svc
        .read_items(
            &cx,
            &key_ref,
            serde_json::from_value(json!({"ids": [ids[2].clone(), ids[3].clone()]})).unwrap(),
        )
        .await
        .unwrap();
    let a = page.items.iter().find(|v| v.item.id == ids[2]).unwrap();
    let b = page.items.iter().find(|v| v.item.id == ids[3]).unwrap();
    // A person edits `b` meanwhile.
    let maya = w.fx.cx_of(MAYA).await;
    w.docs
        .apply_ops_as_caller(
            id,
            vec![wrapt_boards::ItemOp::Set {
                id: ids[3].clone(),
                set: json!({"text": "Pairing, edited"})
                    .as_object()
                    .unwrap()
                    .clone(),
                unset: vec![],
            }],
            &maya,
        )
        .await
        .unwrap();
    let error = svc
        .update_items(
            &cx,
            &key_ref,
            update(json!({"patches": [
                {"id": ids[2], "expect": a.hash, "text": "Fast reviews!"},
                {"id": ids[3], "expect": b.hash, "text": "Pairing!"},
            ]})),
            none(),
        )
        .await
        .unwrap_err();
    let BoardsError::EditConflict(conflicts) = error else {
        panic!("a conflict, got {error:?}");
    };
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].id, ids[3]);
    let items = w.items(id).await;
    assert_eq!(
        items
            .iter()
            .find(|i| i.id == ids[2])
            .unwrap()
            .text
            .as_deref(),
        Some("Fast reviews"),
        "all or nothing"
    );
    w.stop().await;
}

// ---------------------------------------------------------------- revert

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_is_the_agents_own_or_a_persons_and_replays() {
    let w = World::new().await;
    let svc = svc(&w);
    let (key_ref, id) = board_with(&w, AgentPolicy::Direct).await;
    let cx = w.fx.agent_cx(MAYA);
    let done = svc
        .add_items(&cx, &key_ref, sticky("mine"), none())
        .await
        .unwrap();
    let token = done.revert_token.clone().unwrap();
    // Another agent (another source) cannot undo it.
    let other = w.fx.agent_cx_as(MAYA, "TH-2", PolicyMode::Direct, None);
    assert!(
        svc.revert_edit(&other, &key_ref, &token, none())
            .await
            .is_err()
    );
    assert_eq!(w.items(id).await.len(), 1);
    // A token that is not a uuid, or an edit of another board, is refused.
    assert!(matches!(
        svc.revert_edit(&cx, &key_ref, "nope", none())
            .await
            .unwrap_err(),
        BoardsError::Invalid(_)
    ));
    let (other_key, _) = board_with(&w, AgentPolicy::Direct).await;
    assert_eq!(
        svc.revert_edit(&cx, &other_key, &token, none())
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    // The agent undoes its own batch; the replay returns the same result.
    let undone = svc
        .revert_edit(&cx, &key_ref, &token, key("r-1"))
        .await
        .unwrap();
    assert_eq!(undone.removed.len(), 1);
    assert!(w.items(id).await.is_empty());
    let replay = svc
        .revert_edit(&cx, &key_ref, &token, key("r-1"))
        .await
        .unwrap();
    assert_eq!(replay, undone);
    let events = w.fx.events_of("boards.board.agent_edited").await;
    assert_eq!(events.last().unwrap()["payload"]["kind"], "revert");
    // A second undo with a new key says so.
    let twice = svc
        .revert_edit(&cx, &key_ref, &token, key("r-2"))
        .await
        .unwrap();
    assert!(twice.already_reverted);

    // A person undoes any batch (their own context, no agent).
    let maya = w.fx.cx_of(MAYA).await;
    let again = svc
        .add_items(&cx, &key_ref, sticky("second"), none())
        .await
        .unwrap();
    let by_person = svc
        .revert_edit(&maya, &key_ref, &again.revert_token.unwrap(), none())
        .await
        .unwrap();
    assert_eq!(by_person.removed.len(), 1);

    // record_only records and changes nothing; deny refuses; a read-only board refuses.
    let third = svc
        .add_items(&cx, &key_ref, sticky("third"), none())
        .await
        .unwrap();
    let token = third.revert_token.unwrap();
    let recorder = w.fx.agent_cx_as(MAYA, "TH-1", PolicyMode::RecordOnly, None);
    let recorded = svc
        .revert_edit(&recorder, &key_ref, &token, key("r-3"))
        .await
        .unwrap();
    assert_eq!(recorded.status, AgentEditStatus::Recorded);
    assert_eq!(w.items(id).await.len(), 1);
    let denier = w.fx.agent_cx_as(MAYA, "TH-1", PolicyMode::Deny, None);
    assert!(denied_with(
        &svc.revert_edit(&denier, &key_ref, &token, none())
            .await
            .unwrap_err(),
        "deny"
    ));
    let cx_owner = w.fx.cx_of(MAYA).await;
    w.fx.service
        .update(
            &cx_owner,
            &key_ref,
            BoardPatch {
                agent_policy: Some(AgentPolicy::ReadOnly),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(denied_with(
        &svc.revert_edit(&cx, &key_ref, &token, none())
            .await
            .unwrap_err(),
        "agent_read_only"
    ));
    let _ = (ADMIN, OTHER);
    w.stop().await;
}

/// A board creation takes a slot of the source's write limit, with or without first
/// items, and a repeated call counts once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn board_creations_count_against_the_write_rate_limit_once() {
    let w = World::new().await;
    let svc = svc(&w);
    let cx = w.fx.agent_cx_as(MAYA, "TH-1", PolicyMode::Direct, None);
    let create = |n: usize, items: bool| CreateAgentBoard {
        title: Some(format!("Board {n}")),
        items: items.then(first_items),
        ..CreateAgentBoard::default()
    };
    let before = board_count(&w).await;
    // Half with items, half empty: each is one batch. A replayed call is not another.
    for n in 0..30 {
        svc.create_board(&cx, create(n, n % 2 == 0), key_n(n))
            .await
            .unwrap_or_else(|e| panic!("creation {n}: {e:?}"));
    }
    svc.create_board(&cx, create(3, false), key_n(3))
        .await
        .unwrap();
    assert_eq!(board_count(&w).await, before + 30);
    let error = svc
        .create_board(&cx, create(30, true), key_n(30))
        .await
        .unwrap_err();
    assert!(
        matches!(error, BoardsError::RateLimited { .. }),
        "{error:?}"
    );
    assert_eq!(
        board_count(&w).await,
        before + 30,
        "the refused creation made no board"
    );
    // The creations are shared with the other writes of the source.
    let (key_ref, _) = board_with(&w, AgentPolicy::Direct).await;
    assert!(matches!(
        svc.add_items(&cx, &key_ref, sticky("one too many"), key_n(99))
            .await
            .unwrap_err(),
        BoardsError::RateLimited { .. }
    ));
    w.stop().await;
}
