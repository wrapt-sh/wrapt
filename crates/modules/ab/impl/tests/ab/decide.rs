//! A16: decisions (PRD-08 ABT-FR-28 to 30; plan D22, D24).

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_ab_api::{
    AbError, AcknowledgeAlert, AlertId, DecideExperiment, DecisionOutcome, ExperimentStatus,
    IterateExperiment, StopExperiment, StopReason,
};
use wrapt_core::Version;

use crate::support::{Fx, admin, member, number_of};

fn decide(outcome: DecisionOutcome) -> DecideExperiment {
    DecideExperiment {
        outcome,
        variant_key: (outcome == DecisionOutcome::Ship).then(|| "B".to_owned()),
        rationale: "Annual first lifts upgrades without hurting retention.".into(),
        meeting_ref: None,
        note_ref: None,
        early_decision_reason: None,
    }
}

async fn stopped(fx: &Fx) -> String {
    let key = fx.running().await;
    fx.service
        .stop(
            &fx.cx(member(1)),
            &key,
            StopExperiment {
                reason: StopReason::ReachedPlan,
                text: None,
            },
            None,
        )
        .await
        .unwrap();
    key
}

/// Inserts a snapshot of the experiment; the primary metric is shaped as the list reads it.
async fn snapshot(
    fx: &Fx,
    key: &str,
    kind: &str,
    decision_grade: bool,
    (lift, lo, hi): (f64, f64, f64),
    verdict: &str,
    minutes_after_stop: i64,
) -> Uuid {
    let id = Uuid::now_v7();
    let stats = json!({
        "label": kind,
        "primary": {"metric": "Signup rate", "variant_key": "B", "lift": lift, "ci_low": lo,
                    "ci_high": hi, "p_value": 0.04, "verdict": verdict},
        "metrics": [{"metric": "Signup rate", "role": "primary", "arms": [], "comparisons": []}]
    });
    sqlx::query(
        "INSERT INTO experiments.result_snapshot (id, experiment_id, phase, computed_at, kind, stats, decision_grade)
         SELECT $1, e.id, 1, e.stopped_at + make_interval(mins => $3::int), $2, $4, $5
         FROM experiments.experiment e WHERE e.number = $6",
    )
    .bind(id)
    .bind(kind)
    .bind(i32::try_from(minutes_after_stop).unwrap())
    .bind(stats)
    .bind(decision_grade)
    .bind(number_of(key))
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

async fn graded(fx: &Fx, key: &str) -> Uuid {
    snapshot(
        fx,
        key,
        "decision_grade",
        true,
        (0.04, -0.02, 0.10),
        "inconclusive",
        1,
    )
    .await
}

fn task_calls(fx: &Fx) -> Vec<wrapt_tasks_api::CreateTask> {
    fx.tasks.calls.lock().unwrap().clone()
}

#[tokio::test]
async fn a_rationale_is_required_and_nothing_is_created_without_it() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    let mut input = decide(DecisionOutcome::Ship);
    input.rationale = "   ".into();
    let errors = crate::registry::errors(
        fx.service
            .decide(&fx.cx(member(1)), &key, input, None)
            .await
            .unwrap_err(),
    );
    assert_eq!(errors[0].pointer, "/rationale");
    assert!(task_calls(&fx).is_empty());
    assert_eq!(fx.get(&key).await.status, ExperimentStatus::Stopped);
}

#[tokio::test]
async fn the_decision_keeps_the_frozen_snapshot_and_the_latest_look_and_stays_inconclusive() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    let frozen = graded(&fx, &key).await;
    // A later look is significant, but the decision-grade snapshot is the authority (M5).
    let latest = snapshot(
        &fx,
        &key,
        "on_demand",
        false,
        (0.20, 0.05, 0.35),
        "significant_positive",
        30,
    )
    .await;
    let done = fx
        .service
        .decide(&fx.cx(member(1)), &key, decide(DecisionOutcome::Ship), None)
        .await
        .unwrap();
    let d = &done.decision;
    assert_eq!(d.decision_grade_snapshot_id.unwrap().as_uuid(), frozen);
    assert_eq!(d.latest_snapshot_id.unwrap().as_uuid(), latest);
    assert_eq!(d.verdict.as_deref(), Some("inconclusive"));
    assert!(!d.replanned_after_view);
    assert!(d.early_decision_reason.is_none());
    assert_eq!(done.experiment.status, ExperimentStatus::Decided);
    assert_eq!(done.experiment.decision.as_ref().unwrap().id, d.id);
    // The event carries the authoritative result.
    let event = &fx.outbox("ab.experiment.decided").await[0];
    let payload: Value = event.get("payload");
    assert_eq!(payload["primary_result"]["decision_grade"], true);
    assert_eq!(payload["primary_result"]["lift"], 0.04);
}

#[tokio::test]
async fn deciding_before_a_decision_grade_result_needs_a_reason() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    snapshot(
        &fx,
        &key,
        "scheduled",
        false,
        (0.1, 0.0, 0.2),
        "inconclusive",
        1,
    )
    .await;
    let cx = fx.cx(member(1));
    let errors = crate::registry::errors(
        fx.service
            .decide(&cx, &key, decide(DecisionOutcome::Rollback), None)
            .await
            .unwrap_err(),
    );
    assert_eq!(errors[0].pointer, "/early_decision_reason");
    let mut input = decide(DecisionOutcome::Rollback);
    input.early_decision_reason = Some("The CEO needs an answer before the board meeting.".into());
    let done = fx.service.decide(&cx, &key, input, None).await.unwrap();
    assert!(done.decision.decision_grade_snapshot_id.is_none());
    assert!(done.decision.latest_snapshot_id.is_some());
    assert_eq!(
        done.decision.early_decision_reason.as_deref(),
        Some("The CEO needs an answer before the board meeting.")
    );
}

#[tokio::test]
async fn an_open_srm_alert_blocks_the_decision_until_it_is_acknowledged() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    let alert = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO experiments.alert (id, experiment_id, kind, opened_at)
         SELECT $1, id, 'srm', now() FROM experiments.experiment WHERE number = $2",
    )
    .bind(alert)
    .bind(number_of(&key))
    .execute(fx.test.admin())
    .await
    .unwrap();
    let cx = fx.cx(member(1));
    let errors = crate::registry::errors(
        fx.service
            .decide(&cx, &key, decide(DecisionOutcome::Ship), None)
            .await
            .unwrap_err(),
    );
    assert_eq!(errors[0].pointer, "/alerts");
    // A reason is required for this kind.
    let alert_id = AlertId::from_uuid(alert);
    assert!(matches!(
        fx.service
            .acknowledge_alert(&cx, &key, alert_id, AcknowledgeAlert { reason: None })
            .await,
        Err(AbError::Invalid(_))
    ));
    // Someone else cannot acknowledge it.
    assert_eq!(
        fx.service
            .acknowledge_alert(
                &fx.cx(member(2)),
                &key,
                alert_id,
                AcknowledgeAlert {
                    reason: Some("x".into())
                }
            )
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    let acked = fx
        .service
        .acknowledge_alert(
            &cx,
            &key,
            alert_id,
            AcknowledgeAlert {
                reason: Some("The 52/48 split came from a bot filter that is fixed.".into()),
            },
        )
        .await
        .unwrap();
    assert!(acked.resolved_at.is_some());
    assert!(acked.ack_by.is_some());
    let resolved = fx.outbox("ab.alert.resolved").await;
    assert_eq!(resolved.len(), 1);
    let payload: Value = resolved[0].get("payload");
    assert_eq!(payload["acknowledged"], true);
    // Acknowledging twice is a conflict.
    assert_eq!(
        fx.service
            .acknowledge_alert(
                &cx,
                &key,
                alert_id,
                AcknowledgeAlert {
                    reason: Some("again".into())
                }
            )
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    fx.service
        .decide(&cx, &key, decide(DecisionOutcome::Ship), None)
        .await
        .unwrap();
}

async fn force_values(fx: &Fx, key: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT r.value FROM experiments.flag_rule r JOIN experiments.experiment e ON e.id = r.experiment_id
         WHERE e.number = $1 AND r.kind = 'force'",
    )
    .bind(number_of(key))
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn ship_creates_the_rollout_and_the_removal_task_once_and_switches_the_flag() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    assert_eq!(force_values(&fx, &key).await, vec![json!(false)]);
    let cx = fx.cx(member(1));
    let done = fx
        .service
        .decide(&cx, &key, decide(DecisionOutcome::Ship), None)
        .await
        .unwrap();
    let id = fx.get(&key).await.id.as_uuid();

    let calls = task_calls(&fx);
    assert_eq!(calls.len(), 2);
    assert!(
        calls
            .iter()
            .all(|c| c.mode == Some(wrapt_tasks_api::Mode::Create))
    );
    assert!(
        calls
            .iter()
            .all(|c| c.source.as_ref().unwrap().reference == key)
    );
    assert_eq!(calls[0].title, format!("Roll out {key} variant B to 100%"));
    assert_eq!(
        calls[0].idempotency_key.as_deref(),
        Some(format!("ab:{id}:decision:ship:1").as_str())
    );
    assert_eq!(
        calls[1].title,
        format!("Remove flag `flag-{}`", number_of(&key))
    );
    assert_eq!(
        calls[1].idempotency_key.as_deref(),
        Some(format!("ab:{id}:decision:ship:2").as_str())
    );
    // Due 14 days after the rollout task was created.
    let due = calls[1].due_date.unwrap().to_string();
    assert_eq!(due, fx.in_days(14).to_string()[..10]);

    // follow_up links, and the archive rule reads the removal task.
    let e = fx.get(&key).await;
    let follow_ups: Vec<_> = e.links.iter().filter(|l| l.kind == "follow_up").collect();
    assert_eq!(follow_ups.len(), 2);
    assert_eq!(done.tasks.len(), 2);
    let removal =
        fx.tasks.by_idempotency.lock().unwrap()[&format!("ab:{id}:decision:ship:2")].clone();
    assert_eq!(e.removal_task.as_deref(), Some(removal.as_str()));

    // The flag serves the shipped value.
    assert_eq!(force_values(&fx, &key).await, vec![json!(true)]);

    // A retry cannot create more.
    assert_eq!(
        fx.service
            .decide(&cx, &key, decide(DecisionOutcome::Ship), None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    assert_eq!(fx.tasks.by_idempotency.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn two_decisions_at_once_create_each_task_once() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    let cx = fx.cx(member(1));
    let (a, b) = tokio::join!(
        fx.service
            .decide(&cx, &key, decide(DecisionOutcome::Ship), None),
        fx.service
            .decide(&cx, &key, decide(DecisionOutcome::Ship), None)
    );
    assert_eq!([a.is_ok(), b.is_ok()].iter().filter(|x| **x).count(), 1);
    assert_eq!(fx.tasks.by_idempotency.lock().unwrap().len(), 2);
    assert_eq!(fx.tasks.tasks.lock().unwrap().len(), 3);
    let decisions: i64 = sqlx::query_scalar("SELECT count(*) FROM experiments.decision")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(decisions, 1);
}

#[tokio::test]
async fn ship_needs_a_non_control_variant() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    for variant in [None, Some("A"), Some("Z")] {
        let mut input = decide(DecisionOutcome::Ship);
        input.variant_key = variant.map(str::to_owned);
        let errors = crate::registry::errors(
            fx.service
                .decide(&fx.cx(member(1)), &key, input, None)
                .await
                .unwrap_err(),
        );
        assert_eq!(errors[0].pointer, "/variant_key", "{variant:?}");
    }
    assert!(task_calls(&fx).is_empty());
}

#[tokio::test]
async fn rollback_creates_only_the_removal_task_and_keeps_the_control() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    let done = fx
        .service
        .decide(
            &fx.cx(member(1)),
            &key,
            decide(DecisionOutcome::Rollback),
            None,
        )
        .await
        .unwrap();
    let calls = task_calls(&fx);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].title,
        format!("Remove flag `flag-{}`", number_of(&key))
    );
    let id = fx.get(&key).await.id.as_uuid();
    assert_eq!(
        calls[0].idempotency_key.as_deref(),
        Some(format!("ab:{id}:decision:rollback:1").as_str())
    );
    assert_eq!(done.tasks.len(), 1);
    assert!(done.experiment.removal_task.is_some());
    assert_eq!(force_values(&fx, &key).await, vec![json!(false)]);
    assert!(done.decision.variant_key.is_none());
}

#[tokio::test]
async fn iterate_creates_no_task_and_the_iteration_is_a_prefilled_draft() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    let cx = fx.cx(member(1));
    // Not yet decided: no iteration.
    assert_eq!(
        fx.service
            .iterate(&cx, &key, IterateExperiment::default())
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    fx.service
        .decide(&cx, &key, decide(DecisionOutcome::Iterate), None)
        .await
        .unwrap();
    assert!(task_calls(&fx).is_empty());
    let origin = fx.get(&key).await.origin_task.key;
    let draft = fx
        .service
        .iterate(&cx, &key, IterateExperiment::default())
        .await
        .unwrap();
    assert_eq!(draft.status, ExperimentStatus::Draft);
    assert_eq!(draft.origin_task.key, origin);
    assert_eq!(draft.title, "Annual plan first (iteration)");
    assert_eq!(draft.variants.len(), 2);
    assert_eq!(draft.hypothesis, fx.get(&key).await.hypothesis);
    let link = draft.links.iter().find(|l| l.kind == "iterates").unwrap();
    assert_eq!(
        (link.direction.as_str(), link.key.as_str()),
        ("out", key.as_str())
    );
    // The origin shows both experiments.
    let both = fx.service.summary_for_task(&cx, &origin).await.unwrap();
    assert_eq!(both.len(), 2);
}

#[tokio::test]
async fn meeting_and_note_are_linked() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    let (_, meeting) = fx
        .register(wrapt_core::refs::Prefix::new("M"), "Pricing review")
        .await;
    let (_, note) = fx
        .register(wrapt_core::refs::Prefix::new("N"), "AB readout")
        .await;
    let mut input = decide(DecisionOutcome::Rollback);
    input.meeting_ref = Some(format!("M-{meeting}"));
    input.note_ref = Some(format!("N-{note}"));
    let done = fx
        .service
        .decide(&fx.cx(member(1)), &key, input, None)
        .await
        .unwrap();
    let links = &done.experiment.links;
    assert!(
        links
            .iter()
            .any(|l| l.kind == "discussed_in" && l.key == format!("M-{meeting}"))
    );
    assert!(
        links
            .iter()
            .any(|l| l.kind == "attached" && l.key == format!("N-{note}"))
    );
    assert_eq!(
        done.decision.meeting_ref.as_deref(),
        Some(format!("M-{meeting}").as_str())
    );
    // A reference that is not there is a field error.
    let key2 = stopped(&fx).await;
    graded(&fx, &key2).await;
    let mut bad = decide(DecisionOutcome::Rollback);
    bad.meeting_ref = Some("M-9999".into());
    let errors = crate::registry::errors(
        fx.service
            .decide(&fx.cx(member(1)), &key2, bad, None)
            .await
            .unwrap_err(),
    );
    assert_eq!(errors[0].pointer, "/meeting_ref");
}

#[tokio::test]
async fn the_decided_event_summary_and_list_carry_the_decision() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    let cx = fx.cx(member(1));
    let origin = fx.get(&key).await.origin_task.key;
    let mut input = decide(DecisionOutcome::Ship);
    input.rationale = "x".repeat(400);
    fx.service.decide(&cx, &key, input, None).await.unwrap();

    let events = fx.outbox("ab.experiment.decided").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["origin_task"], origin);
    assert_eq!(payload["outcome"], "ship");
    assert_eq!(payload["variant_key"], "B");
    assert_eq!(
        payload["rationale_excerpt"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        280
    );
    assert_eq!(payload["primary_result"]["metric"], "Signup rate");
    assert_eq!(fx.activity(&key, "ab.experiment.decided").await, 1);

    let summaries = fx.service.summary_for_task(&cx, &origin).await.unwrap();
    assert_eq!(summaries[0].decision, Some(DecisionOutcome::Ship));
    assert_eq!(summaries[0].status, ExperimentStatus::Decided);
}

#[tokio::test]
async fn deciding_a_running_test_stops_it_first() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let cx = fx.cx(member(1));
    // No decision-grade result yet: a reason is needed.
    assert!(matches!(
        fx.service
            .decide(&cx, &key, decide(DecisionOutcome::Rollback), None)
            .await,
        Err(AbError::Invalid(_))
    ));
    assert_eq!(fx.get(&key).await.status, ExperimentStatus::Running);
    let mut input = decide(DecisionOutcome::Rollback);
    input.early_decision_reason = Some("The feature is being removed.".into());
    let done = fx.service.decide(&cx, &key, input, None).await.unwrap();
    let e = done.experiment;
    assert_eq!(e.status, ExperimentStatus::Decided);
    assert_eq!(e.stop_reason, Some(StopReason::Business));
    assert!(e.stopped_at.is_some());
    assert_eq!(fx.outbox("ab.experiment.stopped").await.len(), 1);
    assert_eq!(fx.outbox("ab.experiment.decided").await.len(), 1);
    // The final refresh job the stop enqueues exists.
    assert_eq!(fx.jobs_of(wrapt_ab::REFRESH).await.len(), 1);
}

#[tokio::test]
async fn only_the_owner_a_reviewer_or_an_admin_decides_and_never_an_agent() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    for cx in [fx.cx(member(2)), fx.agent_cx(1)] {
        assert_eq!(
            fx.service
                .decide(&cx, &key, decide(DecisionOutcome::Ship), None)
                .await
                .unwrap_err(),
            AbError::Forbidden
        );
    }
    assert_eq!(
        fx.service
            .decide(
                &fx.cx(member(1)),
                &key,
                decide(DecisionOutcome::Ship),
                Some(Version::INITIAL)
            )
            .await
            .unwrap_err()
            .to_string(),
        AbError::VersionConflict {
            current: fx.get(&key).await.version
        }
        .to_string()
    );
    fx.service
        .decide(&fx.cx(admin(4)), &key, decide(DecisionOutcome::Ship), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_result_of_an_earlier_phase_does_not_stand_for_the_current_phase() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let cx = fx.cx(member(1));
    // Phase 2 starts (new weights); the stopped test's snapshots below belong to phase 1.
    let variants = [
        ("A", "Monthly first", "Today's pricing page", 0.6),
        ("B", "Annual first", "Annual plan on top", 0.4),
    ]
    .map(|(k, n, d, w)| wrapt_ab_api::NewVariant {
        key: k.into(),
        name: n.into(),
        description: d.into(),
        weight: w,
    })
    .to_vec();
    fx.service
        .update(
            &cx,
            &key,
            wrapt_ab_api::UpdateExperiment {
                variants: Some(variants),
                phase_reason: Some("Shift traffic".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(fx.get(&key).await.phase, 2);
    fx.service
        .stop(
            &cx,
            &key,
            StopExperiment {
                reason: StopReason::Business,
                text: None,
            },
            None,
        )
        .await
        .unwrap();
    graded(&fx, &key).await; // a phase-1 decision-grade snapshot

    let errors = crate::registry::errors(
        fx.service
            .decide(&cx, &key, decide(DecisionOutcome::Rollback), None)
            .await
            .unwrap_err(),
    );
    assert_eq!(errors[0].pointer, "/early_decision_reason");
    let mut input = decide(DecisionOutcome::Rollback);
    input.early_decision_reason = Some("Phase 2 has no result yet but we must decide.".into());
    let done = fx.service.decide(&cx, &key, input, None).await.unwrap();
    assert!(done.decision.decision_grade_snapshot_id.is_none());
    assert!(done.decision.latest_snapshot_id.is_none());
}

// ---- a rejected decision creates no task ---------------------------------------

#[tokio::test]
async fn a_stale_expected_version_creates_no_follow_up_task() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    let stale = Version::INITIAL;
    assert_ne!(fx.get(&key).await.version, stale);
    let refused = fx
        .service
        .decide(
            &fx.cx(member(1)),
            &key,
            decide(DecisionOutcome::Ship),
            Some(stale),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(refused, AbError::VersionConflict { .. }),
        "{refused:?}"
    );
    assert!(task_calls(&fx).is_empty(), "no task for a refused decision");
    assert!(fx.tasks.by_idempotency.lock().unwrap().is_empty());
    assert_eq!(fx.get(&key).await.status, ExperimentStatus::Stopped);
}

#[tokio::test]
async fn competing_decisions_leave_only_the_winners_follow_up_tasks() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    let cx = fx.cx(member(1));
    let version = Some(fx.get(&key).await.version);
    let (ship, rollback) = tokio::join!(
        fx.service
            .decide(&cx, &key, decide(DecisionOutcome::Ship), version),
        fx.service
            .decide(&cx, &key, decide(DecisionOutcome::Rollback), version)
    );
    assert_eq!(
        [ship.is_ok(), rollback.is_ok()]
            .iter()
            .filter(|x| **x)
            .count(),
        1
    );
    let (outcome, count) = if ship.is_ok() {
        ("ship", 2)
    } else {
        ("rollback", 1)
    };
    let keys: Vec<String> = fx
        .tasks
        .by_idempotency
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(keys.len(), count, "{keys:?}");
    assert!(
        keys.iter()
            .all(|k| k.contains(&format!(":decision:{outcome}:"))),
        "{keys:?}"
    );
    assert_eq!(fx.tasks.tasks.lock().unwrap().len(), count + 1);
}

#[tokio::test]
async fn a_failed_inline_follow_up_is_completed_once_by_the_job() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    let cx = fx.cx(member(1));
    // Tasks is down when the decision is recorded.
    fx.tasks
        .fail_creates
        .store(100, std::sync::atomic::Ordering::SeqCst);
    let done = fx
        .service
        .decide(&cx, &key, decide(DecisionOutcome::Ship), None)
        .await
        .unwrap();
    assert_eq!(done.experiment.status, ExperimentStatus::Decided);
    assert!(done.tasks.is_empty());
    assert!(fx.tasks.by_idempotency.lock().unwrap().is_empty());
    assert_eq!(fx.jobs_of("ab.decision_follow_ups").await.len(), 1);

    // Tasks is back: the job creates the tasks, links them and records the removal task.
    fx.tasks
        .fail_creates
        .store(0, std::sync::atomic::Ordering::SeqCst);
    fx.run_jobs(true).await;
    assert_eq!(fx.tasks.by_idempotency.lock().unwrap().len(), 2);
    assert_eq!(fx.tasks.tasks.lock().unwrap().len(), 3);
    let e = fx.get(&key).await;
    assert_eq!(e.links.iter().filter(|l| l.kind == "follow_up").count(), 2);
    let id = e.id.as_uuid();
    let removal =
        fx.tasks.by_idempotency.lock().unwrap()[&format!("ab:{id}:decision:ship:2")].clone();
    assert_eq!(e.removal_task.as_deref(), Some(removal.as_str()));

    // A second run of the same step finds the tasks and changes nothing.
    fx.run_jobs(true).await;
    assert_eq!(fx.tasks.by_idempotency.lock().unwrap().len(), 2);
    assert_eq!(fx.tasks.tasks.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn the_decision_snapshot_stays_the_frozen_one_after_a_later_refresh() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    // No decision yet: nothing to return.
    assert!(
        fx.service
            .decision_snapshot(&fx.cx(member(1)), &key)
            .await
            .unwrap()
            .is_none()
    );
    let frozen = graded(&fx, &key).await;
    fx.service
        .decide(&fx.cx(member(1)), &key, decide(DecisionOutcome::Ship), None)
        .await
        .unwrap();
    // A refresh after the decision: the newest snapshot is no longer the frozen one.
    let later = snapshot(
        &fx,
        &key,
        "on_demand",
        false,
        (0.20, 0.05, 0.35),
        "significant_positive",
        90,
    )
    .await;
    let results = fx.service.results(&fx.cx(member(1)), &key).await.unwrap();
    assert!(results.snapshots.iter().all(|s| s.id.as_uuid() != frozen));
    assert!(results.snapshots.iter().any(|s| s.id.as_uuid() == later));

    let s = fx
        .service
        .decision_snapshot(&fx.cx(member(1)), &key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.id.as_uuid(), frozen);
    assert!(s.decision_grade);
    assert!((s.stats.primary.as_ref().unwrap().lift - 0.04).abs() < 1e-9);
}

#[tokio::test]
async fn a_decision_without_a_decision_grade_result_has_no_decision_snapshot() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    let mut input = decide(DecisionOutcome::Rollback);
    input.early_decision_reason = Some("The offer was withdrawn.".into());
    fx.service
        .decide(&fx.cx(member(1)), &key, input, None)
        .await
        .unwrap();
    assert!(
        fx.service
            .decision_snapshot(&fx.cx(member(1)), &key)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn the_decision_snapshot_follows_the_read_authorization_and_an_unknown_key_is_not_found() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    graded(&fx, &key).await;
    fx.service
        .decide(&fx.cx(member(1)), &key, decide(DecisionOutcome::Ship), None)
        .await
        .unwrap();
    assert!(matches!(
        fx.service
            .decision_snapshot(&fx.cx(member(1)), "AB-9999")
            .await,
        Err(AbError::NotFound)
    ));
    assert!(matches!(
        fx.service
            .decision_snapshot(&fx.cx(crate::support::guest(3)), &key)
            .await,
        Err(AbError::Forbidden | AbError::NotFound)
    ));
}
