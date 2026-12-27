//! D4: random service operations agree with the same pure model as the SQL transitions.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
#[path = "../../../src/review/transitions.rs"]
mod transitions;
use proptest::prelude::*;
use serde_json::{Value, json};
use support::review::*;
use transitions::{Command, Model, Submission};
use wrapt_core::ErrorCode;
use wrapt_shell_api::{ApplyError, Proposal};

async fn sequence(steps: Vec<u8>) {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let mut proposals: Vec<(Proposal, Model)> = vec![];
    for (step, raw) in steps.into_iter().enumerate() {
        let op = raw % 8;
        if op == 0 || proposals.is_empty() {
            let t = fx.target(json!({"name":"A"})).await;
            let p = fx
                .service()
                .submit(
                    &fx.ctx(1),
                    draft(Some(&t), &format!("step-{step}"), "name", json!("B")),
                )
                .await
                .unwrap()
                .proposal;
            proposals.push((p, Model::submit(Submission::Reviewable)));
        } else {
            let i = usize::from(raw / 8) % proposals.len();
            let (p, m) = &mut proposals[i];
            let stored = fx.stored(p.id).await;
            let v = stored["version"].as_i64().unwrap();
            let key = p.key.to_string();
            match op {
                1 | 6 => {
                    let accepted = m.step(Command::Approve);
                    if accepted && op == 6 {
                        fx.handler.calls([if (raw / 8) % 2 == 0 {
                            CallMode::CrashBeforeCommit
                        } else {
                            CallMode::CrashAfterCommit
                        }]);
                        fx.drop_decision(&api, p, "approve", "u1", v).await;
                        assert!(m.step(Command::ApplyUnknown));
                    } else {
                        if accepted && raw >= 128 {
                            *fx.handler.controls.apply_error.lock().unwrap() =
                                Some(ApplyError::Refused {
                                    code: ErrorCode::Forbidden,
                                    message: "fixture failure".into(),
                                });
                        }
                        let r = api
                            .decide_proposal("u1", &key, "approve", json!({}), Some(v))
                            .await;
                        if accepted {
                            assert_eq!(r.status, 200, "{:?}", r.body);
                            assert!(m.step(if raw >= 128 {
                                Command::ApplyCertainError
                            } else {
                                Command::ApplyOk
                            }));
                        } else {
                            assert_eq!(r.status, 409);
                        }
                    }
                }
                2 => {
                    let accepted = m.step(Command::Reject);
                    let r = api
                        .decide_proposal(
                            "u1",
                            &key,
                            "reject",
                            json!({"reason_code":"wrong"}),
                            Some(v),
                        )
                        .await;
                    assert_eq!(r.status, if accepted { 200 } else { 409 });
                }
                3 => {
                    let accepted = m.step(Command::Withdraw);
                    let r = api
                        .decide_proposal("u1", &key, "withdraw", json!({}), Some(v))
                        .await;
                    assert_eq!(r.status, if accepted { 200 } else { 409 });
                }
                4 => {
                    fx.clock.advance(jiff::SignedDuration::from_hours(24 * 15));
                    fx.run_review_job("review.expire").await;
                    for (_, model) in &mut proposals {
                        model.step(Command::Expire);
                    }
                }
                5 => {
                    let accepted = m.step(Command::Retry);
                    let r = api
                        .decide_proposal("u1", &key, "retry", json!({}), Some(v))
                        .await;
                    if accepted {
                        assert_eq!(r.status, 200, "{:?}", r.body);
                        assert!(m.step(Command::ApplyOk));
                    } else {
                        assert_eq!(r.status, 409);
                    }
                }
                7 => {
                    fx.elapse_lease();
                    fx.reconcile().await;
                    for (_, model) in &mut proposals {
                        model.step(Command::SettleApplied);
                    }
                }
                _ => unreachable!(),
            }
        }
        for (p, m) in &proposals {
            let stored = fx.stored(p.id).await;
            assert_eq!(stored["state"], m.state.as_str(), "step {step}");
            assert_eq!(
                stored["decided_by"],
                json!(m.decided_by.map(|d| match d {
                    transitions::DecidedBy::User => "user",
                    transitions::DecidedBy::Policy => "policy",
                }))
            );
            assert_eq!(
                stored["op"],
                json!(m.op.map(|op| match op {
                    transitions::Intent::Apply => "apply",
                    transitions::Intent::Retry => "retry",
                    transitions::Intent::Revert => "revert",
                }))
            );
            let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(t) FROM shell.proposal_transition t WHERE proposal_id=$1 ORDER BY seq").bind(p.id.as_uuid()).fetch_all(fx.test.admin()).await.unwrap();
            let mut state = wrapt_shell_api::ProposalState::Pending;
            for (i, r) in rows.iter().enumerate() {
                assert_eq!(r["seq"], i + 1);
                let from = r["from_state"].as_str().unwrap().parse().unwrap();
                let to = r["to_state"].as_str().unwrap().parse().unwrap();
                assert_eq!(state, from);
                assert!(transitions::allowed(from, to));
                state = to;
            }
            assert_eq!(state, m.state);
            assert!(fx.effects(p.id).await <= 1);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases:16, max_shrink_iters:0, failure_persistence:None, ..ProptestConfig::default() })]
    #[test]
    fn review_database_random_sequences_match_model(steps in prop::collection::vec(any::<u8>(),12)) {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(sequence(steps));
    }
}
