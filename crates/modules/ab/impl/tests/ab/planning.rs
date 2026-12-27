//! A15: the power calculator, manual results and the CSV import (PRD-08 ABT-FR-17, ABT-FR-23,
//! section 13; plan D12, D23).

use serde_json::Value;
use wrapt_ab_api::{
    AbError, DecisionOutcome, ExperimentStatus, ManualArm, ManualMetric, ManualResults, MetricRole,
    PlanMetricRef, PlanMetricType, PlanSample, SnapshotKind, StopExperiment, StopReason,
};

use crate::support::{Fx, admin, member};

fn conversion(mde: Option<f64>, units: Option<u64>) -> PlanSample {
    PlanSample {
        metric_type: Some(PlanMetricType::Conversion),
        baseline: Some(0.0407),
        mde_rel: mde,
        units_per_arm: units,
        eligible_units_per_day: Some(690.0),
        ..Default::default()
    }
}

#[tokio::test]
async fn the_prd_worked_example_plans_7200_per_arm_at_24_percent_and_13_percent_at_23200() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let budget = fx
        .service
        .plan(&cx, conversion(None, Some(7_200)), None)
        .await
        .unwrap();
    let mde = budget.mde_relative.unwrap();
    assert!((0.22..=0.26).contains(&mde), "{mde}");
    assert_eq!(budget.units_per_arm, vec![7_200, 7_200]);

    let plan = fx
        .service
        .plan(&cx, conversion(Some(0.13), None), None)
        .await
        .unwrap();
    for n in &plan.units_per_arm {
        assert!((22_800..=23_600).contains(n), "{n}");
    }
    // About 46,000 visitors at 690 a day is 67 days: ten whole weeks, past the 6-week limit.
    assert_eq!(plan.duration_days, Some(70));
    assert_eq!(plan.weeks, Some(10));
    assert!(plan.exceeds_max_duration);
    assert_eq!(plan.max_duration_days, 42);
    assert!(plan.warning.as_deref().unwrap().contains("42"), "{plan:?}");
    assert!((plan.alpha_adjusted - 0.05).abs() < 1e-12);
}

#[tokio::test]
async fn without_eligible_units_per_day_the_plan_has_sizes_but_no_duration() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = conversion(Some(0.13), None);
    input.eligible_units_per_day = None;
    let plan = fx.service.plan(&cx, input, None).await.unwrap();
    assert!(
        (22_800..=23_600).contains(&plan.units_per_arm[0]),
        "{plan:?}"
    );
    assert_eq!(plan.total_units, plan.units_per_arm.iter().sum::<u64>());
    assert_eq!(plan.duration_days, None);
    assert_eq!(plan.weeks, None);
    assert!(!plan.exceeds_max_duration);
    assert!(
        plan.warning
            .as_deref()
            .unwrap()
            .contains("eligible units per day"),
        "{plan:?}"
    );
    let mut budget = conversion(None, Some(7_200));
    budget.eligible_units_per_day = None;
    let plan = fx.service.plan(&cx, budget, None).await.unwrap();
    assert!((0.22..=0.26).contains(&plan.mde_relative.unwrap()));
    assert_eq!(plan.duration_days, None);
    // Writing a plan to a draft needs the duration.
    let key = fx.ready().await;
    let mut input = conversion(Some(0.13), None);
    input.eligible_units_per_day = None;
    input.experiment = Some(key);
    let err = fx.service.plan(&cx, input, None).await.unwrap_err();
    assert!(
        matches!(err, AbError::Invalid(ref f) if f[0].pointer == "/eligible_units_per_day"),
        "{err:?}"
    );
}

#[tokio::test]
async fn duration_is_whole_weeks_with_a_minimum_of_seven_days_and_no_warning_inside_the_limit() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let plan = fx
        .service
        .plan(
            &cx,
            PlanSample {
                metric_type: Some(PlanMetricType::Conversion),
                baseline: Some(0.5),
                mde_rel: Some(0.5),
                eligible_units_per_day: Some(100_000.0),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(plan.duration_days, Some(7));
    assert!(!plan.exceeds_max_duration);
    assert!(plan.warning.is_none());
}

#[tokio::test]
async fn more_than_two_arms_test_each_treatment_at_alpha_over_k_minus_one() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut three = conversion(Some(0.13), None);
    three.arms = Some(3);
    let plan = fx.service.plan(&cx, three, None).await.unwrap();
    assert_eq!(plan.units_per_arm.len(), 3);
    assert!((plan.alpha_adjusted - 0.025).abs() < 1e-12);
    let two = fx
        .service
        .plan(&cx, conversion(Some(0.13), None), None)
        .await
        .unwrap();
    assert!(plan.units_per_arm[0] > two.units_per_arm[0]);
}

#[tokio::test]
async fn the_defaults_come_from_the_settings() {
    let fx = Fx::new().await;
    fx.setting(
        "ab.defaults",
        serde_json::json!({"alpha": 0.1, "power": 0.9, "ni_margin": 0.02, "max_duration_days": 14}),
    )
    .await;
    let plan = fx
        .service
        .plan(&fx.cx(member(1)), conversion(Some(0.13), None), None)
        .await
        .unwrap();
    assert_eq!(plan.max_duration_days, 14);
    assert!((plan.alpha - 0.1).abs() < 1e-12);
    assert!((plan.power - 0.9).abs() < 1e-12);
}

#[tokio::test]
async fn bad_inputs_are_field_errors_and_a_catalog_metric_is_unavailable() {
    let fx = Fx::with_metrics(false).await;
    let cx = fx.cx(member(1));
    let mut both = conversion(Some(0.13), Some(1000));
    both.baseline = None;
    let AbError::Invalid(errors) = fx.service.plan(&cx, both, None).await.unwrap_err() else {
        panic!("expected field errors");
    };
    let pointers: Vec<_> = errors.iter().map(|e| e.pointer.as_str()).collect();
    assert!(pointers.contains(&"/baseline"), "{pointers:?}");
    assert!(pointers.contains(&"/mde_rel"), "{pointers:?}");

    let mut metric = conversion(Some(0.13), None);
    metric.baseline = None;
    metric.metric = Some(PlanMetricRef {
        key: "signup_rate".into(),
        version: 3,
    });
    assert_eq!(
        fx.service.plan(&cx, metric, None).await.unwrap_err(),
        AbError::MetricsUnavailable
    );
}

#[tokio::test]
async fn the_plan_can_be_written_to_a_draft_which_the_checklist_reads() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    let mut input = conversion(Some(0.13), None);
    input.experiment = Some(key.clone());
    let plan = fx
        .service
        .plan(&fx.cx(member(1)), input.clone(), None)
        .await
        .unwrap();
    assert_eq!(plan.applied_to.as_deref(), Some(key.as_str()));
    let e = fx.get(&key).await;
    assert_eq!(
        e.planned_units_per_arm,
        Some(i64::try_from(*plan.units_per_arm.iter().max().unwrap()).unwrap())
    );
    assert!((e.mde_rel.unwrap() - 0.13).abs() < 1e-9);
    let end = e.end_at.unwrap().as_microsecond() - fx.now_ts().as_microsecond();
    assert_eq!(end, i64::from(plan.duration_days.unwrap()) * 86_400_000_000);
    let checklist = fx.service.checklist(&fx.cx(member(1)), &key).await.unwrap();
    assert!(
        checklist
            .items
            .iter()
            .find(|i| i.key == "plan")
            .is_some_and(|i| i.state == wrapt_ab_api::ChecklistState::Done),
        "{checklist:?}"
    );
    // Another member cannot write to it.
    assert_eq!(
        fx.service
            .plan(&fx.cx(member(2)), input, None)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
}

// ---- manual results ------------------------------------------------------------------------

pub(crate) fn ab14() -> ManualResults {
    ManualResults {
        metrics: vec![ManualMetric {
            metric: "Checkout starts per pricing visitor".into(),
            role: MetricRole::Primary,
            arms: vec![
                ManualArm {
                    variant_key: "A".into(),
                    units: 4_812,
                    conversions: Some(196),
                    sum: None,
                    sum_sq: None,
                },
                ManualArm {
                    variant_key: "B".into(),
                    units: 4_790,
                    conversions: Some(221),
                    sum: None,
                    sum_sq: None,
                },
            ],
        }],
    }
}

async fn stopped(fx: &Fx) -> String {
    let key = fx.running().await;
    fx.service
        .stop(
            &fx.cx(member(1)),
            &key,
            StopExperiment {
                reason: StopReason::EndDate,
                text: None,
            },
            None,
        )
        .await
        .unwrap();
    key
}

#[tokio::test]
async fn manual_counts_give_the_ab_14_numbers_as_a_manual_snapshot_the_list_shows() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    let snapshot = fx
        .service
        .manual_results(&fx.cx(member(1)), &key, ab14())
        .await
        .unwrap();
    assert_eq!(snapshot.kind, SnapshotKind::Manual);
    assert!(snapshot.decision_grade);
    assert_eq!(snapshot.stats.label, "Manual results");
    let primary = snapshot.stats.primary.as_ref().unwrap();
    assert_eq!(primary.variant_key, "B");
    assert!((primary.lift - 0.13).abs() < 0.01, "{}", primary.lift);
    assert!((primary.ci_low + 0.08).abs() < 0.02, "{}", primary.ci_low);
    assert!((primary.ci_high - 0.35).abs() < 0.02, "{}", primary.ci_high);
    assert_eq!(primary.verdict, "inconclusive");
    assert!(snapshot.srm_p.unwrap() > 0.5);

    // The list and the per-task summary show it, as a decision-grade number.
    let cx = fx.cx(member(1));
    let summaries = fx
        .service
        .summary_for_task(&cx, &fx.get(&key).await.origin_task.key)
        .await
        .unwrap();
    let shown = summaries[0].primary_result.as_ref().unwrap();
    assert!((shown.lift - primary.lift).abs() < 1e-12);
    assert_eq!(shown.grade, wrapt_ab_api::ResultGrade::DecisionGrade);

    // Labelled, audited and announced.
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type = 'ab.experiment.updated' AND subject_ref = $1 AND payload->'changes' ? 'manual_results'",
    )
    .bind(&key)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(audited, 1);
    assert!(fx.activity(&key, "ab.experiment.updated").await >= 1);
    let refreshed = fx.outbox("ab.result.refreshed").await;
    assert_eq!(refreshed.len(), 1);
    let payload: Value = sqlx::Row::get(&refreshed[0], "payload");
    assert_eq!(payload["kind"], "manual");
    assert_eq!(payload["decision_grade"], true);
}

#[tokio::test]
async fn manual_results_are_refused_for_a_running_automatic_experiment_and_bad_counts() {
    let fx = Fx::new().await;
    let key = stopped(&fx).await;
    let running = fx.running().await;
    assert_eq!(
        fx.service
            .manual_results(&fx.cx(member(1)), &running, ab14())
            .await
            .unwrap_err(),
        AbError::Conflict { existing: None }
    );
    let mut bad = ab14();
    bad.metrics[0].arms[1].conversions = Some(9_999);
    let AbError::Invalid(errors) = fx
        .service
        .manual_results(&fx.cx(member(1)), &key, bad)
        .await
        .unwrap_err()
    else {
        panic!("expected field errors");
    };
    assert_eq!(errors[0].pointer, "/metrics/0/arms/1/conversions");
    let mut missing = ab14();
    missing.metrics[0].arms.pop();
    assert!(matches!(
        fx.service
            .manual_results(&fx.cx(member(1)), &key, missing)
            .await,
        Err(AbError::Invalid(_))
    ));
    let mut two_primaries = ab14();
    let again = two_primaries.metrics[0].clone();
    two_primaries.metrics.push(again);
    assert!(matches!(
        fx.service
            .manual_results(&fx.cx(member(1)), &key, two_primaries)
            .await,
        Err(AbError::Invalid(_))
    ));
    // Only the owner, a reviewer or an admin enters results.
    assert_eq!(
        fx.service
            .manual_results(&fx.cx(member(2)), &key, ab14())
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    fx.service
        .manual_results(&fx.cx(admin(4)), &key, ab14())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_running_manual_experiment_takes_interim_manual_results() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    fx.sql(&key, "results_mode = 'manual'").await;
    fx.service
        .submit(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    fx.service
        .approve(&fx.cx(admin(4)), &key, None)
        .await
        .unwrap();
    fx.service
        .start(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    let snapshot = fx
        .service
        .manual_results(&fx.cx(member(1)), &key, ab14())
        .await
        .unwrap();
    assert!(!snapshot.decision_grade);
    assert_eq!(fx.get(&key).await.status, ExperimentStatus::Running);
}

// ---- import --------------------------------------------------------------------------------

const HEADER: &str = "title,task_key,hypothesis,metric,variants,units_A,conv_A,units_B,conv_B,start,end,decision,rationale";

async fn counts(fx: &Fx) -> (i64, i64, i64) {
    let one = |sql: &'static str| {
        let admin = fx.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(&admin)
                .await
                .unwrap()
        }
    };
    (
        one("SELECT count(*) FROM experiments.experiment").await,
        one("SELECT count(*) FROM experiments.result_snapshot").await,
        one("SELECT count(*) FROM experiments.decision").await,
    )
}

#[tokio::test]
async fn a_dry_run_reports_row_errors_and_writes_nothing() {
    let fx = Fx::new().await;
    let task = fx.task("todo").await;
    let csv = format!(
        "{HEADER}\n\
         Annual first,,\"If annual is first then upgrades rise because it is cheaper.\",Checkout start rate,Control|Annual first,4812,196,4790,221,2026-09-01,2026-09-21,ship B,Rolled out\n\
         Bad counts,{task},If x then y because z,Signups,Control|Variant,100,150,100,20,2026-09-01,2026-09-21,,\n\
         Unknown task,T-9999,If x then y because z,Signups,Control|Variant,1000,100,1000,120,2026-09-01,2026-09-21,,\n\
         Dates reversed,,If x then y because z,Signups,Control|Variant,1000,100,1000,120,2026-09-21,2026-09-01,sideways,why\n"
    );
    let before = counts(&fx).await;
    let report = fx
        .service
        .import(&fx.cx(member(1)), &csv, false)
        .await
        .unwrap();
    assert!(!report.committed);
    assert_eq!((report.valid, report.invalid), (1, 3));
    assert!(report.rows[0].errors.is_empty());
    assert!((report.rows[0].lift.unwrap() - 0.13).abs() < 0.01);
    let pointers = |i: usize| -> Vec<String> {
        report.rows[i]
            .errors
            .iter()
            .map(|e| e.pointer.clone())
            .collect()
    };
    assert_eq!(pointers(1), vec!["/rows/3/conv_A"]);
    assert_eq!(pointers(2), vec!["/rows/4/task_key"]);
    assert_eq!(pointers(3), vec!["/rows/5/end", "/rows/5/decision"]);
    assert!(report.rows.iter().all(|r| r.experiment.is_none()));
    assert_eq!(counts(&fx).await, before);
    assert!(
        fx.tasks.calls.lock().unwrap().is_empty(),
        "a dry run creates no task"
    );
}

#[tokio::test]
async fn a_commit_with_problems_writes_nothing_and_a_clean_commit_creates_everything() {
    let fx = Fx::new().await;
    let task = fx.task("todo").await;
    let bad = format!(
        "{HEADER}\nBad,{task},If x then y because z,Signups,Control|Variant,100,150,100,20,2026-09-01,2026-09-21,,\n"
    );
    let before = counts(&fx).await;
    assert!(matches!(
        fx.service.import(&fx.cx(member(1)), &bad, true).await,
        Err(AbError::Invalid(_))
    ));
    assert_eq!(counts(&fx).await, before);

    let csv = format!(
        "{HEADER}\n\
         Annual first,,\"If annual is first then upgrades rise because it is cheaper.\",Checkout start rate,Control|Annual first,4812,196,4790,221,2026-09-01,2026-09-21,ship B,\"Rolled out, with care\"\n\
         Old banner test,{task},If x then y because z,Signups,Control|Variant,1000,100,1000,120,2026-08-01,2026-08-15,,\n"
    );
    let report = fx
        .service
        .import(&fx.cx(member(1)), &csv, true)
        .await
        .unwrap();
    assert!(report.committed);
    assert_eq!((report.valid, report.invalid), (2, 0));
    let (decided, stopped) = (&report.rows[0], &report.rows[1]);
    assert_eq!(counts(&fx).await, (2, 2, 1));

    // The first row got a placeholder task through C1; the second kept its own.
    let calls = fx.tasks.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].mode, Some(wrapt_tasks_api::Mode::Create));
    assert_eq!(calls[0].type_key, "ab");
    assert!(calls[0].labels.contains(&"import".to_owned()));
    assert_eq!(
        decided.task.as_deref(),
        fx.tasks
            .by_idempotency
            .lock()
            .unwrap()
            .values()
            .next()
            .map(String::as_str)
    );
    assert_eq!(stopped.task.as_deref(), Some(task.as_str()));

    let a = fx.get(decided.experiment.as_deref().unwrap()).await;
    assert_eq!(a.status, ExperimentStatus::Decided);
    assert_eq!(a.results_mode, wrapt_ab_api::ResultsMode::Manual);
    assert_eq!(a.decision.as_ref().unwrap().outcome, DecisionOutcome::Ship);
    assert_eq!(
        a.decision.as_ref().unwrap().variant_key.as_deref(),
        Some("B")
    );
    assert_eq!(
        a.decision.as_ref().unwrap().rationale,
        "Rolled out, with care"
    );
    assert_eq!(a.variants[1].name, "Annual first");
    assert_eq!(a.metrics[0].name, "Checkout start rate");
    assert!(a.metrics[0].free_text);
    let b = fx.get(stopped.experiment.as_deref().unwrap()).await;
    assert_eq!(b.status, ExperimentStatus::Stopped);
    assert!(b.decision.is_none());

    // The snapshots are manual and show in the list.
    let rows = fx
        .service
        .summary_for_task(&fx.cx(member(1)), &a.origin_task.key)
        .await
        .unwrap();
    assert!((rows[0].primary_result.as_ref().unwrap().lift - 0.13).abs() < 0.01);
    assert_eq!(rows[0].decision, Some(DecisionOutcome::Ship));
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT kind FROM experiments.result_snapshot")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(kinds, vec!["manual"]);

    // The same file again is refused row by row rather than duplicated.
    let again = fx
        .service
        .import(&fx.cx(member(1)), &csv, false)
        .await
        .unwrap();
    assert_eq!(again.invalid, 2, "{again:?}");
}

#[tokio::test]
async fn quoted_fields_and_a_missing_column_are_handled() {
    let fx = Fx::new().await;
    let report = fx
        .service
        .import(
            &fx.cx(member(1)),
            "title,hypothesis\nOnly two columns,x\n",
            false,
        )
        .await;
    assert!(matches!(report, Err(AbError::Invalid(_))));
}
