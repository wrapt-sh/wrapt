//! The layout helpers of agent access (BD7c2 T6, ADR-0103 "As built (BD7c2)"):
//! `boards.arrange_items`, `boards.place_item` and `boards.fit_frame` on the real leader runtime:
//! positions, policy, hashes, idempotent replay, the review proposal and the revert.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_boards::{BoardDocs as _, LateEditHandler};
use wrapt_boards_api::{
    AddedItem, AgentBatch, AgentEditStatus, AgentPolicy, AgentWriteOptions, ArrangeItems,
    BoardItem, BoardPatch, BoardsAgent, BoardsError, FitFrame, PlaceItem,
};
use wrapt_core::principal::PolicyMode;
use wrapt_core::refs::Ref;
use wrapt_shell_api::{
    ApplyCall, ApplyError, ApplyHandler, Attempt, ProposalClass, ProposalId, ProposalState,
    ProposalView, Target,
};

use crate::agent_actor::World;
use crate::support::FakeGate;

const MAYA: u128 = 2;
const NOOR: u128 = 3;

fn svc(w: &World) -> Arc<dyn BoardsAgent> {
    wrapt_boards::boards_agent(w.fx.deps.clone())
}

fn key(k: &str) -> AgentWriteOptions {
    AgentWriteOptions {
        idempotency_key: Some(k.to_owned()),
        confidence: None,
    }
}

fn arrange_args(v: Value) -> ArrangeItems {
    serde_json::from_value(v).unwrap()
}

fn place_args(v: Value) -> PlaceItem {
    serde_json::from_value(v).unwrap()
}

fn fit_args(v: Value) -> FitFrame {
    serde_json::from_value(v).unwrap()
}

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

async fn add(w: &World, board: &str, items: Value) -> Vec<AddedItem> {
    let batch: AgentBatch = serde_json::from_value(json!({ "items": items })).unwrap();
    svc(w)
        .add_items(
            &w.fx.agent_cx(MAYA),
            board,
            batch,
            AgentWriteOptions::default(),
        )
        .await
        .unwrap()
        .added
}

/// Three stickies A (100x50 at 300,200), B (200x80 at 120,260), C (100x100 at 700,50): the
/// bounding box starts at (120, 50).
async fn three(w: &World, board: &str) -> Vec<AddedItem> {
    add(
        w,
        board,
        json!([
            {"t": "sticky", "x": 300.0, "y": 200.0, "w": 100.0, "h": 50.0, "text": "A"},
            {"t": "sticky", "x": 120.0, "y": 260.0, "w": 200.0, "h": 80.0, "text": "B"},
            {"t": "sticky", "x": 700.0, "y": 50.0, "w": 100.0, "h": 100.0, "text": "C"},
        ]),
    )
    .await
}

fn refs(items: &[AddedItem]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|i| json!({"id": i.id, "expect": i.hash}))
            .collect(),
    )
}

async fn item(w: &World, board: Uuid, id: &str) -> BoardItem {
    w.items(board)
        .await
        .into_iter()
        .find(|i| i.id == id)
        .unwrap()
}

async fn at(w: &World, board: Uuid, id: &str) -> (f64, f64) {
    let i = item(w, board, id).await;
    (i.x, i.y)
}

async fn hash_of(w: &World, board: &str, id: &str) -> String {
    let page = svc(w)
        .read_items(
            &w.fx.agent_cx(MAYA),
            board,
            serde_json::from_value(json!({"ids": [id]})).unwrap(),
        )
        .await
        .unwrap();
    page.items[0].hash.clone()
}

async fn person_sets(w: &World, board: Uuid, id: &str, set: Value) {
    let maya = w.fx.cx_of(MAYA).await;
    w.docs
        .apply_ops_as_caller(
            board,
            vec![wrapt_boards::ItemOp::Set {
                id: id.to_owned(),
                set: set.as_object().unwrap().clone(),
                unset: vec![],
            }],
            &maya,
        )
        .await
        .unwrap();
}

async fn versions(w: &World, board: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM boards.version WHERE board_id = $1")
        .bind(board)
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap()
}

// ---------------------------------------------------------------- arrange

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arrange_lays_items_out_in_the_given_order_from_the_top_left_of_their_box() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    let s = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    let a = three(&w, &k).await;
    // A grid of two columns: cells of the largest item (200x100) with a gap of 10.
    let done = s
        .arrange_items(
            &cx,
            &k,
            arrange_args(json!({"items": refs(&a), "layout": {"grid": {"cols": 2, "gap": 10}}})),
            key("g"),
        )
        .await
        .unwrap();
    assert_eq!(done.status, AgentEditStatus::Applied);
    assert_eq!(done.changed.len(), 3);
    assert!(done.revert_token.is_some() && done.skipped.is_empty());
    assert_eq!(at(&w, id, &a[0].id).await, (120.0, 50.0));
    assert_eq!(at(&w, id, &a[1].id).await, (330.0, 50.0));
    assert_eq!(at(&w, id, &a[2].id).await, (120.0, 160.0));
    // The result hashes are the items' current hashes (usable as expect).
    for c in &done.changed {
        assert_eq!(c.hash, hash_of(&w, &k, &c.id).await);
    }
    // A column keeps each item's own height; the order is the order given.
    let rev = [a[2].clone(), a[0].clone(), a[1].clone()];
    let refs_now = |ids: &[AddedItem]| {
        let mut v = Vec::new();
        for i in ids {
            v.push(i.id.clone());
        }
        v
    };
    let mut fresh = Vec::new();
    for id_ in refs_now(&rev) {
        fresh.push(json!({"id": id_, "expect": hash_of(&w, &k, &id_).await}));
    }
    s.arrange_items(
        &cx,
        &k,
        arrange_args(json!({"items": fresh, "layout": {"column": {"gap": 10}}})),
        key("c"),
    )
    .await
    .unwrap();
    // The box of C (120,160) / A (330,50) / B (120,50) now starts at (120, 50).
    assert_eq!(at(&w, id, &a[2].id).await, (120.0, 50.0));
    assert_eq!(at(&w, id, &a[0].id).await, (120.0, 160.0));
    assert_eq!(at(&w, id, &a[1].id).await, (120.0, 220.0));
    // A row.
    let mut fresh = Vec::new();
    for i in &a {
        fresh.push(json!({"id": i.id, "expect": hash_of(&w, &k, &i.id).await}));
    }
    s.arrange_items(
        &cx,
        &k,
        arrange_args(json!({"items": fresh, "layout": {"row": {"gap": 10}}})),
        key("r"),
    )
    .await
    .unwrap();
    // The box starts at (120, 50): A is 100 wide, B 200.
    assert_eq!(at(&w, id, &a[0].id).await, (120.0, 50.0));
    assert_eq!(at(&w, id, &a[1].id).await, (230.0, 50.0));
    assert_eq!(at(&w, id, &a[2].id).await, (440.0, 50.0));
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arrange_skips_locked_items_and_reports_them() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    let s = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    let a = three(&w, &k).await;
    person_sets(&w, id, &a[1].id, json!({"lock": true})).await;
    let mut list = Vec::new();
    for i in &a {
        list.push(json!({"id": i.id, "expect": hash_of(&w, &k, &i.id).await}));
    }
    let done = s
        .arrange_items(
            &cx,
            &k,
            arrange_args(json!({"items": list, "layout": {"row": {"gap": 0}}})),
            key("l"),
        )
        .await
        .unwrap();
    assert_eq!(done.skipped, vec![a[1].id.clone()]);
    assert_eq!(done.changed.len(), 2);
    assert_eq!(
        at(&w, id, &a[1].id).await,
        (120.0, 260.0),
        "locked: untouched"
    );
    // The box of the two others starts at (300, 50).
    assert_eq!(at(&w, id, &a[0].id).await, (300.0, 50.0));
    assert_eq!(at(&w, id, &a[2].id).await, (400.0, 50.0));
    // Every item locked: nothing changes, nothing to revert, all reported.
    for i in [&a[0], &a[2]] {
        person_sets(&w, id, &i.id, json!({"lock": true})).await;
    }
    let mut list = Vec::new();
    for i in &a {
        list.push(json!({"id": i.id, "expect": hash_of(&w, &k, &i.id).await}));
    }
    let seq = w.docs.load_items(id).await.unwrap().len();
    let none = s
        .arrange_items(
            &cx,
            &k,
            arrange_args(json!({"items": list, "layout": {"column": {}}})),
            key("all"),
        )
        .await
        .unwrap();
    assert_eq!(none.skipped.len(), 3);
    assert!(none.changed.is_empty() && none.revert_token.is_none());
    assert_eq!(w.docs.load_items(id).await.unwrap().len(), seq);
    w.stop().await;
}

// ---------------------------------------------------------------- place

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn place_puts_an_item_on_each_side_and_moves_clear_of_overlaps() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    let s = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    let a = three(&w, &k).await;
    // B is 200x80 at (120, 260); A is 100x50.
    for (side, expected) in [
        ("right", (330.0, 260.0)),
        ("left", (10.0, 260.0)),
        ("above", (120.0, 200.0)),
        ("below", (120.0, 350.0)),
    ] {
        s.place_item(
            &cx,
            &k,
            place_args(json!({
                "item": {"id": a[0].id, "expect": hash_of(&w, &k, &a[0].id).await},
                "near": a[1].id, "side": side, "gap": 10
            })),
            key(&format!("p-{side}")),
        )
        .await
        .unwrap_or_else(|e| panic!("{side}: {e:?}"));
        assert_eq!(at(&w, id, &a[0].id).await, expected, "{side}");
    }
    // A blocker where the item would land: it moves on past it.
    let blocker = add(
        &w,
        &k,
        json!([{"t": "sticky", "x": 330.0, "y": 260.0, "w": 100.0, "h": 100.0, "text": "D"}]),
    )
    .await;
    let done = s
        .place_item(
            &cx,
            &k,
            place_args(json!({
                "item": {"id": a[0].id, "expect": hash_of(&w, &k, &a[0].id).await},
                "near": a[1].id, "side": "right", "gap": 10
            })),
            key("p-clear"),
        )
        .await
        .unwrap();
    assert_eq!(done.changed.len(), 1);
    assert_eq!(at(&w, id, &a[0].id).await, (440.0, 260.0));
    assert_eq!(at(&w, id, &blocker[0].id).await, (330.0, 260.0));
    // A locked item is refused.
    person_sets(&w, id, &a[2].id, json!({"lock": true})).await;
    let error = s
        .place_item(
            &cx,
            &k,
            place_args(json!({
                "item": {"id": a[2].id, "expect": hash_of(&w, &k, &a[2].id).await},
                "near": a[1].id, "side": "above"
            })),
            key("p-lock"),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    w.stop().await;
}

// ---------------------------------------------------------------- fit_frame

async fn framed(w: &World, board: &str) -> Vec<AddedItem> {
    add(
        w,
        board,
        json!([
            {"id": "tmp:f", "t": "frame", "x": 1000.0, "y": 1000.0, "w": 600.0, "h": 400.0, "d": {"title": "Ideas"}},
            {"t": "sticky", "p": "tmp:f", "x": 50.0, "y": 60.0, "w": 100.0, "h": 100.0, "text": "K1"},
            {"t": "sticky", "p": "tmp:f", "x": 300.0, "y": 200.0, "w": 150.0, "h": 80.0, "text": "K2"},
        ]),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fit_frame_fits_rebases_children_and_revert_restores_both() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    let s = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    let f = framed(&w, &k).await;
    let before = w.items(id).await;
    let done = s
        .fit_frame(
            &cx,
            &k,
            fit_args(json!({
                "frame": {"id": f[0].id, "expect": f[0].hash},
                "children": refs(&f[1..]),
                "padding": 20
            })),
            key("fit"),
        )
        .await
        .unwrap();
    assert_eq!(done.changed.len(), 3, "the frame and both children");
    // World boxes: K1 (1050,1060)-(1150,1160), K2 (1300,1200)-(1450,1280).
    let frame = item(&w, id, &f[0].id).await;
    assert_eq!(
        (frame.x, frame.y, frame.w, frame.h),
        (1030.0, 1040.0, 440.0, 260.0)
    );
    assert_eq!(at(&w, id, &f[1].id).await, (20.0, 20.0));
    assert_eq!(at(&w, id, &f[2].id).await, (270.0, 160.0));
    // The world positions did not move.
    for (child, world) in [(&f[1], (1050.0, 1060.0)), (&f[2], (1300.0, 1200.0))] {
        let c = item(&w, id, &child.id).await;
        assert_eq!((c.x + frame.x, c.y + frame.y), world);
        assert_eq!(c.p.as_deref(), Some(f[0].id.as_str()));
    }
    // Revert restores the frame and the children.
    let undone = s
        .revert_edit(&cx, &k, done.revert_token.as_deref().unwrap(), key("undo"))
        .await
        .unwrap();
    assert_eq!(undone.restored.len(), 3, "{undone:?}");
    assert!(undone.conflicts.is_empty());
    let after = w.items(id).await;
    for was in &before {
        let now = after.iter().find(|i| i.id == was.id).unwrap();
        assert_eq!(
            (now.x, now.y, now.w, now.h),
            (was.x, was.y, was.w, was.h),
            "{}",
            was.id
        );
    }
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fit_frame_refuses_what_it_cannot_rebase_before_changing_anything() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    let s = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    let f = framed(&w, &k).await;
    let before = w.items(id).await;
    let call = |children: Value| {
        fit_args(json!({"frame": {"id": f[0].id, "expect": f[0].hash}, "children": children}))
    };
    // No children.
    let error = s
        .fit_frame(&cx, &k, call(json!([])), key("n"))
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    // A child of the frame that the call does not list.
    let error = s
        .fit_frame(&cx, &k, call(refs(&f[1..2])), key("u"))
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    // An oversized expansion (the frame and 20 children make 21 rewritten items).
    let many: Vec<Value> = (0..20)
        .map(|n| json!({"id": format!("{n:012}"), "expect": "000000000000"}))
        .collect();
    let error = s
        .fit_frame(&cx, &k, call(Value::Array(many)), key("big"))
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    // A child that is not in the frame.
    let other = add(
        &w,
        &k,
        json!([{"t": "sticky", "x": 0.0, "y": 0.0, "text": "loose"}]),
    )
    .await;
    let mut list = refs(&f[1..]).as_array().unwrap().clone();
    list.push(json!({"id": other[0].id, "expect": other[0].hash}));
    let error = s
        .fit_frame(&cx, &k, call(Value::Array(list)), key("out"))
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    // A locked child; a locked frame.
    person_sets(&w, id, &f[2].id, json!({"lock": true})).await;
    let mut list = Vec::new();
    for c in &f[1..] {
        list.push(json!({"id": c.id, "expect": hash_of(&w, &k, &c.id).await}));
    }
    let error = s
        .fit_frame(&cx, &k, call(Value::Array(list.clone())), key("lc"))
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    person_sets(&w, id, &f[2].id, json!({"lock": false})).await;
    person_sets(&w, id, &f[0].id, json!({"lock": true})).await;
    let mut list = Vec::new();
    for c in &f[1..] {
        list.push(json!({"id": c.id, "expect": hash_of(&w, &k, &c.id).await}));
    }
    let error = s
        .fit_frame(
            &cx,
            &k,
            fit_args(json!({
                "frame": {"id": f[0].id, "expect": hash_of(&w, &k, &f[0].id).await},
                "children": list
            })),
            key("lf"),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    let after = w.items(id).await;
    for was in before
        .iter()
        .filter(|i| i.t != "sticky" || i.text.as_deref() != Some("loose"))
    {
        let now = after.iter().find(|i| i.id == was.id).unwrap();
        assert_eq!((now.x, now.y, now.w, now.h), (was.x, was.y, was.w, was.h));
    }
    assert_eq!(
        w.edits(id).await,
        2,
        "only the two adds; every refusal changed nothing"
    );
    w.stop().await;
}

// ---------------------------------------------------------------- limits and hashes

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_holds_at_most_20_items_needs_hashes_and_never_deletes() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    let s = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    let a = three(&w, &k).await;
    let too_many: Vec<Value> = (0..21)
        .map(|n| json!({"id": format!("{n:012}"), "expect": "000000000000"}))
        .collect();
    let error = s
        .arrange_items(
            &cx,
            &k,
            arrange_args(json!({"items": too_many, "layout": {"row": {}}})),
            key("21"),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::Invalid(_)), "{error:?}");
    // No expect: 428.
    let error = s
        .arrange_items(
            &cx,
            &k,
            arrange_args(json!({"items": [{"id": a[0].id}], "layout": {"row": {}}})),
            key("no-expect"),
        )
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::PreconditionRequired);
    // A stale hash on one item rejects the whole call with the current state.
    person_sets(&w, id, &a[1].id, json!({"text": "B, edited"})).await;
    let error = s
        .arrange_items(
            &cx,
            &k,
            arrange_args(json!({"items": refs(&a), "layout": {"row": {}}})),
            key("stale"),
        )
        .await
        .unwrap_err();
    let BoardsError::EditConflict(conflicts) = error else {
        panic!("a conflict, got {error:?}");
    };
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].id, a[1].id);
    assert!(conflicts[0].current.is_some());
    assert_eq!(at(&w, id, &a[0].id).await, (300.0, 200.0), "all or nothing");
    assert_eq!(w.items(id).await.len(), 3, "nothing was removed");
    // An item that is not on the board is a conflict too.
    let error = s
        .arrange_items(
            &cx,
            &k,
            arrange_args(
                json!({"items": [{"id": "zzzzzzzzzzzz", "expect": "000000000000"}],
                "layout": {"row": {}}}),
            ),
            key("gone"),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, BoardsError::EditConflict(_)), "{error:?}");
    w.stop().await;
}

// ---------------------------------------------------------------- policy

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_board_policy_and_the_token_apply_to_every_helper() {
    let w = World::new().await;
    let gate = Arc::new(FakeGate::default());
    w.fx.deps.gate.set(gate.clone());
    let s = svc(&w);
    // Token deny: 403 before the board is looked at.
    let deny = w.fx.agent_cx_as(MAYA, "TH-1", PolicyMode::Deny, None);
    let error = s
        .place_item(
            &deny,
            "B-999",
            place_args(
                json!({"item": {"id": "aaaaaaaaaaaa", "expect": "000000000000"},
                "near": "bbbbbbbbbbbb", "side": "right"}),
            ),
            key("d"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, BoardsError::Denied(ref m) if m.contains("deny")),
        "{error:?}"
    );
    // Board read_only: 403 agent_read_only; nothing changes.
    let (ro, ro_id) = board_with(&w, AgentPolicy::ReadOnly).await;
    let cx = w.fx.agent_cx(MAYA);
    let error = s
        .arrange_items(
            &cx,
            &ro,
            arrange_args(
                json!({"items": [{"id": "aaaaaaaaaaaa", "expect": "000000000000"}],
                "layout": {"row": {}}}),
            ),
            key("ro"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, BoardsError::Denied(ref m) if m.contains("agent_read_only")),
        "{error:?}"
    );
    assert!(w.items(ro_id).await.is_empty());
    // Board review: a boards.edit proposal that keeps the original arguments and hashes.
    let (rv, rv_id) = board_with(&w, AgentPolicy::Direct).await;
    let a = three(&w, &rv).await;
    let f = framed(&w, &rv).await;
    let maya = w.fx.cx_of(MAYA).await;
    w.fx.service
        .update(
            &maya,
            &rv,
            BoardPatch {
                agent_policy: Some(AgentPolicy::Review),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    let args = json!({"items": refs(&a), "layout": {"grid": {"cols": 2, "gap": 10}}});
    let held = s
        .arrange_items(&cx, &rv, arrange_args(args.clone()), key("rv"))
        .await
        .unwrap();
    assert_eq!(held.status, AgentEditStatus::Proposed);
    assert_eq!(held.proposal.as_deref(), Some("PC-1"));
    assert_eq!(
        at(&w, rv_id, &a[0].id).await,
        (300.0, 200.0),
        "held, not applied"
    );
    let draft = gate.drafts.lock().unwrap().last().cloned().unwrap();
    assert_eq!(draft.kind, "boards.edit");
    assert_eq!(draft.payload["ops"]["kind"], "layout");
    assert_eq!(draft.payload["ops"]["v"]["op"], "arrange");
    assert_eq!(draft.payload["ops"]["v"]["v"]["items"], refs(&a));
    // The same for the other two helpers.
    let held = s
        .fit_frame(
            &cx,
            &rv,
            fit_args(
                json!({"frame": {"id": f[0].id, "expect": f[0].hash}, "children": refs(&f[1..])}),
            ),
            key("rv-fit"),
        )
        .await
        .unwrap();
    assert_eq!(held.status, AgentEditStatus::Proposed);
    let held = s
        .place_item(
            &cx,
            &rv,
            place_args(json!({"item": {"id": a[0].id, "expect": a[0].hash}, "near": a[1].id, "side": "below"})),
            key("rv-place"),
        )
        .await
        .unwrap();
    assert_eq!(held.status, AgentEditStatus::Proposed);
    assert_eq!(gate.drafts.lock().unwrap().len(), 3);
    // Direct policy: applied with a revert token, an automatic version on the first write, and
    // the second write the same day takes none.
    let (dr, dr_id) = board_with(&w, AgentPolicy::Direct).await;
    let a = three(&w, &dr).await;
    let before = versions(&w, dr_id).await;
    // `three` itself was the first agent write (it made the version).
    let done = s
        .arrange_items(
            &cx,
            &dr,
            arrange_args(json!({"items": refs(&a), "layout": {"row": {}}})),
            key("dr"),
        )
        .await
        .unwrap();
    assert!(done.revert_token.is_some());
    assert_eq!(
        versions(&w, dr_id).await,
        before,
        "one automatic version in 24h"
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_layout_write_of_the_day_saves_an_automatic_version() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    // A person's items, so the board has content and no agent write yet.
    let maya = w.fx.cx_of(MAYA).await;
    w.docs
        .apply_ops_as_caller(
            id,
            ["aaaaaaaaaaaa", "bbbbbbbbbbbb"]
                .iter()
                .enumerate()
                .map(|(n, id)| {
                    wrapt_boards::ItemOp::Add(Box::new(
                        serde_json::from_value(json!({"id": id, "t": "sticky",
                            "x": 50.0 + 450.0 * n as f64, "y": 50.0, "w": 100.0, "h": 100.0,
                            "z": format!("a{n}")}))
                        .unwrap(),
                    ))
                })
                .collect(),
            &maya,
        )
        .await
        .unwrap();
    let items = json!([
        {"id": "aaaaaaaaaaaa", "expect": hash_of(&w, &k, "aaaaaaaaaaaa").await},
        {"id": "bbbbbbbbbbbb", "expect": hash_of(&w, &k, "bbbbbbbbbbbb").await},
    ]);
    let before = versions(&w, id).await;
    let s = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    s.arrange_items(
        &cx,
        &k,
        arrange_args(json!({"items": items, "layout": {"row": {"gap": 0}}})),
        key("v1"),
    )
    .await
    .unwrap();
    assert_eq!(versions(&w, id).await, before + 1);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helpers_share_the_agents_rate_limit() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    let s = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    let a = three(&w, &k).await; // one batch
    let mut moved = a[0].clone();
    for n in 0..29 {
        let side = if n % 2 == 0 { "right" } else { "below" };
        let done = s
            .place_item(
                &cx,
                &k,
                place_args(json!({"item": {"id": moved.id, "expect": moved.hash},
                    "near": a[1].id, "side": side, "gap": 10 + n})),
                key(&format!("rl-{n}")),
            )
            .await
            .unwrap_or_else(|e| panic!("call {n}: {e:?}"));
        moved.hash = done.changed[0].hash.clone();
    }
    let error = s
        .place_item(
            &cx,
            &k,
            place_args(json!({"item": {"id": moved.id, "expect": moved.hash},
                "near": a[1].id, "side": "left"})),
            key("rl-over"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, BoardsError::RateLimited { .. }),
        "{error:?}"
    );
    let _ = id;
    w.stop().await;
}

// ---------------------------------------------------------------- idempotency

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_identical_retry_replays_even_after_the_write_and_after_a_human_edit() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    let s = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    let a = three(&w, &k).await;
    let args = json!({"items": refs(&a), "layout": {"column": {"gap": 8}}});
    let first = s
        .arrange_items(&cx, &k, arrange_args(args.clone()), key("same"))
        .await
        .unwrap();
    let edits = w.edits(id).await;
    // The helper's own write changed the hashes; the identical retry still replays.
    let again = s
        .arrange_items(&cx, &k, arrange_args(args.clone()), key("same"))
        .await
        .unwrap();
    assert_eq!(again, first);
    assert_eq!(w.edits(id).await, edits, "applied once");
    // A person edits an item meanwhile: the retry replays, it does not conflict.
    person_sets(&w, id, &a[2].id, json!({"text": "C, edited"})).await;
    let again = s
        .arrange_items(&cx, &k, arrange_args(args), key("same"))
        .await
        .unwrap();
    assert_eq!(again, first);
    assert_eq!(w.edits(id).await, edits);
    assert_eq!(
        item(&w, id, &a[2].id).await.text.as_deref(),
        Some("C, edited")
    );
    // The same key with other arguments is refused.
    let error = s
        .arrange_items(
            &cx,
            &k,
            arrange_args(json!({"items": refs(&a), "layout": {"row": {"gap": 8}}})),
            key("same"),
        )
        .await
        .unwrap_err();
    assert_eq!(error, BoardsError::IdempotencyKeyReused);
    // Place and fit replay in the same way.
    let f = framed(&w, &k).await;
    let fit = json!({"frame": {"id": f[0].id, "expect": f[0].hash}, "children": refs(&f[1..])});
    let one = s
        .fit_frame(&cx, &k, fit_args(fit.clone()), key("fit"))
        .await
        .unwrap();
    let two = s
        .fit_frame(&cx, &k, fit_args(fit), key("fit"))
        .await
        .unwrap();
    assert_eq!(one, two);
    w.stop().await;
}

// ---------------------------------------------------------------- the reviewed proposal

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reviewed_proposal_keeps_its_hashes_and_stale_application_is_refused() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    let a = three(&w, &k).await;
    let late = LateEditHandler::new();
    late.set_deps(w.fx.deps.clone());
    let mut handlers = wrapt_boards::apply_handlers(late);
    let _create = handlers.pop().unwrap();
    let edit: Arc<dyn ApplyHandler> = handlers.pop().unwrap();
    let proposer = w.fx.agent_cx_as(NOOR, "TH-7", PolicyMode::Review, None);
    let approver = w.fx.cx_of(MAYA).await;
    let write = json!({"kind": "layout", "v": {"op": "arrange", "v":
        {"items": refs(&a), "layout": {"row": {"gap": 10}}, "reason": "tidy"}}});
    let view = ProposalView {
        id: ProposalId::from_uuid(Uuid::now_v7()),
        key: "PC-1".parse().unwrap(),
        kind: "boards.edit".to_owned(),
        class: ProposalClass::EntityPatch,
        state: ProposalState::Pending,
        target: Some(Target {
            reference: k.parse::<Ref>().unwrap(),
            id,
        }),
        base_version: None,
        payload: json!({"ops": write, "base_version": 0, "reason": "tidy"}),
        edits: None,
        validated: None,
        applied: None,
        proposer: proposer.actor().clone(),
        created_by: proposer.actor().user_id(),
    };
    // The preview shows what the layout would do.
    let diff = serde_json::to_string(&edit.render_diff(&approver, &view).await.unwrap()).unwrap();
    assert!(diff.contains("Items changed"), "{diff}");
    // A person edits an item after the proposal was made: stale, nothing applied.
    person_sets(&w, id, &a[1].id, json!({"text": "B, edited"})).await;
    let error = edit.validate(&approver, &view, None).await.unwrap_err();
    let ApplyError::Stale { current } = &error else {
        panic!("stale, got {error:?}");
    };
    assert_eq!(current["conflicts"][0]["id"], a[1].id.as_str());
    let error = edit
        .apply(
            &approver,
            &ApplyCall {
                view: &view,
                edits: None,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ApplyError::Stale { .. }), "{error:?}");
    assert_eq!(at(&w, id, &a[0].id).await, (300.0, 200.0));
    // A proposal with the current hashes applies, with positions computed now.
    let mut fresh = Vec::new();
    for i in &a {
        fresh.push(json!({"id": i.id, "expect": hash_of(&w, &k, &i.id).await}));
    }
    let mut view = view;
    view.payload = json!({"ops": {"kind": "layout", "v": {"op": "arrange", "v":
        {"items": fresh, "layout": {"row": {"gap": 10}}}}}, "base_version": 0});
    edit.apply(
        &approver,
        &ApplyCall {
            view: &view,
            edits: None,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    assert_eq!(at(&w, id, &a[0].id).await, (120.0, 50.0));
    assert_eq!(at(&w, id, &a[1].id).await, (230.0, 50.0));
    w.stop().await;
}

// ---------------------------------------------------------------- rotation and revert coupling

/// The world box bounding an item rotated about its centre (the engine's `rotatedBBox`), given
/// the world position of its own `x, y`.
fn rotated_box(x: f64, y: f64, i: &BoardItem) -> [f64; 4] {
    let (sin, cos) = i.r.to_radians().sin_cos();
    let bw = i.w * cos.abs() + i.h * sin.abs();
    let bh = i.w * sin.abs() + i.h * cos.abs();
    [x + (i.w - bw) / 2.0, y + (i.h - bh) / 2.0, bw, bh]
}

fn boxes_overlap(a: &[f64; 4], b: &[f64; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn layout_uses_the_rotated_bounding_box_not_the_unrotated_one() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    let s = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    let a = add(
        &w,
        &k,
        json!([
            {"t": "shape", "x": 0.0, "y": 0.0, "w": 100.0, "h": 100.0, "r": 45.0},
            {"t": "shape", "x": 500.0, "y": 0.0, "w": 100.0, "h": 100.0},
        ]),
    )
    .await;
    // place_item: the rotated shape goes right of the square with the default gap (16).
    s.place_item(
        &cx,
        &k,
        place_args(json!({
            "item": {"id": a[0].id, "expect": a[0].hash},
            "near": a[1].id, "side": "left"
        })),
        key("rot-place"),
    )
    .await
    .unwrap();
    let rot = item(&w, id, &a[0].id).await;
    let sq = item(&w, id, &a[1].id).await;
    let rb = rotated_box(rot.x, rot.y, &rot);
    let sb = [sq.x, sq.y, sq.w, sq.h];
    assert!(!boxes_overlap(&rb, &sb), "{rb:?} overlaps {sb:?}");
    assert!(
        (sb[0] - (rb[0] + rb[2]) - 16.0).abs() < 1e-6,
        "the gap is measured between the visible boxes: {rb:?} {sb:?}"
    );
    // arrange_items (a row): the boxes are one gap apart.
    let rot_hash = hash_of(&w, &k, &a[0].id).await;
    let refs_row = json!([
        {"id": a[0].id, "expect": rot_hash},
        {"id": a[1].id, "expect": hash_of(&w, &k, &a[1].id).await},
    ]);
    s.arrange_items(
        &cx,
        &k,
        arrange_args(json!({"items": refs_row, "layout": {"row": {"gap": 16}}})),
        key("rot-row"),
    )
    .await
    .unwrap();
    let rot = item(&w, id, &a[0].id).await;
    let sq = item(&w, id, &a[1].id).await;
    let rb = rotated_box(rot.x, rot.y, &rot);
    let sb = [sq.x, sq.y, sq.w, sq.h];
    assert!(!boxes_overlap(&rb, &sb), "{rb:?} overlaps {sb:?}");
    assert!(
        (sb[0] - (rb[0] + rb[2]) - 16.0).abs() < 1e-6,
        "{rb:?} {sb:?}"
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fit_frame_contains_rotated_children() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    let s = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    let f = add(
        &w,
        &k,
        json!([
            {"id": "tmp:f", "t": "frame", "x": 1000.0, "y": 1000.0, "w": 600.0, "h": 400.0, "d": {"title": "Ideas"}},
            {"t": "shape", "p": "tmp:f", "x": 50.0, "y": 60.0, "w": 100.0, "h": 100.0, "r": 45.0},
        ]),
    )
    .await;
    s.fit_frame(
        &cx,
        &k,
        fit_args(json!({
            "frame": {"id": f[0].id, "expect": f[0].hash},
            "children": refs(&f[1..]),
            "padding": 20
        })),
        key("fit-rot"),
    )
    .await
    .unwrap();
    let frame = item(&w, id, &f[0].id).await;
    let child = item(&w, id, &f[1].id).await;
    let cb = rotated_box(child.x + frame.x, child.y + frame.y, &child);
    assert!(
        cb[0] >= frame.x + 20.0 - 1e-6 && cb[1] >= frame.y + 20.0 - 1e-6,
        "{cb:?}"
    );
    assert!(
        cb[0] + cb[2] <= frame.x + frame.w - 20.0 + 1e-6
            && cb[1] + cb[3] <= frame.y + frame.h - 20.0 + 1e-6,
        "{cb:?} in {frame:?}"
    );
    // The child did not move in the world (its own x, y: 1050, 1060).
    assert!(((child.x + frame.x) - 1050.0).abs() < 1e-6);
    assert!(((child.y + frame.y) - 1060.0).abs() < 1e-6);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revert_of_fit_frame_keeps_world_positions_when_a_child_changed_since() {
    let w = World::new().await;
    let (k, id) = board_with(&w, AgentPolicy::Direct).await;
    let s = svc(&w);
    let cx = w.fx.agent_cx(MAYA);
    let f = framed(&w, &k).await;
    let done = s
        .fit_frame(
            &cx,
            &k,
            fit_args(json!({
                "frame": {"id": f[0].id, "expect": f[0].hash},
                "children": refs(&f[1..]),
                "padding": 20
            })),
            key("fit-c"),
        )
        .await
        .unwrap();
    let frame_fit = item(&w, id, &f[0].id).await;
    let world_of = |c: &BoardItem, fr: &BoardItem| (c.x + fr.x, c.y + fr.y);
    let k2_before = item(&w, id, &f[2].id).await;
    let k2_world = world_of(&k2_before, &frame_fit);
    // A person nudges K2 after the fit.
    person_sets(
        &w,
        id,
        &f[2].id,
        json!({"g": [275.0, 165.0, 150.0, 80.0, 0.0]}),
    )
    .await;
    let k2_edited = item(&w, id, &f[2].id).await;
    let edited_world = world_of(&k2_edited, &frame_fit);
    assert_ne!(edited_world, k2_world, "the edit moved K2");
    let undone = s
        .revert_edit(
            &cx,
            &k,
            done.revert_token.as_deref().unwrap(),
            key("undo-c"),
        )
        .await
        .unwrap();
    assert!(!undone.conflicts.is_empty(), "{undone:?}");
    // The person's K2 stays where they put it on the board, and so does K1.
    let frame_now = item(&w, id, &f[0].id).await;
    let k2_now = item(&w, id, &f[2].id).await;
    assert_eq!(world_of(&k2_now, &frame_now), edited_world);
    let k1_now = item(&w, id, &f[1].id).await;
    assert_eq!(world_of(&k1_now, &frame_now), (1050.0, 1060.0));
    w.stop().await;
}
