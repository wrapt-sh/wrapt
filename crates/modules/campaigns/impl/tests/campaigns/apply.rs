//! The proposal handlers `campaigns.commitment` and `campaigns.transition` (module author guide
//! section 5): the six obligations, driven directly with hand-built proposal views, the review
//! floor, redaction in `validate` and `render_diff`, and the reverts.

#![allow(clippy::needless_pass_by_value)]

use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_campaigns_api::{Campaign, CampaignStatus};
use wrapt_core::actor::AgentKind;
use wrapt_core::{Actor, Ctx, ErrorCode};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, Operation, PolicyFloor,
    ProposalClass, ProposalId, ProposalState, ProposalView, RevertCall, Settled, Target, Validated,
};

use crate::support::{Fx, admin, agent, create, member, user};

fn handler(fx: &Fx, kind: &str) -> Arc<dyn ApplyHandler> {
    wrapt_campaigns::apply_handlers(&fx.late)
        .into_iter()
        .find(|h| h.kind() == kind)
        .unwrap()
}

fn thread() -> Actor {
    agent(1, AgentKind::Thread, true).0
}

fn view(kind: &str, c: &Campaign, payload: Value) -> ProposalView {
    ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: kind.into(),
        class: ProposalClass::EntityPatch,
        state: ProposalState::Pending,
        target: Some(Target {
            reference: c.key.parse().unwrap(),
            id: c.id.as_uuid(),
        }),
        base_version: Some(c.version),
        payload,
        edits: None,
        validated: None,
        applied: None,
        created_by: user(1),
        proposer: thread(),
    }
}

fn commitment(c: &Campaign, patch: Value, goal: Value) -> ProposalView {
    view(
        "campaigns.commitment",
        c,
        json!({"patch": patch, "goal": goal, "base_version": c.version}),
    )
}

fn transition(c: &Campaign, action: &str, input: Value) -> ProposalView {
    view(
        "campaigns.transition",
        c,
        json!({"action": action, "input": input, "base_version": c.version}),
    )
}

async fn apply(
    h: &Arc<dyn ApplyHandler>,
    cx: &Ctx,
    v: &ProposalView,
    n: u64,
) -> Result<Applied, ApplyError> {
    h.apply(
        cx,
        &ApplyCall {
            view: v,
            edits: None,
            attempt: Attempt(n),
        },
    )
    .await
}

async fn revert(
    h: &Arc<dyn ApplyHandler>,
    cx: &Ctx,
    v: &ProposalView,
    applied: &Applied,
    n: u64,
) -> Result<wrapt_shell_api::Reverted, ApplyError> {
    h.revert(
        cx,
        &RevertCall {
            view: v,
            applied,
            attempt: Attempt(n),
        },
    )
    .await
}

async fn validate(
    h: &Arc<dyn ApplyHandler>,
    cx: &Ctx,
    v: &ProposalView,
) -> Result<Validated, ApplyError> {
    h.validate(cx, v, None).await
}

fn code(error: ApplyError) -> ErrorCode {
    match error {
        ApplyError::Refused { code, .. } => code,
        other => panic!("not refused: {other:?}"),
    }
}

async fn reload(fx: &Fx, c: &Campaign) -> Campaign {
    fx.service
        .campaign(&fx.cx(admin(9)), &c.key)
        .await
        .unwrap_or_else(|_| panic!())
}

const BUDGET: fn(i64) -> Value =
    |n| json!({"budget_planned": {"amount_minor": n, "currency": "USD"}});

#[tokio::test]
async fn the_patch_kinds_are_registered_as_entity_patches() {
    let fx = Fx::new().await;
    let mut kinds: Vec<_> = wrapt_campaigns::apply_handlers(&fx.late)
        .iter()
        .map(|h| (h.kind(), h.class()))
        .collect();
    kinds.sort_by_key(|k| k.0);
    // The plan is the one entity create (see `apply_agents.rs`).
    kinds.retain(|k| {
        k.1 == ProposalClass::EntityPatch
            && ![
                "campaigns.launch",
                "campaigns.spend",
                "campaigns.access_grant",
            ]
            .contains(&k.0)
    });
    assert_eq!(
        kinds,
        [
            ("campaigns.commitment", ProposalClass::EntityPatch),
            ("campaigns.transition", ProposalClass::EntityPatch),
        ]
    );
}

// ---- validate: current values, classes, the review floor, redaction ---------------------------

#[tokio::test]
async fn validate_reports_current_values_and_always_floors_at_review() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Validate").await;
    let cx = fx.cx(member(1));
    let h = handler(&fx, "campaigns.commitment");
    let v = commitment(
        &c,
        json!({"budget_planned": {"amount_minor": 500, "currency": "USD"}, "start": "2026-11-03"}),
        json!({"metric_key": "MET-1", "target": 250.0, "due_date": "2026-12-30", "reason": "More"}),
    );
    let ok = validate(&h, &cx, &v).await.unwrap();
    assert_eq!(ok.version, Some(c.version));
    let mut fields = ok.fields.clone();
    fields.sort();
    assert_eq!(fields, ["budget_planned", "goal", "start"]);
    assert_eq!(ok.current["start"], json!("2026-11-01"));
    assert_eq!(ok.current["budget_planned"], Value::Null);
    assert_eq!(ok.current["goal"]["target"], json!(100.0));
    assert!(ok.field_classes.is_empty());
    // Whatever the proposer's grant says, nothing applies without a person.
    assert_eq!(ok.policy_floor, Some(PolicyFloor::Review));
    let t = handler(&fx, "campaigns.transition");
    let ok = validate(&t, &cx, &transition(&c, "launch", Value::Null))
        .await
        .unwrap();
    assert_eq!(ok.policy_floor, Some(PolicyFloor::Review));
    assert_eq!(ok.fields, ["status"]);
    assert_eq!(ok.current["status"], json!("planned"));
}

#[tokio::test]
async fn validate_refuses_what_the_caller_cannot_read_or_write_and_bad_payloads() {
    let fx = Fx::new().await;
    let secret = fx
        .service
        .create(
            &fx.cx(member(1)),
            create(json!({"name": "Secret", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    let h = handler(&fx, "campaigns.commitment");
    let t = handler(&fx, "campaigns.transition");
    let v = commitment(&secret, BUDGET(5), Value::Null);
    // Not readable: the same refusal as a missing campaign, with no value in the message.
    let outsider = fx.cx(member(2));
    for err in [
        validate(&h, &outsider, &v).await.unwrap_err(),
        validate(&t, &outsider, &transition(&secret, "plan", Value::Null))
            .await
            .unwrap_err(),
        h.render_diff(&outsider, &v).await.unwrap_err(),
    ] {
        match err {
            ApplyError::Refused { code, message } => {
                assert_eq!(code, ErrorCode::NotFound);
                assert!(!message.contains("Secret") && !message.contains("500"));
            }
            other => panic!("{other:?}"),
        }
    }
    // Readable but not editable.
    let open = fx.draft(&member(1), "Open").await;
    let team_less = fx.cx(member(2));
    assert_eq!(
        code(
            validate(&h, &team_less, &commitment(&open, BUDGET(5), Value::Null))
                .await
                .unwrap_err()
        ),
        ErrorCode::Forbidden
    );
    // A payload that is not a change.
    let cx = fx.cx(member(1));
    assert_eq!(
        code(
            validate(&h, &cx, &commitment(&open, json!({}), Value::Null))
                .await
                .unwrap_err()
        ),
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        code(
            validate(
                &h,
                &cx,
                &commitment(&open, json!({"owner_id": 1}), Value::Null)
            )
            .await
            .unwrap_err()
        ),
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        code(
            validate(&t, &cx, &transition(&open, "explode", Value::Null))
                .await
                .unwrap_err()
        ),
        ErrorCode::ValidationFailed
    );
    // An unknown metric and an illegal transition are refusals.
    assert_eq!(
        code(
            validate(
                &h,
                &cx,
                &commitment(
                    &open,
                    json!({}),
                    json!({"metric_key": "MET-404", "target": 1.0, "due_date": "2026-12-30"})
                )
            )
            .await
            .unwrap_err()
        ),
        ErrorCode::ValidationFailed
    );
}

// ---- campaigns.commitment ---------------------------------------------------------------------

#[tokio::test]
async fn a_commitment_applies_through_the_service_and_records_its_inverse() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Apply").await;
    let h = handler(&fx, "campaigns.commitment");
    let reviewer = fx.cx(member(1));
    let v = commitment(
        &c,
        json!({"budget_planned": {"amount_minor": 700, "currency": "USD"}, "name": "Apply v2"}),
        json!({"metric_key": "MET-1", "target": 300.0, "due_date": "2026-12-30", "reason": "Stretch"}),
    );
    let applied = apply(&h, &reviewer, &v, 1).await.unwrap();
    let now = reload(&fx, &c).await;
    assert_eq!(applied.version, Some(now.version));
    // The goal and the patch each advance the version once.
    assert_eq!(now.version.get(), c.version.get() + 2);
    assert_eq!(now.name, "Apply v2");
    assert_eq!(
        now.budget_planned.as_ref().map(|m| m.amount_minor),
        Some(700)
    );
    assert_eq!(
        now.goal.as_ref().map(|g| (g.version, g.target)),
        Some((2, 300.0))
    );
    // What it overwrote.
    assert_eq!(applied.inverse["patch"]["name"], json!("Apply"));
    assert_eq!(applied.inverse["patch"]["budget_planned"], Value::Null);
    assert_eq!(applied.inverse["goal"]["before"]["target"], json!(100.0));
    assert_eq!(applied.inverse["goal"]["applied_version"], json!(2));
    // Events as for a direct write.
    assert_eq!(fx.event_count("campaigns.goal.changed").await, 1);
    assert!(fx.event_count("campaigns.campaign.updated").await >= 2);
}

#[tokio::test]
async fn obligation_1_the_ledger_replays_a_result_and_fences_old_attempts() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Ledger").await;
    let h = handler(&fx, "campaigns.commitment");
    let cx = fx.cx(member(1));
    let v = commitment(&c, BUDGET(10), Value::Null);
    let first = apply(&h, &cx, &v, 2).await.unwrap();
    // Even at a lower generation, and with another caller, the recorded result is returned.
    let again = apply(&h, &fx.cx(member(2)), &v, 1).await.unwrap();
    assert_eq!(first, again);
    assert_eq!(reload(&fx, &c).await.version, first.version.unwrap());
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM campaigns.apply_ledger WHERE operation = 'apply' AND result IS NOT NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(rows, 1);
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(2)).await.unwrap(),
        Settled::Applied(first)
    );
}

#[tokio::test]
async fn obligation_5_settle_fences_without_authorizing_and_blocks_older_attempts() {
    let fx = Fx::new().await;
    for kind in ["campaigns.commitment", "campaigns.transition"] {
        let c = fx.planned(&member(1), kind).await;
        let h = handler(&fx, kind);
        let v = if kind == "campaigns.commitment" {
            commitment(&c, BUDGET(10), Value::Null)
        } else {
            transition(&c, "launch", Value::Null)
        };
        assert_eq!(
            h.settle(v.id, Operation::Apply, Attempt(3)).await.unwrap(),
            Settled::NotApplied
        );
        let cx = fx.cx(member(1));
        for n in [3, 2] {
            assert_eq!(apply(&h, &cx, &v, n).await.unwrap_err(), ApplyError::Fenced);
        }
        let now = reload(&fx, &c).await;
        assert_eq!(
            (now.version, now.status),
            (c.version, c.status),
            "{kind}: a fenced attempt changed nothing"
        );
        // A later generation works; a revert settles separately.
        assert_eq!(
            h.settle(v.id, Operation::Revert, Attempt(1)).await.unwrap(),
            Settled::NotApplied
        );
        let applied = apply(&h, &cx, &v, 4).await.unwrap();
        assert_eq!(
            h.settle(v.id, Operation::Apply, Attempt(9)).await.unwrap(),
            Settled::Applied(applied)
        );
    }
}

#[tokio::test]
async fn obligation_2_and_4_a_moved_target_is_stale_and_certain_errors_record_nothing() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Stale").await;
    let cx = fx.cx(member(1));
    for (kind, v) in [
        (
            "campaigns.commitment",
            commitment(&c, BUDGET(10), Value::Null),
        ),
        (
            "campaigns.transition",
            transition(&c, "launch", Value::Null),
        ),
    ] {
        fx.service
            .update(
                &cx,
                &c.key,
                crate::support::patch(json!({"audience": format!("A {kind}")})),
                None,
            )
            .await
            .unwrap();
        let h = handler(&fx, kind);
        let error = apply(&h, &cx, &v, 1).await.unwrap_err();
        assert!(
            matches!(error, ApplyError::Stale { .. }),
            "{kind}: {error:?}"
        );
        assert!(error.is_certain());
    }
    let now = reload(&fx, &c).await;
    assert_eq!(
        (now.status, now.budget_planned),
        (CampaignStatus::Planned, None)
    );
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM campaigns.apply_ledger WHERE result IS NOT NULL")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(recorded, 0);
}

#[tokio::test]
async fn obligation_3_fields_are_authorized_with_cx_in_every_call() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.planned(&owner, "Authorized").await;
    let h = handler(&fx, "campaigns.commitment");
    let t = handler(&fx, "campaigns.transition");
    let v = commitment(
        &c,
        BUDGET(10),
        json!({"metric_key": "MET-1", "target": 7.0, "due_date": "2026-12-30", "reason": "x"}),
    );
    let outsider = fx.cx(member(2));
    assert_eq!(
        code(apply(&h, &outsider, &v, 1).await.unwrap_err()),
        ErrorCode::Forbidden
    );
    assert_eq!(
        code(
            apply(&t, &outsider, &transition(&c, "launch", Value::Null), 1)
                .await
                .unwrap_err()
        ),
        ErrorCode::Forbidden
    );
    let now = reload(&fx, &c).await;
    assert_eq!(
        (
            now.version,
            now.budget_planned.clone(),
            now.goal.clone().map(|g| g.version)
        ),
        (c.version, None, Some(1))
    );
    // The reopen action asks for an administrator, whoever proposed it.
    let stopped = fx.live(&owner, "Stopped").await;
    fx.force_status(&stopped.key, "stopped").await;
    let stopped = reload(&fx, &stopped).await;
    let reopen = transition(&stopped, "reopen", json!({"reason": "Again"}));
    assert_eq!(
        code(
            apply(&t, &fx.cx(owner.clone()), &reopen, 1)
                .await
                .unwrap_err()
        ),
        ErrorCode::Forbidden
    );
    apply(&t, &fx.cx(admin(4)), &reopen, 2).await.unwrap();
    assert_eq!(reload(&fx, &stopped).await.status, CampaignStatus::Live);
}

#[tokio::test]
async fn a_reviewers_edit_changes_the_applied_value_and_the_diff_keeps_the_proposal() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Edited").await;
    let h = handler(&fx, "campaigns.commitment");
    let cx = fx.cx(member(1));
    let mut v = commitment(
        &c,
        BUDGET(1000),
        json!({"metric_key": "MET-1", "target": 400.0, "due_date": "2026-12-30", "reason": "Grow"}),
    );
    let edits = json!({"budget_planned": {"amount_minor": 800, "currency": "USD"}, "goal": {"target": 350.0}});
    let ok = h.validate(&cx, &v, Some(&edits)).await.unwrap();
    assert_eq!(ok.policy_floor, Some(PolicyFloor::Review));
    v.edits = Some(edits.clone());
    let diff = h.render_diff(&cx, &v).await.unwrap();
    let DiffDoc::EntityPatch { rows } = diff else {
        panic!("not a patch");
    };
    let budget = rows.iter().find(|r| r.field == "budget_planned").unwrap();
    assert_eq!(budget.after["amount_minor"], 800);
    assert_eq!(budget.proposed.as_ref().unwrap()["amount_minor"], 1000);
    assert_eq!(budget.edited, Some(true));
    let goal = rows.iter().find(|r| r.field == "goal").unwrap();
    assert_eq!(goal.after["target"], 350.0);
    assert_eq!(goal.before["target"], 100.0);
    // An edit that names a field nobody proposed is refused.
    let bad = json!({"name": "Sneaky"});
    assert_eq!(
        code(h.validate(&cx, &v, Some(&bad)).await.unwrap_err()),
        ErrorCode::Forbidden
    );
    let applied = h
        .apply(
            &cx,
            &ApplyCall {
                view: &v,
                edits: Some(&edits),
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    let now = reload(&fx, &c).await;
    assert_eq!(now.budget_planned.unwrap().amount_minor, 800);
    assert_eq!(now.goal.unwrap().target, 350.0);
    v.applied = Some(applied);
    let DiffDoc::EntityPatch { rows } = h.render_diff(&cx, &v).await.unwrap() else {
        panic!()
    };
    // After applying, `before` is what the change overwrote.
    assert_eq!(
        rows.iter().find(|r| r.field == "goal").unwrap().before["target"],
        100.0
    );
    assert_eq!(
        rows.iter()
            .find(|r| r.field == "budget_planned")
            .unwrap()
            .before,
        Value::Null
    );
}

#[tokio::test]
async fn revert_restores_the_inverse_only_at_the_applied_version() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Revert").await;
    let h = handler(&fx, "campaigns.commitment");
    let cx = fx.cx(member(1));
    let mut v = commitment(
        &c,
        json!({"budget_planned": {"amount_minor": 900, "currency": "USD"}, "start": "2026-11-04"}),
        json!({"metric_key": "MET-1", "target": 999.0, "due_date": "2026-12-30", "reason": "Up"}),
    );
    let applied = apply(&h, &cx, &v, 1).await.unwrap();
    v.applied = Some(applied.clone());
    v.state = ProposalState::Applied;
    let reverted = revert(&h, &cx, &v, &applied, 1).await.unwrap();
    let now = reload(&fx, &c).await;
    assert_eq!(reverted.version, Some(now.version));
    assert_eq!(now.budget_planned, None);
    assert_eq!(
        now.start.map(|d| d.to_string()).as_deref(),
        Some("2026-11-01")
    );
    // Goal history is append-only: the old content is a new version.
    let goals = fx.service.goals(&cx, &c.key).await.unwrap();
    assert_eq!(
        goals
            .iter()
            .map(|g| (g.version, g.target))
            .collect::<Vec<_>>(),
        [(3, 100.0), (2, 999.0), (1, 100.0)]
    );
    // The second revert returns the recorded result and changes nothing.
    assert_eq!(revert(&h, &cx, &v, &applied, 1).await.unwrap(), reverted);
    assert_eq!(fx.service.goals(&cx, &c.key).await.unwrap().len(), 3);

    // A moved campaign is a conflict, and so is a moved goal.
    let c2 = fx.planned(&member(1), "Moved").await;
    let mut w = commitment(&c2, BUDGET(5), Value::Null);
    let applied = apply(&h, &cx, &w, 1).await.unwrap();
    w.applied = Some(applied.clone());
    fx.service
        .update(
            &cx,
            &c2.key,
            crate::support::patch(json!({"audience": "Later"})),
            None,
        )
        .await
        .unwrap();
    let error = revert(&h, &cx, &w, &applied, 1).await.unwrap_err();
    assert!(matches!(error, ApplyError::Conflict { .. }), "{error:?}");
    assert!(error.is_certain());
    assert_eq!(
        reload(&fx, &c2).await.budget_planned.unwrap().amount_minor,
        5
    );

    let c3 = fx.planned(&member(1), "Goal moved").await;
    let mut g = commitment(
        &c3,
        json!({}),
        json!({"metric_key": "MET-1", "target": 5.0, "due_date": "2026-12-30"}),
    );
    let applied = apply(&h, &cx, &g, 1).await.unwrap();
    g.applied = Some(applied.clone());
    fx.service
        .set_goal(
            &cx,
            &c3.key,
            crate::support::cmd(
                json!({"metric_key": "MET-1", "target": 6.0, "due_date": "2026-12-30"}),
            ),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        revert(&h, &cx, &g, &applied, 1).await.unwrap_err(),
        ApplyError::Conflict { .. }
    ));
}

#[tokio::test]
async fn a_first_goal_cannot_be_reverted_because_history_is_append_only() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "First goal").await;
    let h = handler(&fx, "campaigns.commitment");
    let cx = fx.cx(member(1));
    let mut v = commitment(
        &c,
        json!({}),
        json!({"metric_key": "MET-1", "target": 5.0, "due_date": "2026-12-30"}),
    );
    let applied = apply(&h, &cx, &v, 1).await.unwrap();
    v.applied = Some(applied.clone());
    let error = revert(&h, &cx, &v, &applied, 1).await.unwrap_err();
    assert_eq!(error, ApplyError::Unsupported);
    assert!(error.is_certain());
    assert_eq!(fx.service.goals(&cx, &c.key).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_revert_is_authorized_with_cx() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Revert auth").await;
    let h = handler(&fx, "campaigns.commitment");
    let mut v = commitment(&c, BUDGET(5), Value::Null);
    let applied = apply(&h, &fx.cx(member(1)), &v, 1).await.unwrap();
    v.applied = Some(applied.clone());
    assert_eq!(
        code(
            revert(&h, &fx.cx(member(2)), &v, &applied, 1)
                .await
                .unwrap_err()
        ),
        ErrorCode::Forbidden
    );
    assert_eq!(
        reload(&fx, &c).await.budget_planned.unwrap().amount_minor,
        5
    );
}

// ---- campaigns.transition ---------------------------------------------------------------------

#[tokio::test]
async fn a_transition_applies_through_the_service_and_is_never_reverted() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Launch me").await;
    let h = handler(&fx, "campaigns.transition");
    let cx = fx.cx(member(1));
    let mut v = transition(&c, "launch", Value::Null);
    let applied = apply(&h, &cx, &v, 1).await.unwrap();
    let now = reload(&fx, &c).await;
    assert_eq!(now.status, CampaignStatus::Live);
    assert_eq!(applied.version, Some(now.version));
    assert_eq!(applied.inverse["from_status"], json!("planned"));
    assert_eq!(fx.event_count("campaigns.campaign.launched").await, 1);
    // The launch annotation job is queued in the launch transaction; a replay does not repeat it.
    assert_eq!(fx.jobs_of(wrapt_campaigns::ANNOTATE_LAUNCH).await.len(), 1);
    assert_eq!(apply(&h, &cx, &v, 1).await.unwrap(), applied);
    assert_eq!(fx.jobs_of(wrapt_campaigns::ANNOTATE_LAUNCH).await.len(), 1);
    assert!(fx.annotations.launched.lock().unwrap().is_empty());
    assert_eq!(fx.event_count("campaigns.campaign.launched").await, 1);
    // Revert is unsupported and certain.
    v.applied = Some(applied.clone());
    let error = revert(&h, &cx, &v, &applied, 1).await.unwrap_err();
    assert_eq!(error, ApplyError::Unsupported);
    assert!(error.is_certain());
    assert_eq!(reload(&fx, &c).await.status, CampaignStatus::Live);
    // The diff names the move.
    let DiffDoc::EntityPatch { rows } = h.render_diff(&cx, &v).await.unwrap() else {
        panic!()
    };
    assert_eq!(
        (rows[0].field.as_str(), &rows[0].before, &rows[0].after),
        ("status", &json!("planned"), &json!("live"))
    );
}

#[tokio::test]
async fn transitions_with_input_apply_and_guards_and_illegal_moves_are_refused() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let h = handler(&fx, "campaigns.transition");
    let live = fx.live(&owner, "Stop me").await;
    let stop = transition(
        &live,
        "stop",
        json!({"reason": "budget", "note": "Spent", "open_tasks": "keep"}),
    );
    let DiffDoc::EntityPatch { rows } = h.render_diff(&cx, &stop).await.unwrap() else {
        panic!()
    };
    assert!(
        rows.iter()
            .any(|r| r.field == "reason" && r.after == json!("budget"))
    );
    apply(&h, &cx, &stop, 1).await.unwrap();
    let now = reload(&fx, &live).await;
    assert_eq!(now.status, CampaignStatus::Stopped);
    assert_eq!(now.stop.unwrap().reason.as_str(), "budget");
    // A guard that fails is a certain refusal and records nothing.
    let draft = fx.draft(&owner, "No channels").await;
    let plan = transition(&draft, "plan", Value::Null);
    assert_eq!(
        code(apply(&h, &cx, &plan, 1).await.unwrap_err()),
        ErrorCode::Conflict
    );
    assert_eq!(reload(&fx, &draft).await.status, CampaignStatus::Draft);
    // An illegal move is refused in validate and in apply.
    let bad = transition(&draft, "complete", Value::Null);
    assert!(matches!(
        validate(&h, &cx, &bad).await.unwrap_err(),
        ApplyError::Refused { .. }
    ));
    assert!(matches!(
        apply(&h, &cx, &bad, 1).await.unwrap_err(),
        ApplyError::Refused { .. }
    ));
    // A transition has nothing to edit.
    let launch = transition(&draft, "launch", Value::Null);
    assert_eq!(
        code(
            h.validate(&cx, &launch, Some(&json!({"x": 1})))
                .await
                .unwrap_err()
        ),
        ErrorCode::Forbidden
    );
}

#[tokio::test]
async fn an_intervening_goal_change_makes_older_goal_and_launch_proposals_stale() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Goal moves").await;
    let cx = fx.cx(member(1));
    let goal_proposal = commitment(
        &c,
        json!({}),
        json!({"metric_key": "MET-1", "target": 500.0, "due_date": "2026-12-30", "reason": "More"}),
    );
    let launch = transition(&c, "launch", Value::Null);
    fx.service
        .set_goal(
            &cx,
            &c.key,
            crate::support::cmd(
                json!({"metric_key": "MET-2", "target": 7.0, "due_date": "2026-12-30"}),
            ),
            None,
        )
        .await
        .unwrap();
    let error = apply(
        &handler(&fx, "campaigns.commitment"),
        &cx,
        &goal_proposal,
        1,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, ApplyError::Stale { .. }), "{error:?}");
    let error = apply(&handler(&fx, "campaigns.transition"), &cx, &launch, 1)
        .await
        .unwrap_err();
    assert!(matches!(error, ApplyError::Stale { .. }), "{error:?}");
    assert_eq!(reload(&fx, &c).await.status, CampaignStatus::Planned);
}

async fn deactivate(fx: &Fx, n: u128) {
    sqlx::query("UPDATE identity.\"user\" SET status = 'deactivated' WHERE id = $1")
        .bind(user(n).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_recorded_result_replays_whatever_the_world_looks_like_now() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Replay").await;
    let h = handler(&fx, "campaigns.commitment");
    let cx = fx.cx(member(1));
    // A change of owner and a goal on a catalog metric.
    let mut v = commitment(
        &c,
        json!({"owner": user(2)}),
        json!({"metric_key": "MET-2", "target": 8.0, "due_date": "2026-12-30", "reason": "Why"}),
    );
    let applied = apply(&h, &cx, &v, 1).await.unwrap();
    v.applied = Some(applied.clone());
    // The new owner leaves and the metric is retired.
    deactivate(&fx, 2).await;
    fx.catalog.remove("MET-2");
    assert_eq!(
        apply(&h, &cx, &v, 1).await.unwrap(),
        applied,
        "apply replays the recorded result"
    );
    assert_eq!(
        apply(&h, &cx, &v, 2).await.unwrap(),
        applied,
        "a later attempt too"
    );
    // Reverting restores the old owner and goal; its replay is as stable.
    fx.catalog.set("MET-2", "Signups", 3);
    let reverter = fx.cx(admin(9));
    let reverted = revert(&h, &reverter, &v, &applied, 1).await.unwrap();
    deactivate(&fx, 1).await;
    fx.catalog.remove("MET-1");
    assert_eq!(
        revert(&h, &reverter, &v, &applied, 1).await.unwrap(),
        reverted,
        "revert replays the recorded result"
    );
}
