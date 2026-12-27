//! A18: the `ab.change` proposal handler (plan D19), driven directly with hand-built
//! proposal views as the CRM's handler tests do. The shell's gate and review API are exercised
//! against the assembled app in `crates/apps/app/tests/mcp/mcp_ab.rs`.

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_ab_api::{
    DecisionOutcome, ExperimentStatus, FlagType, KillFlag, StopExperiment, StopReason,
};
use wrapt_core::{Actor, Ctx, ErrorCode, Version};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, Operation, PolicyFloor,
    ProposalClass, ProposalId, ProposalState, ProposalView, RevertCall, Settled, Target, Validated,
};

use crate::flags::{force, make_flag, rules};
use crate::support::{Fx, admin, member, number_of};

fn handler(fx: &Fx) -> Arc<dyn ApplyHandler> {
    wrapt_ab::apply_handlers(&fx.late)
        .into_iter()
        .find(|h| h.kind() == "ab.change")
        .unwrap()
}

fn proposer(fx: &Fx) -> Actor {
    fx.agent_cx(1).actor().clone()
}

struct Subject {
    key: String,
    id: Uuid,
    version: Version,
}

async fn experiment(fx: &Fx, key: &str) -> Subject {
    let e = fx.get(key).await;
    Subject {
        key: e.key,
        id: e.id.as_uuid(),
        version: e.version,
    }
}

async fn flag_subject(fx: &Fx, slug: &str) -> Subject {
    let f = make_flag(fx, slug, FlagType::Boolean, json!(false)).await;
    Subject {
        key: f.key,
        id: f.id.as_uuid(),
        version: f.version,
    }
}

#[allow(clippy::needless_pass_by_value)]
fn view(fx: &Fx, target: &Subject, op: &str, input: Value) -> ProposalView {
    view_with(
        fx,
        target,
        json!({"op": op, "base_version": target.version, "input": input}),
    )
}

fn view_with(fx: &Fx, target: &Subject, payload: Value) -> ProposalView {
    let actor = proposer(fx);
    ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: "ab.change".into(),
        class: ProposalClass::EntityPatch,
        state: ProposalState::Pending,
        target: Some(Target {
            reference: target.key.parse().unwrap(),
            id: target.id,
        }),
        base_version: Some(target.version),
        payload,
        edits: None,
        validated: None,
        applied: None,
        created_by: actor.user_id(),
        proposer: actor,
    }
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

fn stop_input() -> Value {
    json!({"reason": "business", "text": "Priorities changed."})
}

fn extend_input(fx: &Fx) -> Value {
    json!({"end_at": fx.in_days(30), "reason": "Traffic is lower than planned."})
}

#[tokio::test]
async fn the_kind_is_registered_as_an_entity_patch() {
    let fx = Fx::new().await;
    let handlers = wrapt_ab::apply_handlers(&fx.late);
    let kinds: Vec<_> = handlers.iter().map(|h| (h.kind(), h.class())).collect();
    assert_eq!(kinds, [("ab.change", ProposalClass::EntityPatch)]);
}

#[tokio::test]
async fn every_op_validates_with_the_review_floor_and_the_current_version() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let e = experiment(&fx, &key).await;
    let f = flag_subject(&fx, "pricing-annual-default").await;
    let h = handler(&fx);
    let cx = fx.agent_cx(1);
    let rows: Vec<(ProposalView, &str)> = vec![
        (view(&fx, &e, "stop", stop_input()), "status"),
        (view(&fx, &e, "extend", extend_input(&fx)), "end_at"),
        (
            view(
                &fx,
                &e,
                "replan",
                json!({"planned_units_per_arm": 20000, "reason": "Lower traffic."}),
            ),
            "planned_units_per_arm",
        ),
        (
            view(
                &fx,
                &e,
                "decide",
                json!({"outcome": "rollback", "rationale": "Guardrail trend.", "early_decision_reason": "Board deadline."}),
            ),
            "decision",
        ),
        (
            view(
                &fx,
                &f,
                "flag_rules",
                json!({"environment": "production", "rules": [{"kind": "force", "value": true}], "reason": "Ship it."}),
            ),
            "rules",
        ),
        (
            view(
                &fx,
                &f,
                "flag_state",
                json!({"action": "kill", "environment": "production", "reason": "Incident."}),
            ),
            "killed",
        ),
    ];
    for (v, field) in rows {
        let ok = validate(&h, &cx, &v)
            .await
            .unwrap_or_else(|e| panic!("{}: {e:?}", v.payload));
        assert_eq!(ok.policy_floor, Some(PolicyFloor::Review), "{}", v.payload);
        assert_eq!(ok.version, v.base_version, "{}", v.payload);
        assert!(
            ok.fields.iter().any(|f| f == field),
            "{} {:?}",
            v.payload,
            ok.fields
        );
        assert!(
            ok.current.contains_key(field),
            "{} {:?}",
            v.payload,
            ok.current
        );
    }
}

#[tokio::test]
async fn a_stale_base_version_fails_validation_and_apply() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let e = experiment(&fx, &key).await;
    let h = handler(&fx);
    let v = view(&fx, &e, "extend", extend_input(&fx));
    // A person edits the experiment after the agent read it.
    fx.service
        .extend(
            &fx.cx(member(1)),
            &key,
            wrapt_ab_api::ExtendExperiment {
                end_at: fx.in_days(20),
                reason: "Earlier".into(),
            },
            None,
        )
        .await
        .unwrap();
    let stale = validate(&h, &fx.agent_cx(1), &v).await.unwrap_err();
    assert!(matches!(stale, ApplyError::Stale { .. }), "{stale:?}");
    let stale = apply(&h, &fx.cx(admin(4)), &v, 1).await.unwrap_err();
    assert!(matches!(stale, ApplyError::Stale { .. }), "{stale:?}");
}

#[tokio::test]
async fn validate_refuses_an_op_the_lifecycle_does_not_admit() {
    let fx = Fx::new().await;
    let key = fx.ready().await; // a draft
    let e = experiment(&fx, &key).await;
    let h = handler(&fx);
    let v = view(&fx, &e, "stop", stop_input());
    match validate(&h, &fx.agent_cx(1), &v).await.unwrap_err() {
        ApplyError::Refused { code, .. } => assert_eq!(code, ErrorCode::Conflict),
        other => panic!("{other:?}"),
    }
    let bad = view_with(
        &fx,
        &e,
        json!({"op": "launch", "base_version": e.version, "input": {}}),
    );
    match validate(&h, &fx.agent_cx(1), &bad).await.unwrap_err() {
        ApplyError::Refused { code, .. } => assert_eq!(code, ErrorCode::ValidationFailed),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn applying_a_stop_runs_the_service_path_as_the_approving_person() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let e = experiment(&fx, &key).await;
    let h = handler(&fx);
    let v = view(&fx, &e, "stop", stop_input());
    let applied = apply(&h, &fx.cx(admin(4)), &v, 1).await.unwrap();
    let after = fx.get(&key).await;
    assert_eq!(after.status, ExperimentStatus::Stopped);
    assert_eq!(after.stop_reason, Some(StopReason::Business));
    assert_eq!(applied.version, Some(after.version));
    // The stop is audited as the approving person, not the agent.
    assert_eq!(fx.activity(&key, "ab.experiment.stopped").await, 1);
    let by: Uuid =
        sqlx::query_scalar("SELECT updated_by FROM experiments.experiment WHERE number = $1")
            .bind(number_of(&key))
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(by, crate::support::user(4).as_uuid());
}

#[tokio::test]
async fn applying_an_extend_and_a_replan() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let h = handler(&fx);
    let cx = fx.cx(admin(4));
    let e = experiment(&fx, &key).await;
    let end = fx.in_days(40);
    let v = view(
        &fx,
        &e,
        "extend",
        json!({"end_at": end, "reason": "Slow traffic."}),
    );
    apply(&h, &cx, &v, 1).await.unwrap();
    let after = fx.get(&key).await;
    assert_eq!(after.end_at, Some(end));
    let e = experiment(&fx, &key).await;
    let v = view(
        &fx,
        &e,
        "replan",
        json!({"planned_units_per_arm": 25000, "reason": "Lower traffic."}),
    );
    apply(&h, &cx, &v, 1).await.unwrap();
    assert_eq!(fx.get(&key).await.planned_units_per_arm, Some(25000));
}

#[tokio::test]
async fn applying_a_decide_records_the_decision_as_the_approving_person() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let e = experiment(&fx, &key).await;
    let h = handler(&fx);
    let v = view(
        &fx,
        &e,
        "decide",
        json!({"outcome": "rollback", "rationale": "Guardrail trend.", "early_decision_reason": "Board deadline."}),
    );
    // The service itself refuses an agent's decision.
    let refused = fx
        .service
        .decide(
            &fx.agent_cx(1),
            &key,
            wrapt_ab_api::DecideExperiment {
                outcome: DecisionOutcome::Rollback,
                variant_key: None,
                rationale: "x".into(),
                meeting_ref: None,
                note_ref: None,
                early_decision_reason: Some("y".into()),
            },
            Some(e.version),
        )
        .await;
    assert!(refused.is_err());
    apply(&h, &fx.cx(admin(4)), &v, 1).await.unwrap();
    let after = fx.get(&key).await;
    assert_eq!(after.status, ExperimentStatus::Decided);
    assert_eq!(
        after.decision.unwrap().decided_by.id,
        crate::support::user(4)
    );
}

#[tokio::test]
async fn flag_rule_and_kill_changes_apply_and_revert() {
    let fx = Fx::new().await;
    let f = flag_subject(&fx, "pricing-annual-default").await;
    let h = handler(&fx);
    let cx = fx.cx(admin(4));

    // Rules: a first set, then a second one that the revert undoes.
    let first = view(
        &fx,
        &f,
        "flag_rules",
        json!({"environment": "production", "rules": [{"kind": "force", "value": true}]}),
    );
    apply(&h, &cx, &first, 1).await.unwrap();
    let now = fx.flags.get_flag(&cx, &f.key).await.unwrap();
    let f2 = Subject {
        key: f.key.clone(),
        id: f.id,
        version: now.version,
    };
    let second = view(
        &fx,
        &f2,
        "flag_rules",
        json!({"environment": "production", "rules": [{"kind": "rollout", "value": true, "coverage": 0.25}]}),
    );
    let applied = apply(&h, &cx, &second, 1).await.unwrap();
    let hand = |flag: &wrapt_ab_api::Flag| {
        flag.environments
            .iter()
            .find(|e| e.environment == "production")
            .unwrap()
            .rules
            .iter()
            .map(|r| (r.kind, r.coverage))
            .collect::<Vec<_>>()
    };
    let changed = fx.flags.get_flag(&cx, &f.key).await.unwrap();
    assert_eq!(hand(&changed).len(), 1);
    assert_eq!(hand(&changed)[0].1, Some(0.25));
    let reverted = revert(&h, &cx, &second, &applied, 1).await.unwrap();
    let restored = fx.flags.get_flag(&cx, &f.key).await.unwrap();
    assert_eq!(hand(&restored)[0].1, None);
    assert_eq!(reverted.version, Some(restored.version));

    // Kill, then revert restores.
    let v = view(
        &fx,
        &Subject {
            version: restored.version,
            ..f2
        },
        "flag_state",
        json!({"action": "kill", "environment": "production", "reason": "Incident."}),
    );
    let applied = apply(&h, &cx, &v, 1).await.unwrap();
    assert!(fx.flags.get_flag(&cx, &f.key).await.unwrap().killed);
    revert(&h, &cx, &v, &applied, 1).await.unwrap();
    assert!(!fx.flags.get_flag(&cx, &f.key).await.unwrap().killed);

    // Restore, then revert kills again with the earlier value and reason.
    let now = fx.flags.get_flag(&cx, &f.key).await.unwrap();
    fx.flags
        .kill_flag(
            &cx,
            &f.key,
            KillFlag {
                environment: "staging".into(),
                value: Some(json!(true)),
                reason: "Earlier".into(),
            },
            Some(now.version),
        )
        .await
        .unwrap();
    let now = fx.flags.get_flag(&cx, &f.key).await.unwrap();
    let v = view(
        &fx,
        &Subject {
            key: f.key.clone(),
            id: f.id,
            version: now.version,
        },
        "flag_state",
        json!({"action": "restore", "environment": "staging"}),
    );
    let applied = apply(&h, &cx, &v, 1).await.unwrap();
    assert!(!fx.flags.get_flag(&cx, &f.key).await.unwrap().killed);
    revert(&h, &cx, &v, &applied, 1).await.unwrap();
    let again = fx.flags.get_flag(&cx, &f.key).await.unwrap();
    let staging = again
        .environments
        .iter()
        .find(|e| e.environment == "staging")
        .unwrap();
    assert!(staging.killed);
    assert_eq!(staging.kill_value, Some(json!(true)));
    assert_eq!(staging.kill_reason.as_deref(), Some("Earlier"));
}

#[tokio::test]
async fn stop_extend_replan_and_decide_do_not_revert() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let h = handler(&fx);
    let cx = fx.cx(admin(4));
    for (op, input) in [
        ("extend", extend_input(&fx)),
        (
            "replan",
            json!({"planned_units_per_arm": 22000, "reason": "Lower traffic."}),
        ),
        ("stop", stop_input()),
    ] {
        let e = experiment(&fx, &key).await;
        let v = view(&fx, &e, op, input);
        let applied = apply(&h, &cx, &v, 1).await.unwrap();
        let err = revert(&h, &cx, &v, &applied, 1).await.unwrap_err();
        assert_eq!(err, ApplyError::Unsupported, "{op}");
    }
    let e = experiment(&fx, &key).await;
    let v = view(
        &fx,
        &e,
        "decide",
        json!({"outcome": "iterate", "rationale": "Run another variant.", "early_decision_reason": "Board deadline."}),
    );
    let applied = apply(&h, &cx, &v, 1).await.unwrap();
    assert_eq!(
        revert(&h, &cx, &v, &applied, 1).await.unwrap_err(),
        ApplyError::Unsupported
    );
}

#[tokio::test]
async fn the_apply_ledger_makes_apply_idempotent_and_settle_fences() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let e = experiment(&fx, &key).await;
    let h = handler(&fx);
    let cx = fx.cx(admin(4));
    let v = view(&fx, &e, "extend", extend_input(&fx));
    let first = apply(&h, &cx, &v, 1).await.unwrap();
    let version = fx.get(&key).await.version;
    // The same operation again, even a later attempt, returns the recorded result unchanged.
    let again = apply(&h, &cx, &v, 2).await.unwrap();
    assert_eq!(again, first);
    assert_eq!(fx.get(&key).await.version, version);
    assert_eq!(fx.activity(&key, "ab.experiment.extended").await, 1);
    match h.settle(v.id, Operation::Apply, Attempt(3)).await.unwrap() {
        Settled::Applied(a) => assert_eq!(a, first),
        other => panic!("{other:?}"),
    }

    // Settle before any apply fences the attempt: it can no longer take effect.
    let e = experiment(&fx, &key).await;
    let fenced = view(&fx, &e, "stop", stop_input());
    assert_eq!(
        h.settle(fenced.id, Operation::Apply, Attempt(1))
            .await
            .unwrap(),
        Settled::NotApplied
    );
    assert_eq!(
        apply(&h, &cx, &fenced, 1).await.unwrap_err(),
        ApplyError::Fenced
    );
    assert_eq!(fx.get(&key).await.status, ExperimentStatus::Running);
    // A later generation is not fenced.
    apply(&h, &cx, &fenced, 2).await.unwrap();
    assert_eq!(fx.get(&key).await.status, ExperimentStatus::Stopped);
}

#[tokio::test]
async fn concurrent_applies_of_one_proposal_change_the_experiment_once() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let e = experiment(&fx, &key).await;
    let h = handler(&fx);
    let cx = fx.cx(admin(4));
    let v = view(&fx, &e, "extend", extend_input(&fx));
    let (a, b) = tokio::join!(apply(&h, &cx, &v, 1), apply(&h, &cx, &v, 1));
    assert_eq!(a.unwrap(), b.unwrap());
    assert_eq!(fx.activity(&key, "ab.experiment.extended").await, 1);
}

#[tokio::test]
async fn the_diff_shows_the_change_and_the_current_result() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let e = experiment(&fx, &key).await;
    let h = handler(&fx);
    let v = view(&fx, &e, "extend", extend_input(&fx));
    let DiffDoc::EntityPatch { rows } = h.render_diff(&fx.cx(admin(4)), &v).await.unwrap() else {
        panic!("not a patch");
    };
    let end = rows.iter().find(|r| r.field == "end_at").unwrap();
    assert_ne!(end.before, end.after);
    assert!(rows.iter().any(|r| r.field == "primary_result"), "{rows:?}");
    // A flag change shows the rules before and after, by environment.
    let f = flag_subject(&fx, "pricing-annual-default").await;
    let v = view(
        &fx,
        &f,
        "flag_rules",
        json!({"environment": "production", "rules": [{"kind": "force", "value": true}]}),
    );
    let DiffDoc::EntityPatch { rows } = h.render_diff(&fx.cx(admin(4)), &v).await.unwrap() else {
        panic!("not a patch");
    };
    let r = rows.iter().find(|r| r.field == "rules").unwrap();
    assert_eq!(r.before, json!([]));
    assert_eq!(r.after[0]["kind"], "force");
    let _ = (force(json!(true)), rules(vec![]));
}

#[tokio::test]
async fn reviewer_edits_are_refused() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let e = experiment(&fx, &key).await;
    let h = handler(&fx);
    let v = view(&fx, &e, "stop", stop_input());
    let edits = json!({"reason": "invalid"});
    let err = h
        .validate(&fx.cx(admin(4)), &v, Some(&edits))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            ApplyError::Refused {
                code: ErrorCode::ValidationFailed,
                ..
            }
        ),
        "{err:?}"
    );
    let _ = StopExperiment {
        reason: StopReason::Business,
        text: None,
    };
}

// ---- the change and its ledger record commit together --------------------------

/// Asserts the apply failed after its change and that, with the change and the record in one
/// transaction, a retry of the same generation applies once and `settle` returns the result.
async fn interrupted_apply(fx: &Fx, h: &Arc<dyn ApplyHandler>, v: &ProposalView) -> Applied {
    let cx = fx.cx(admin(4));
    wrapt_ab::testing::fail_apply_after_change(v.id.as_uuid());
    let failed = apply(h, &cx, v, 1).await.unwrap_err();
    assert!(matches!(failed, ApplyError::Unknown(_)), "{failed:?}");
    failed_change_is_not_live(fx, v).await;
    // Nothing was recorded, so settle does not see an applied change.
    let applied = apply(h, &cx, v, 1).await.unwrap();
    match h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap() {
        Settled::Applied(a) => assert_eq!(a, applied),
        other => panic!("{other:?}"),
    }
    applied
}

async fn failed_change_is_not_live(fx: &Fx, v: &ProposalView) {
    let key = v.target.as_ref().unwrap().reference.to_string();
    let op = v.payload["op"].as_str().unwrap();
    match op {
        "extend" => {
            let e = fx.get(&key).await;
            assert_eq!(e.version, v.base_version.unwrap(), "version moved");
            assert_ne!(
                e.end_at,
                serde_json::from_value(v.payload["input"]["end_at"].clone()).unwrap()
            );
            assert_eq!(fx.activity(&key, "ab.experiment.extended").await, 0);
        }
        "flag_state" => {
            let f = fx.flags.get_flag(&fx.cx(admin(4)), &key).await.unwrap();
            assert_eq!(f.version, v.base_version.unwrap(), "version moved");
            assert!(!f.killed, "the kill is live although the apply failed");
        }
        "decide" => {
            let e = fx.get(&key).await;
            assert_eq!(e.version, v.base_version.unwrap(), "version moved");
            assert_eq!(e.status, ExperimentStatus::Running);
            assert!(e.decision.is_none());
            assert!(fx.jobs_of("ab.decision_follow_ups").await.is_empty());
            assert!(fx.tasks.calls.lock().unwrap().is_empty());
        }
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn an_interrupted_extend_leaves_nothing_live_and_the_retry_applies_once() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let e = experiment(&fx, &key).await;
    let h = handler(&fx);
    let v = view(&fx, &e, "extend", extend_input(&fx));
    let applied = interrupted_apply(&fx, &h, &v).await;
    assert_eq!(fx.get(&key).await.version, applied.version.unwrap());
    assert_eq!(fx.activity(&key, "ab.experiment.extended").await, 1);
}

#[tokio::test]
async fn an_interrupted_flag_kill_leaves_nothing_live_and_the_retry_applies_once() {
    let fx = Fx::new().await;
    let f = flag_subject(&fx, "pricing-annual-default").await;
    let h = handler(&fx);
    let v = view(
        &fx,
        &f,
        "flag_state",
        json!({"action": "kill", "environment": "production", "reason": "Incident."}),
    );
    let applied = interrupted_apply(&fx, &h, &v).await;
    let cx = fx.cx(admin(4));
    let now = fx.flags.get_flag(&cx, &f.key).await.unwrap();
    assert!(now.killed);
    assert_eq!(Some(now.version), applied.version);
    // The recorded inverse still reverts it.
    revert(&h, &cx, &v, &applied, 1).await.unwrap();
    assert!(!fx.flags.get_flag(&cx, &f.key).await.unwrap().killed);
}

#[tokio::test]
async fn an_interrupted_decide_creates_no_decision_job_or_task() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let e = experiment(&fx, &key).await;
    let h = handler(&fx);
    let v = view(
        &fx,
        &e,
        "decide",
        json!({"outcome": "rollback", "rationale": "Guardrail trend.", "early_decision_reason": "Board deadline."}),
    );
    interrupted_apply(&fx, &h, &v).await;
    assert_eq!(fx.get(&key).await.status, ExperimentStatus::Decided);
}
