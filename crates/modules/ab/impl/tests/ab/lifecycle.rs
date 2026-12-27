//! A8: start, schedule, stop, extend, re-plan, phases, dependencies and QA (PRD-08 5.1
//! ABT-FR-02, ABT-FR-03, ABT-FR-35; plan D3, D6, D8, D15, D21).

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_ab_api::NewVariant;
use wrapt_ab_api::{
    AbError, ExperimentStatus, ExtendExperiment, QaCheck, ReplanExperiment, StopExperiment,
    StopReason, UpdateExperiment,
};

use crate::registry::errors;
use crate::support::{Fx, SYSTEM, admin, guest, member, number_of, user};

fn stop(reason: StopReason) -> StopExperiment {
    StopExperiment {
        reason,
        text: Some("Enough data".into()),
    }
}

async fn patch(fx: &Fx, key: &str, who: u128, p: UpdateExperiment) -> Result<(), AbError> {
    fx.service
        .update(&fx.cx(member(who)), key, p, None)
        .await
        .map(|_| ())
}

fn weights(a: f64, b: f64) -> Vec<NewVariant> {
    ["A", "B"]
        .iter()
        .zip([a, b])
        .map(|(k, w)| NewVariant {
            key: (*k).into(),
            name: if *k == "A" {
                "Monthly first".into()
            } else {
                "Annual first".into()
            },
            description: if *k == "A" {
                "Today's pricing page".into()
            } else {
                "Annual plan on top".into()
            },
            weight: w,
        })
        .collect()
}

async fn salts(fx: &Fx, key: &str) -> Vec<(i64, String, bool)> {
    sqlx::query("SELECT p.n, p.salt, p.ended_at IS NOT NULL AS ended FROM experiments.phase p JOIN experiments.experiment e ON e.id = p.experiment_id WHERE e.number = $1 ORDER BY p.n")
        .bind(number_of(key))
        .fetch_all(fx.test.admin()).await.unwrap()
        .iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect()
}

#[tokio::test]
async fn start_creates_phase_one_with_a_fresh_salt_and_emits_started() {
    let fx = Fx::new().await;
    let key = fx.approved().await;
    let other = fx.approved().await;
    fx.sql(&other, "overlap_ok = true").await;
    // Only the owner (or a reviewer) starts; an agent never does.
    assert_eq!(
        fx.service
            .start(&fx.cx(member(2)), &key, None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    assert_eq!(
        fx.service
            .start(&fx.cx(guest(3)), &key, None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    assert_eq!(
        fx.service
            .start(&fx.agent_cx(1), &key, None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    assert_eq!(fx.status(&key).await, "review");
    let e = fx
        .service
        .start(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(e.status, ExperimentStatus::Running);
    assert_eq!(e.phase, 1);
    assert!(e.started_at.is_some());
    let phases = salts(&fx, &key).await;
    assert_eq!(phases.len(), 1);
    assert_eq!(phases[0].0, 1);
    assert_eq!(phases[0].1.len(), 16);
    assert!(
        phases[0]
            .1
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    let salt: String =
        sqlx::query_scalar("SELECT salt FROM experiments.experiment WHERE number = $1")
            .bind(number_of(&key))
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(salt, phases[0].1);
    // Two experiments never share a salt.
    fx.service
        .start(&fx.cx(member(1)), &other, None)
        .await
        .unwrap();
    assert_ne!(salts(&fx, &other).await[0].1, salt);
    assert_eq!(fx.outbox("ab.experiment.started").await.len(), 2);
    assert_eq!(fx.activity(&key, "ab.experiment.started").await, 1);
    // Starting twice is a state conflict.
    assert_eq!(
        fx.service
            .start(&fx.cx(member(1)), &key, None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
}

#[tokio::test]
async fn only_an_approved_review_starts() {
    let fx = Fx::new().await;
    let draft = fx.ready().await;
    assert_eq!(
        fx.service
            .start(&fx.cx(member(1)), &draft, None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    fx.service
        .submit(&fx.cx(member(1)), &draft, None)
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .start(&fx.cx(member(1)), &draft, None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    // An unbound flag blocks the start even after approval.
    let key = fx.approved().await;
    fx.sql(&key, "flag_id = NULL").await;
    let e = errors(
        fx.service
            .start(&fx.cx(member(1)), &key, None)
            .await
            .unwrap_err(),
    );
    assert_eq!(e[0].pointer, "/checklist/flag");
    assert_eq!(fx.status(&key).await, "review");
}

#[tokio::test]
async fn an_approved_test_with_a_future_start_stays_in_review_and_starts_when_the_job_runs() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    let at = fx.in_days(2);
    patch(
        &fx,
        &key,
        1,
        UpdateExperiment {
            start_at: Some(Some(at)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    fx.service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert!(
        fx.jobs_of("ab.start_scheduled").await.is_empty(),
        "nothing is scheduled before approval"
    );
    fx.service
        .approve(&fx.cx(admin(4)), &key, None)
        .await
        .unwrap();
    let jobs = fx.jobs_of("ab.start_scheduled").await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].run_at, at);
    // `:start` before the date schedules instead of starting, and does not add a second job.
    let e = fx
        .service
        .start(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(e.status, ExperimentStatus::Review);
    assert_eq!(fx.jobs_of("ab.start_scheduled").await.len(), 1);
    // Nothing is due yet.
    fx.run_jobs(false).await;
    assert_eq!(fx.status(&key).await, "review");
    // The clock reaches the date.
    fx.run_jobs(true).await;
    let e = fx.get(&key).await;
    assert_eq!(e.status, ExperimentStatus::Running);
    assert_eq!(e.phase, 1);
    assert_eq!(e.approved_by, Some(user(4)));
}

#[tokio::test]
async fn a_scheduled_start_never_fires_without_a_persons_approval() {
    let fx = Fx::new().await;
    fx.setting("ab.self_approval", json!("no_review")).await;
    let key = fx.ready().await;
    patch(
        &fx,
        &key,
        1,
        UpdateExperiment {
            start_at: Some(Some(fx.in_days(1))),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // An agent's submission is not an approval: no job, no start.
    fx.service
        .submit(&fx.agent_cx(1), &key, None)
        .await
        .unwrap();
    assert!(fx.jobs_of("ab.start_scheduled").await.is_empty());
    fx.run_jobs(true).await;
    assert_eq!(fx.status(&key).await, "review");
    // Even a forged approval by the system, with a job, starts nothing.
    fx.sql(
        &key,
        &format!("review_state = 'approved', approved_by = '{SYSTEM}', approved_at = now()"),
    )
    .await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM experiments.experiment WHERE number = $1")
        .bind(number_of(&key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let start_at: String = sqlx::query_scalar("SELECT to_char(start_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') FROM experiments.experiment WHERE number = $1")
        .bind(number_of(&key)).fetch_one(fx.test.admin()).await.unwrap();
    fx.enqueue(
        "ab.start_scheduled",
        json!({"experiment_id": id, "start_at": start_at}),
    )
    .await;
    fx.run_jobs(true).await;
    let e = fx.get(&key).await;
    assert_eq!(e.status, ExperimentStatus::Review);
    assert!(e.start_blocked_reason.unwrap().contains("person"));
    // An agent cannot start it by hand either.
    assert_eq!(
        fx.service
            .start(&fx.agent_cx(1), &key, None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
}

#[tokio::test]
async fn a_dependency_blocks_the_start_until_it_stops() {
    let fx = Fx::new().await;
    let first = fx.running().await;
    let second = fx.ready().await;
    patch(
        &fx,
        &second,
        1,
        UpdateExperiment {
            starts_after: Some(vec![first.clone()]),
            overlap_ok: Some(true),
            start_at: Some(Some(fx.in_days(1))),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    fx.service
        .submit(&fx.cx(member(1)), &second, None)
        .await
        .unwrap();
    fx.service
        .approve(&fx.cx(admin(4)), &second, None)
        .await
        .unwrap();
    // By hand, before the date and the dependency: blocked.
    fx.clock.set(fx.in_days(2));
    let e = errors(
        fx.service
            .start(&fx.cx(member(1)), &second, None)
            .await
            .unwrap_err(),
    );
    assert_eq!(e[0].pointer, "/starts_after");
    assert!(e[0].message.contains(&first), "{e:?}");
    // The job leaves it in review and says why.
    fx.run_jobs(false).await;
    let e = fx.get(&second).await;
    assert_eq!(e.status, ExperimentStatus::Review);
    assert!(e.start_blocked_reason.unwrap().contains(&first));
    // Stopping the dependency wakes the dependent, which then starts.
    fx.service
        .stop(
            &fx.cx(member(1)),
            &first,
            stop(StopReason::ReachedPlan),
            None,
        )
        .await
        .unwrap();
    fx.run_jobs(false).await;
    let e = fx.get(&second).await;
    assert_eq!(e.status, ExperimentStatus::Running);
    assert_eq!(e.start_blocked_reason, None);
}

#[tokio::test]
async fn stop_takes_a_reason_from_the_owner_or_a_reviewer_and_enqueues_one_final_refresh() {
    let fx = Fx::new().await;
    // The metric store answers, so the final job can write its snapshot.
    crate::snapshots::sums(&fx, 3_000, 120, 130, 10.0);
    let key = fx.running().await;
    assert_eq!(
        fx.service
            .stop(&fx.cx(member(2)), &key, stop(StopReason::Business), None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    assert_eq!(
        fx.service
            .stop(&fx.cx(guest(3)), &key, stop(StopReason::Business), None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    let e = fx
        .service
        .stop(&fx.cx(admin(4)), &key, stop(StopReason::Invalid), None)
        .await
        .unwrap();
    assert_eq!(e.status, ExperimentStatus::Stopped);
    assert_eq!(e.stop_reason, Some(StopReason::Invalid));
    assert_eq!(e.stopped_reason_text.as_deref(), Some("Enough data"));
    assert!(e.stopped_at.is_some());
    // The last phase ends with the test.
    assert!(salts(&fx, &key).await.iter().all(|p| p.2));
    // Exactly one final refresh, in the same transaction.
    let jobs = fx.jobs_of("ab.refresh").await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].args["final"], true);
    assert_eq!(jobs[0].args["experiment_id"], e.id.as_uuid().to_string());
    // A second stop is a conflict and adds no job.
    assert_eq!(
        fx.service
            .stop(&fx.cx(admin(4)), &key, stop(StopReason::Invalid), None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    assert_eq!(fx.jobs_of("ab.refresh").await.len(), 1);
    // The job is registered and runs (Group 5 gives it work).
    let report = fx.run_jobs(false).await;
    assert!(report.by_kind.contains_key("ab.refresh"), "{report:?}");
    // Event and activity carry the reason and the origin task.
    let row = fx.outbox("ab.experiment.stopped").await.pop().unwrap();
    let payload: serde_json::Value = row.get("payload");
    assert_eq!(payload["reason"], "invalid");
    assert!(payload["origin_task"].as_str().unwrap().starts_with("T-"));
    assert_eq!(fx.activity(&key, "ab.experiment.stopped").await, 1);
    // Only a running test stops.
    let draft = fx.ready().await;
    assert_eq!(
        fx.service
            .stop(&fx.cx(member(1)), &draft, stop(StopReason::Business), None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    // A failed stop leaves no job behind: still exactly one.
    assert_eq!(fx.jobs_of("ab.refresh").await.len(), 1);
}

#[tokio::test]
async fn extend_changes_the_end_date_and_nothing_else() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let before = fx.get(&key).await;
    let new_end = fx.in_days(30);
    let ext = |end, reason: &str| ExtendExperiment {
        end_at: end,
        reason: reason.into(),
    };
    // A reason is required; the date must move later.
    assert_eq!(
        errors(
            fx.service
                .extend(&fx.cx(member(1)), &key, ext(new_end, " "), None)
                .await
                .unwrap_err()
        )[0]
        .pointer,
        "/reason"
    );
    assert_eq!(
        errors(
            fx.service
                .extend(&fx.cx(member(1)), &key, ext(fx.in_days(3), "Short"), None)
                .await
                .unwrap_err()
        )[0]
        .pointer,
        "/end_at"
    );
    assert_eq!(
        fx.service
            .extend(&fx.cx(member(2)), &key, ext(new_end, "More traffic"), None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    let after = fx
        .service
        .extend(
            &fx.cx(member(1)),
            &key,
            ext(new_end, "More traffic needed"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(after.end_at, Some(new_end));
    let mut expected = before.clone();
    expected.end_at = Some(new_end);
    expected.version = after.version;
    expected.updated_at = after.updated_at;
    assert_eq!(after, expected, "only the end date moved");
    assert_eq!(salts(&fx, &key).await.len(), 1, "no new phase");
    let payload: serde_json::Value = fx
        .outbox("ab.experiment.extended")
        .await
        .pop()
        .unwrap()
        .get("payload");
    assert_eq!(payload["reason"], "More traffic needed");
    assert_eq!(fx.activity(&key, "ab.experiment.extended").await, 1);
    // A draft cannot be extended; `PATCH` is not the way for a running test either.
    let draft = fx.ready().await;
    assert_eq!(
        fx.service
            .extend(&fx.cx(member(1)), &draft, ext(new_end, "x"), None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    let e = errors(
        patch(
            &fx,
            &key,
            1,
            UpdateExperiment {
                end_at: Some(Some(fx.in_days(40))),
                ..Default::default()
            },
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(e[0].pointer, "/end_at");
}

#[tokio::test]
async fn replan_records_the_last_viewed_snapshot_and_is_refused_after_a_decision_grade_one() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM experiments.experiment WHERE number = $1")
        .bind(number_of(&key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let plan = |n: i64, reason: &str| ReplanExperiment {
        planned_units_per_arm: n,
        reason: reason.into(),
    };
    // Without a viewed snapshot nothing is recorded as seen.
    let e = fx
        .service
        .replan(
            &fx.cx(member(1)),
            &key,
            plan(12_000, "Traffic is lower"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(e.planned_units_per_arm, Some(12_000));
    let viewed: Option<wrapt_core::Timestamp> = sqlx::query_scalar(
        "SELECT last_snapshot_viewed_at FROM experiments.replan WHERE experiment_id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(viewed, None);
    let payload: serde_json::Value = fx
        .outbox("ab.experiment.replanned")
        .await
        .pop()
        .unwrap()
        .get("payload");
    assert_eq!(payload["after_view"], false);
    assert_eq!(payload["from_units_per_arm"], 10_000);

    // A person looked at an interim result, then the plan changed.
    let seen = fx.in_days(-1);
    sqlx::query("INSERT INTO experiments.result_snapshot (id, experiment_id, computed_at, kind, stats, viewed_at) VALUES (gen_random_uuid(), $1, now(), 'scheduled', '{}', $2), (gen_random_uuid(), $1, now(), 'scheduled', '{}', NULL)")
        .bind(id).bind(seen).execute(fx.test.admin()).await.unwrap();
    fx.service
        .replan(
            &fx.cx(member(1)),
            &key,
            plan(15_000, "Effect is smaller"),
            None,
        )
        .await
        .unwrap();
    let rows: Vec<(i64, Option<wrapt_core::Timestamp>, i64)> = sqlx::query("SELECT new_units, last_snapshot_viewed_at, old_units FROM experiments.replan WHERE experiment_id = $1 ORDER BY declared_at, id")
        .bind(id).fetch_all(fx.test.admin()).await.unwrap()
        .iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect();
    assert_eq!(rows, [(12_000, None, 10_000), (15_000, Some(seen), 12_000)]);
    let payload: serde_json::Value = fx
        .outbox("ab.experiment.replanned")
        .await
        .pop()
        .unwrap()
        .get("payload");
    assert_eq!(payload["after_view"], true);

    // Validation and roles.
    assert_eq!(
        errors(
            fx.service
                .replan(&fx.cx(member(1)), &key, plan(0, "x"), None)
                .await
                .unwrap_err()
        )[0]
        .pointer,
        "/planned_units_per_arm"
    );
    assert_eq!(
        errors(
            fx.service
                .replan(&fx.cx(member(1)), &key, plan(100, ""), None)
                .await
                .unwrap_err()
        )[0]
        .pointer,
        "/reason"
    );
    assert_eq!(
        fx.service
            .replan(&fx.cx(member(2)), &key, plan(100, "x"), None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );

    // Once a decision-grade snapshot exists the plan is closed.
    sqlx::query("INSERT INTO experiments.result_snapshot (id, experiment_id, computed_at, kind, stats, decision_grade) VALUES (gen_random_uuid(), $1, now(), 'decision_grade', '{}', true)")
        .bind(id).execute(fx.test.admin()).await.unwrap();
    assert_eq!(
        fx.service
            .replan(&fx.cx(member(1)), &key, plan(20_000, "Too late"), None)
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    assert_eq!(fx.get(&key).await.planned_units_per_arm, Some(15_000));
    assert_eq!(fx.activity(&key, "ab.experiment.replanned").await, 2);
}

#[tokio::test]
async fn changing_weights_while_running_starts_a_new_phase_with_a_new_salt() {
    let fx = Fx::new().await;
    let key = fx.approved().await;
    fx.sql(&key, "coverage = 0.5").await;
    fx.service
        .start(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    let first = salts(&fx, &key).await;
    // A new phase needs the reason.
    let e = errors(
        patch(
            &fx,
            &key,
            1,
            UpdateExperiment {
                variants: Some(weights(0.6, 0.4)),
                ..Default::default()
            },
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(e[0].pointer, "/phase_reason");
    patch(
        &fx,
        &key,
        1,
        UpdateExperiment {
            variants: Some(weights(0.6, 0.4)),
            phase_reason: Some("Shift traffic to the winner".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let e = fx.get(&key).await;
    assert_eq!(e.phase, 2);
    assert_eq!(
        e.variants.iter().map(|v| v.weight).collect::<Vec<_>>(),
        [0.6, 0.4]
    );
    let phases = salts(&fx, &key).await;
    assert_eq!(phases.len(), 2);
    assert_eq!(phases[0], (1, first[0].1.clone(), true), "phase 1 ended");
    assert_eq!(phases[1].0, 2);
    assert_ne!(phases[1].1, phases[0].1, "a fresh salt");
    assert!(!phases[1].2);
    let salt: String =
        sqlx::query_scalar("SELECT salt FROM experiments.experiment WHERE number = $1")
            .bind(number_of(&key))
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(salt, phases[1].1);
    let reason: String = sqlx::query_scalar("SELECT reason FROM experiments.phase p JOIN experiments.experiment e ON e.id = p.experiment_id WHERE e.number = $1 AND p.n = 2").bind(number_of(&key)).fetch_one(fx.test.admin()).await.unwrap();
    assert_eq!(reason, "Shift traffic to the winner");
    // QA marks survive a weight change.
    assert!(e.variants.iter().all(|v| v.qa_checked_at.is_some()));
    let payload: serde_json::Value = fx
        .outbox("ab.experiment.phase_started")
        .await
        .pop()
        .unwrap()
        .get("payload");
    assert_eq!(payload["phase"], 2);
    assert_eq!(fx.activity(&key, "ab.experiment.phase_started").await, 1);

    // Raising coverage keeps the phase (and its salt) and records the new coverage.
    patch(
        &fx,
        &key,
        1,
        UpdateExperiment {
            coverage: Some(0.8),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(fx.get(&key).await.phase, 2);
    assert_eq!(salts(&fx, &key).await, phases);
    let cov: f64 = sqlx::query_scalar("SELECT p.coverage::float8 FROM experiments.phase p JOIN experiments.experiment e ON e.id = p.experiment_id WHERE e.number = $1 AND p.n = 2").bind(number_of(&key)).fetch_one(fx.test.admin()).await.unwrap();
    assert!((cov - 0.8).abs() < 1e-9);
    // Lowering it, or changing the targeting, does not.
    patch(
        &fx,
        &key,
        1,
        UpdateExperiment {
            coverage: Some(0.4),
            phase_reason: Some("Cut exposure".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(fx.get(&key).await.phase, 3);
    patch(
        &fx,
        &key,
        1,
        UpdateExperiment {
            condition: Some(Some(json!({"country": {"$eq": "NO"}}))),
            phase_reason: Some("Norway only".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(fx.get(&key).await.phase, 4);
    assert_eq!(salts(&fx, &key).await.len(), 4);
}

#[tokio::test]
async fn a_running_test_keeps_its_structure_and_its_analysis_mode() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    // analysis_mode is fixed from the start.
    let e = errors(
        patch(
            &fx,
            &key,
            1,
            UpdateExperiment {
                analysis_mode: Some(wrapt_ab_api::AnalysisMode::Sequential),
                ..Default::default()
            },
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(e[0].pointer, "/analysis_mode");
    // So are arms (only weights move), metrics, the plan and the surface.
    let mut renamed = weights(0.5, 0.5);
    renamed[1].name = "Something else".into();
    assert!(
        patch(
            &fx,
            &key,
            1,
            UpdateExperiment {
                variants: Some(renamed),
                phase_reason: Some("x".into()),
                ..Default::default()
            }
        )
        .await
        .is_err()
    );
    assert!(
        patch(
            &fx,
            &key,
            1,
            UpdateExperiment {
                planned_units_per_arm: Some(Some(1)),
                ..Default::default()
            }
        )
        .await
        .is_err()
    );
    // Words may change, by the owner or a reviewer only.
    patch(
        &fx,
        &key,
        1,
        UpdateExperiment {
            title: Some("Annual plan first, round two".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        patch(
            &fx,
            &key,
            2,
            UpdateExperiment {
                title: Some("Hijack".into()),
                ..Default::default()
            }
        )
        .await
        .unwrap_err(),
        AbError::Forbidden
    );
    assert_eq!(fx.get(&key).await.phase, 1);
}

#[tokio::test]
async fn qa_marks_an_arm_and_the_preview_link_forces_it() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    let cx = fx.cx(member(1));
    let e = fx.get(&key).await;
    let b = e.variants.iter().find(|v| v.key == "B").unwrap();
    assert_eq!(b.preview_url, format!("?hx_force={key}:B"));
    let e = fx
        .service
        .qa(
            &cx,
            &key,
            QaCheck {
                variant_key: "B".into(),
                checked: false,
            },
            None,
        )
        .await
        .unwrap();
    assert!(
        e.variants
            .iter()
            .find(|v| v.key == "B")
            .unwrap()
            .qa_checked_at
            .is_none()
    );
    assert!(
        e.variants
            .iter()
            .find(|v| v.key == "A")
            .unwrap()
            .qa_checked_at
            .is_some()
    );
    let e = fx
        .service
        .qa(
            &fx.cx(admin(4)),
            &key,
            QaCheck {
                variant_key: "B".into(),
                checked: true,
            },
            None,
        )
        .await
        .unwrap();
    let b = e.variants.iter().find(|v| v.key == "B").unwrap();
    assert_eq!(b.qa_checked_at, Some(fx.now_ts()));
    let by: Uuid = sqlx::query_scalar("SELECT qa_checked_by FROM experiments.variant v JOIN experiments.experiment e ON e.id = v.experiment_id WHERE e.number = $1 AND v.key = 'B'").bind(number_of(&key)).fetch_one(fx.test.admin()).await.unwrap();
    assert_eq!(by, user(4).as_uuid());
    // Unknown arms, strangers and guests.
    assert_eq!(
        errors(
            fx.service
                .qa(
                    &cx,
                    &key,
                    QaCheck {
                        variant_key: "D".into(),
                        checked: true
                    },
                    None
                )
                .await
                .unwrap_err()
        )[0]
        .pointer,
        "/variant_key"
    );
    assert_eq!(
        fx.service
            .qa(
                &fx.cx(member(2)),
                &key,
                QaCheck {
                    variant_key: "A".into(),
                    checked: true
                },
                None
            )
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    assert_eq!(
        fx.service
            .qa(
                &fx.cx(guest(3)),
                &key,
                QaCheck {
                    variant_key: "A".into(),
                    checked: true
                },
                None
            )
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
}

/// The shared update path refuses an agent on anything but a draft or one in review,
/// so a running experiment changes only through a proposal.
#[tokio::test]
async fn an_agent_may_not_update_a_running_experiment() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let before = fx.get(&key).await;
    let payloads = |fx: &Fx| {
        let pool = fx.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM experiments.payload")
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let payloads_before = payloads(&fx).await;
    let raise = || UpdateExperiment {
        coverage: Some(0.9),
        phase_reason: Some("Open it to everyone".into()),
        ..Default::default()
    };

    let refused = fx
        .service
        .update(&fx.agent_cx(1), &key, raise(), Some(before.version))
        .await
        .unwrap_err();
    assert_eq!(refused, AbError::Forbidden);
    let after = fx.get(&key).await;
    assert_eq!(after.version, before.version);
    assert_eq!(after.coverage, before.coverage);
    assert_eq!(payloads(&fx).await, payloads_before);

    // The owner, a person, keeps the right.
    let updated = fx
        .service
        .update(&fx.cx(member(1)), &key, raise(), Some(before.version))
        .await
        .unwrap();
    assert!((updated.coverage - 0.9).abs() < 1e-9);

    // An agent still edits a draft.
    let draft = fx.ready().await;
    let got = fx.get(&draft).await;
    fx.service
        .update(
            &fx.agent_cx(1),
            &draft,
            UpdateExperiment {
                title: Some("Annual plan first (agent)".into()),
                ..Default::default()
            },
            Some(got.version),
        )
        .await
        .unwrap();
}
