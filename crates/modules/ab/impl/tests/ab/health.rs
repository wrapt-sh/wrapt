//! A14: health, alerts, the refresh and the results read (PRD-08 ABT-FR-24 to 27; plan D15, D21),
//! over a fake exposure reader.

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_ab::{DailyUnits, ExposureCounts};
use wrapt_ab_api::{
    AbError, AcknowledgeAlert, AlertId, AlertKind, ExposureAvailability, ExtendExperiment,
    StopExperiment, StopReason,
};
use wrapt_core::Timestamp;
use wrapt_shell_api::{ConditionItem, EventView};

use crate::support::{Fx, admin, member};

const DAY: i64 = 86_400_000_000;
const HOUR: i64 = 3_600_000_000;

fn day_of(t: Timestamp) -> i64 {
    t.as_microsecond().div_euclid(DAY)
}

fn ts(micros: i64) -> Timestamp {
    Timestamp::from_microsecond(micros).unwrap()
}

/// Counts with `a` and `b` units, `cross` crossovers, and the last exposure at `last`.
fn counts(a: u64, b: u64, cross: u64, first: Timestamp, last: Timestamp) -> ExposureCounts {
    ExposureCounts {
        units_per_arm: [("A".to_owned(), a), ("B".to_owned(), b)].into(),
        crossover_units: cross,
        daily: Vec::new(),
        first_exposure_at: Some(first),
        last_exposure_at: Some(last),
    }
}

/// `per_day` units in each arm on `days` consecutive days starting at `first_day`.
fn daily(first_day: i64, days: i64, per_day: u64) -> Vec<DailyUnits> {
    (first_day..first_day + days)
        .flat_map(|day| {
            ["A", "B"].map(|k| DailyUnits {
                day,
                variant_key: k.to_owned(),
                units: per_day,
            })
        })
        .collect()
}

/// Runs one refresh of the experiment through the job.
async fn refresh(fx: &Fx, key: &str) {
    let id = fx.get(key).await.id.as_uuid();
    fx.enqueue("ab.refresh", json!({"experiment_id": id})).await;
    let report = fx.run_jobs(false).await;
    assert!(report.by_kind.contains_key("ab.refresh"), "{report:?}");
}

async fn health(fx: &Fx, key: &str) -> wrapt_ab_api::ExperimentHealth {
    fx.service
        .results(&fx.cx(member(1)), key)
        .await
        .unwrap()
        .health
        .expect("health recorded")
}

async fn open_alerts(fx: &Fx, key: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT a.kind FROM experiments.alert a JOIN experiments.experiment e ON e.id = a.experiment_id
         WHERE e.number = $1 AND a.resolved_at IS NULL ORDER BY a.kind",
    )
    .bind(crate::support::number_of(key))
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn alert_id(fx: &Fx, key: &str, kind: &str) -> AlertId {
    let id: uuid::Uuid = sqlx::query_scalar(
        "SELECT a.id FROM experiments.alert a JOIN experiments.experiment e ON e.id = a.experiment_id
         WHERE e.number = $1 AND a.kind = $2 ORDER BY a.opened_at DESC LIMIT 1",
    )
    .bind(crate::support::number_of(key))
    .bind(kind)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    AlertId::from_uuid(id)
}

async fn total_alerts(fx: &Fx, key: &str, kind: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM experiments.alert a JOIN experiments.experiment e ON e.id = a.experiment_id
         WHERE e.number = $1 AND a.kind = $2",
    )
    .bind(crate::support::number_of(key))
    .bind(kind)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn progress_and_forecast_follow_the_last_seven_days() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let start = fx.get(&key).await.started_at.unwrap();
    fx.clock.set(ts(start.as_microsecond() + 7 * DAY));
    let now = fx.now_ts();
    // 1,000 units a day in each arm over eight days: 8,000 of the 10,000 planned.
    let mut c = counts(8_000, 8_000, 0, start, now);
    c.daily = daily(day_of(start), 8, 1_000);
    fx.exposures.set(c);
    refresh(&fx, &key).await;

    let h = health(&fx, &key).await;
    assert_eq!(h.exposures, ExposureAvailability::Ok);
    assert!(!h.is_final);
    assert_eq!(h.as_of, now);
    assert_eq!(h.planned_units_per_arm, Some(10_000));
    assert!((h.progress.unwrap() - 0.8).abs() < 1e-12);
    assert!(!h.plan_reached);
    // 2,000 left at 1,000 a day: two days from now.
    assert_eq!(h.forecast_at, Some(ts(now.as_microsecond() + 2 * DAY)));
    assert_eq!(h.end_at, Some(ts(start.as_microsecond() + 14 * DAY)));
    assert!(!h.end_date_passed);
    assert_eq!(h.arms.len(), 2);
    assert_eq!(h.crossover_units, 0);
    assert!(h.srm.unwrap().p > 0.9);
    assert!(open_alerts(&fx, &key).await.is_empty());

    // The chart series carries the daily units per arm.
    let r = fx.service.results(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(r.series.len(), 2);
    assert_eq!(r.series[0].variant_key, "A");
    assert_eq!(r.series[0].points.len(), 8);
    assert_eq!(r.series[0].points[0].units, 1_000);
    // Health lives on the experiment; no snapshot is written for it.
    let snaps: i64 = sqlx::query_scalar("SELECT count(*) FROM experiments.result_snapshot")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(snaps, 0);
    assert!(r.snapshots.is_empty());
}

#[tokio::test]
async fn a_52_48_split_over_a_large_sample_raises_srm_and_a_balanced_one_does_not() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    fx.sql(&key, "planned_units_per_arm = 1000000").await;
    let start = fx.get(&key).await.started_at.unwrap();
    fx.clock.set(ts(start.as_microsecond() + DAY));
    let now = fx.now_ts();

    fx.exposures.set(counts(50_050, 49_950, 0, start, now));
    refresh(&fx, &key).await;
    assert!(open_alerts(&fx, &key).await.is_empty());
    let srm = health(&fx, &key).await.srm.unwrap();
    assert!(!srm.alert);
    assert!(srm.p > 0.5);

    fx.exposures.set(counts(52_000, 48_000, 0, start, now));
    refresh(&fx, &key).await;
    assert_eq!(open_alerts(&fx, &key).await, ["srm"]);
    let srm = health(&fx, &key).await.srm.unwrap();
    assert!(srm.alert);
    assert!(srm.p < 1e-10, "{}", srm.p);
    // The running minimum is kept when the split recovers.
    fx.exposures.set(counts(50_050, 49_950, 0, start, now));
    refresh(&fx, &key).await;
    let after = health(&fx, &key).await.srm.unwrap();
    assert!(after.p > 0.5);
    assert!(after.p_min < 1e-10);

    // The alert opened once, told the owner and the reviewers, and is only acknowledged away.
    let opened = fx.outbox("ab.alert.opened").await;
    assert_eq!(opened.len(), 1);
    let payload: Value = opened[0].get("payload");
    assert_eq!(payload["kind"], "srm");
    assert!(!payload["recipients"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn crossover_above_one_percent_alerts_and_resolves_when_it_falls() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    fx.sql(&key, "planned_units_per_arm = 1000000").await;
    let start = fx.get(&key).await.started_at.unwrap();
    fx.clock.set(ts(start.as_microsecond() + DAY));
    let now = fx.now_ts();

    fx.exposures.set(counts(5_000, 5_000, 200, start, now));
    refresh(&fx, &key).await;
    assert_eq!(open_alerts(&fx, &key).await, ["crossover"]);
    let h = health(&fx, &key).await;
    assert_eq!(h.crossover_units, 200);
    assert!(h.crossover_rate.unwrap() > 0.01);

    // Two more refreshes with the same data: still one alert, one event.
    refresh(&fx, &key).await;
    assert_eq!(total_alerts(&fx, &key, "crossover").await, 1);
    assert_eq!(fx.outbox("ab.alert.opened").await.len(), 1);

    fx.exposures.set(counts(5_000, 5_000, 50, start, now));
    refresh(&fx, &key).await;
    assert!(open_alerts(&fx, &key).await.is_empty());
    let resolved = fx.outbox("ab.alert.resolved").await;
    assert_eq!(resolved.len(), 1);
    let payload: Value = resolved[0].get("payload");
    assert_eq!(payload["kind"], "crossover");
    assert_eq!(payload["acknowledged"], false);

    // A later occurrence is a new alert.
    fx.exposures.set(counts(5_000, 5_000, 300, start, now));
    refresh(&fx, &key).await;
    assert_eq!(total_alerts(&fx, &key, "crossover").await, 2);
    assert_eq!(open_alerts(&fx, &key).await, ["crossover"]);
}

#[tokio::test]
async fn no_exposure_for_a_day_after_start_alerts_the_owner_and_clears_with_traffic() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let start = fx.get(&key).await.started_at.unwrap();
    fx.exposures.set(ExposureCounts::default());

    fx.clock.set(ts(start.as_microsecond() + 23 * HOUR));
    refresh(&fx, &key).await;
    assert!(open_alerts(&fx, &key).await.is_empty());
    assert!(!health(&fx, &key).await.exposure_gap);

    fx.clock.set(ts(start.as_microsecond() + 25 * HOUR));
    refresh(&fx, &key).await;
    assert_eq!(open_alerts(&fx, &key).await, ["exposure_gap"]);
    assert!(health(&fx, &key).await.exposure_gap);
    let payload: Value = fx.outbox("ab.alert.opened").await[0].get("payload");
    assert_eq!(payload["recipients"].as_array().unwrap().len(), 1);

    let now = fx.now_ts();
    fx.exposures.set(counts(10, 12, 0, now, now));
    refresh(&fx, &key).await;
    assert!(open_alerts(&fx, &key).await.is_empty());
    assert_eq!(fx.outbox("ab.alert.resolved").await.len(), 1);
}

#[tokio::test]
async fn an_end_date_before_the_plan_raises_a_decision_due_with_the_forecast_and_extending_clears_it()
 {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let start = fx.get(&key).await.started_at.unwrap();
    fx.clock.set(ts(start.as_microsecond() + 15 * DAY));
    let now = fx.now_ts();
    // 6,000 per arm after 15 days, 400 a day over the last week: 4,000 left, ten days to go.
    let mut c = counts(6_000, 6_000, 0, start, now);
    c.daily = daily(day_of(now) - 6, 7, 400);
    fx.exposures.set(c);
    refresh(&fx, &key).await;

    assert_eq!(open_alerts(&fx, &key).await, ["end_date"]);
    let h = health(&fx, &key).await;
    assert!(h.end_date_passed);
    assert_eq!(h.forecast_at, Some(ts(now.as_microsecond() + 10 * DAY)));
    let opened = fx.outbox("ab.alert.opened").await;
    let payload: Value = opened[0].get("payload");
    assert_eq!(payload["kind"], "end_date");
    assert_eq!(payload["recipients"].as_array().unwrap().len(), 1);
    assert_eq!(
        payload["forecast_at"].as_str().unwrap(),
        h.forecast_at.unwrap().to_string()
    );

    // Extending to the forecast date clears the condition on the next refresh.
    fx.service
        .extend(
            &fx.cx(member(1)),
            &key,
            ExtendExperiment {
                end_at: ts(now.as_microsecond() + 11 * DAY),
                reason: "Traffic is slower than planned".into(),
            },
            None,
        )
        .await
        .unwrap();
    refresh(&fx, &key).await;
    assert!(open_alerts(&fx, &key).await.is_empty());
}

#[tokio::test]
async fn reaching_the_plan_raises_a_decision_due() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let start = fx.get(&key).await.started_at.unwrap();
    fx.clock.set(ts(start.as_microsecond() + 5 * DAY));
    let now = fx.now_ts();
    fx.exposures.set(counts(10_000, 10_200, 0, start, now));
    refresh(&fx, &key).await;

    assert_eq!(open_alerts(&fx, &key).await, ["sample_reached"]);
    let h = health(&fx, &key).await;
    assert!(h.plan_reached);
    assert_eq!(h.progress, Some(1.0));
    assert_eq!(h.forecast_at, None);
    // A re-plan that raises the target clears it.
    fx.service
        .replan(
            &fx.cx(member(1)),
            &key,
            wrapt_ab_api::ReplanExperiment {
                planned_units_per_arm: 20_000,
                reason: "Smaller effect expected".into(),
            },
            None,
        )
        .await
        .unwrap();
    refresh(&fx, &key).await;
    assert!(open_alerts(&fx, &key).await.is_empty());
}

#[tokio::test]
async fn srm_alerts_stay_open_until_acknowledged_with_a_reason_and_do_not_return() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    fx.sql(&key, "planned_units_per_arm = 1000000").await;
    let start = fx.get(&key).await.started_at.unwrap();
    fx.clock.set(ts(start.as_microsecond() + DAY));
    let now = fx.now_ts();
    fx.exposures.set(counts(52_000, 48_000, 0, start, now));
    refresh(&fx, &key).await;
    refresh(&fx, &key).await;
    assert_eq!(total_alerts(&fx, &key, "srm").await, 1);
    assert_eq!(fx.outbox("ab.alert.opened").await.len(), 1);

    // The condition clears, the alert does not.
    fx.exposures.set(counts(50_000, 50_000, 0, start, now));
    refresh(&fx, &key).await;
    assert_eq!(open_alerts(&fx, &key).await, ["srm"]);

    let owner = fx.cx(member(1));
    let id = alert_id(&fx, &key, "srm").await;
    let no_reason = fx
        .service
        .acknowledge_alert(&owner, &key, id, AcknowledgeAlert { reason: None })
        .await
        .unwrap_err();
    assert!(matches!(no_reason, AbError::Invalid(_)));
    fx.service
        .acknowledge_alert(
            &owner,
            &key,
            id,
            AcknowledgeAlert {
                reason: Some("A bot burst, filtered upstream".into()),
            },
        )
        .await
        .unwrap();
    assert!(open_alerts(&fx, &key).await.is_empty());

    // An acknowledged mismatch is not raised again by the next look.
    fx.exposures.set(counts(52_000, 48_000, 0, start, now));
    refresh(&fx, &key).await;
    assert_eq!(total_alerts(&fx, &key, "srm").await, 1);
    assert!(open_alerts(&fx, &key).await.is_empty());
}

#[tokio::test]
async fn without_an_exposure_store_health_runs_the_date_checks_only() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let start = fx.get(&key).await.started_at.unwrap();
    refresh(&fx, &key).await;
    let h = health(&fx, &key).await;
    assert_eq!(h.exposures, ExposureAvailability::Unavailable);
    assert!(h.srm.is_none());
    assert!(h.progress.is_none());
    assert!(!h.exposure_gap);
    assert!(open_alerts(&fx, &key).await.is_empty());

    fx.clock.set(ts(start.as_microsecond() + 15 * DAY));
    refresh(&fx, &key).await;
    let h = health(&fx, &key).await;
    assert!(h.end_date_passed);
    assert_eq!(open_alerts(&fx, &key).await, ["end_date"]);
}

#[tokio::test]
async fn stopping_enqueues_one_final_refresh_that_reads_exposures_at_the_stop_time() {
    let fx = Fx::new().await;
    // The metric store answers, so the final job can write its snapshot.
    crate::snapshots::sums(&fx, 3_000, 120, 130, 10.0);
    let key = fx.running().await;
    let start = fx.get(&key).await.started_at.unwrap();
    fx.clock.set(ts(start.as_microsecond() + 3 * DAY));
    fx.exposures
        .set(counts(3_000, 3_010, 0, start, fx.now_ts()));
    // A scheduled refresh runs, then the owner stops between two scheduled ones.
    refresh(&fx, &key).await;
    let stopped = fx
        .service
        .stop(
            &fx.cx(member(1)),
            &key,
            StopExperiment {
                reason: StopReason::Business,
                text: Some("Priorities changed".into()),
            },
            None,
        )
        .await
        .unwrap();
    let stopped_at = stopped.stopped_at.unwrap();
    let finals: Vec<_> = fx
        .jobs_of("ab.refresh")
        .await
        .into_iter()
        .filter(|j| j.args["final"] == true)
        .collect();
    assert_eq!(finals.len(), 1);

    // Time passes before the job runs; the cutoff stays the stop.
    fx.clock.set(ts(stopped_at.as_microsecond() + 2 * HOUR));
    fx.run_jobs(false).await;
    let asked = fx.exposures.asked.lock().unwrap().clone();
    assert_eq!(asked.last().unwrap().2, stopped_at);
    let h = health(&fx, &key).await;
    assert!(h.is_final);
    assert_eq!(h.as_of, stopped_at);

    // A scheduled sweep afterwards leaves the frozen final health alone.
    fx.enqueue("ab.refresh", json!({})).await;
    fx.run_jobs(false).await;
    assert!(health(&fx, &key).await.is_final);
}

#[tokio::test]
async fn on_demand_refresh_is_limited_to_once_per_ten_minutes() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let start = fx.get(&key).await.started_at.unwrap();
    fx.exposures.set(counts(100, 100, 0, start, start));
    let owner = fx.cx(member(1));
    let h = fx.service.refresh(&owner, &key).await.unwrap();
    assert_eq!(h.exposures, ExposureAvailability::Ok);
    let err = fx.service.refresh(&owner, &key).await.unwrap_err();
    assert!(
        matches!(err, AbError::RateLimited { retry_after_secs } if retry_after_secs > 0 && retry_after_secs <= 600),
        "{err:?}"
    );
    // Someone who may not write is refused before the limit applies.
    assert_eq!(
        fx.service
            .refresh(&fx.cx(member(2)), &key)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    fx.clock
        .set(ts(fx.now_ts().as_microsecond() + 11 * 60_000_000));
    fx.service.refresh(&owner, &key).await.unwrap();
}

#[tokio::test]
async fn the_results_read_returns_health_alerts_and_manual_snapshots_and_a_person_marks_them_viewed()
 {
    let fx = Fx::new().await;
    let key = fx.running().await;
    fx.sql(&key, "results_mode = 'manual'").await;
    let owner = fx.cx(member(1));
    fx.service
        .manual_results(&owner, &key, crate::planning::ab14())
        .await
        .unwrap();
    fx.sql(&key, "planned_units_per_arm = 1000000").await;
    let start = fx.get(&key).await.started_at.unwrap();
    fx.clock.set(ts(start.as_microsecond() + DAY));
    fx.exposures
        .set(counts(52_000, 48_000, 0, start, fx.now_ts()));
    refresh(&fx, &key).await;

    let viewed = || async {
        sqlx::query_scalar::<_, Option<Timestamp>>(
            "SELECT viewed_at FROM experiments.result_snapshot ORDER BY computed_at DESC LIMIT 1",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
    };
    assert_eq!(viewed().await, None);
    // An agent reading does not count as a person looking.
    let agent = fx.agent_cx(2);
    let r = fx.service.results(&agent, &key).await.unwrap();
    assert_eq!(r.snapshots.len(), 1);
    assert_eq!(viewed().await, None);

    let r = fx.service.results(&owner, &key).await.unwrap();
    assert_eq!(r.snapshots.len(), 1);
    assert_eq!(r.snapshots[0].stats.label, "Manual results");
    assert!(r.health.is_some());
    assert_eq!(r.alerts.len(), 1);
    assert_eq!(r.alerts[0].kind, AlertKind::Srm);
    assert_eq!(viewed().await, Some(fx.now_ts()));
    // Anyone who can read the experiment can read it; a missing one is not found.
    assert!(fx.service.results(&fx.cx(member(2)), &key).await.is_ok());
    assert_eq!(
        fx.service.results(&owner, "AB-999").await.unwrap_err(),
        AbError::NotFound
    );
}

// ---- Inbox ---------------------------------------------------------------------------------

fn opened(key: &str, kind: &str, recipients: &[u128], forecast: Option<&str>) -> EventView {
    let mut payload = json!({
        "kind": kind,
        "alert_id": uuid::Uuid::now_v7(),
        "recipients": recipients.iter().map(|n| crate::support::user(*n).as_uuid()).collect::<Vec<_>>(),
    });
    if let Some(f) = forecast {
        payload["forecast_at"] = json!(f);
    }
    EventView {
        event_type: "ab.alert.opened".into(),
        schema_version: 1,
        occurred_at: "2026-10-28T10:00:00Z".parse().unwrap(),
        actor: serde_json::from_value(
            json!({"type": "user", "user_id": crate::support::user(1).as_uuid()}),
        )
        .unwrap(),
        subject_ref: key.parse().unwrap(),
        subject_id: uuid::Uuid::now_v7(),
        subject_version: None,
        payload,
        facets: None,
    }
}

fn describe(view: &EventView) -> Vec<wrapt_shell_api::InboxDraft> {
    wrapt_ab::inbox_describers()
        .iter()
        .find(|(k, _)| *k == "ab.alert.opened")
        .expect("a describer of ab.alert.opened")
        .1
        .describe(view)
}

#[test]
fn describers_turn_opened_alerts_into_the_inbox_types() {
    let srm = describe(&opened("AB-7", "srm", &[1, 4], None));
    assert_eq!(srm.len(), 1);
    assert_eq!(srm[0].type_id, "ab.srm_alert");
    assert_eq!(srm[0].recipients.len(), 2);
    assert!(srm[0].title.contains("AB-7"));
    assert_eq!(
        srm[0].dedupe_key.as_deref().map(|k| k.starts_with("srm:")),
        Some(true)
    );

    assert_eq!(
        describe(&opened("AB-7", "guardrail", &[1, 4], None))[0].type_id,
        "ab.guardrail_alert"
    );
    let gap = describe(&opened("AB-7", "exposure_gap", &[1], None));
    assert_eq!(gap[0].type_id, "ab.exposure_gap");
    assert_eq!(gap[0].recipients.len(), 1);

    let due = describe(&opened(
        "AB-7",
        "end_date",
        &[1],
        Some("2026-11-12T00:00:00Z"),
    ));
    assert_eq!(due[0].type_id, "ab.decision_due");
    assert!(due[0].title.contains("2026-11-12"), "{}", due[0].title);
    let reached = describe(&opened("AB-7", "sample_reached", &[1], None));
    assert_eq!(reached[0].type_id, "ab.decision_due");
    // Crossover is shown on the page only; nobody to tell means no item.
    assert!(describe(&opened("AB-7", "crossover", &[1], None)).is_empty());
    assert!(describe(&opened("AB-7", "srm", &[], None)).is_empty());
}

#[test]
fn the_new_inbox_types_are_registered_with_their_classes() {
    use wrapt_shell_api::{InboxClass, Lifecycle};
    let specs = wrapt_ab::inbox_types();
    let spec = |id: &str| {
        specs
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("{id}"))
    };
    assert_eq!(spec("ab.srm_alert").class, InboxClass::Alert);
    assert_eq!(spec("ab.guardrail_alert").class, InboxClass::Alert);
    assert_eq!(spec("ab.exposure_gap").class, InboxClass::Alert);
    assert_eq!(spec("ab.decision_due").class, InboxClass::DecisionDue);
    for id in [
        "ab.srm_alert",
        "ab.guardrail_alert",
        "ab.exposure_gap",
        "ab.decision_due",
    ] {
        assert_eq!(spec(id).lifecycle, Lifecycle::Condition);
    }
    for id in ["ab.decision_due"] {
        for ev in [
            "ab.experiment.extended",
            "ab.experiment.replanned",
            "ab.experiment.stopped",
        ] {
            assert!(spec(id).resolve_on.contains(&ev), "{id} {ev}");
        }
    }
}

#[tokio::test]
async fn condition_checks_hold_while_the_alert_is_open() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let start = fx.get(&key).await.started_at.unwrap();
    fx.clock.set(ts(start.as_microsecond() + 25 * HOUR));
    fx.exposures.set(ExposureCounts::default());
    refresh(&fx, &key).await;
    assert_eq!(open_alerts(&fx, &key).await, ["exposure_gap"]);

    let checks = wrapt_ab::condition_checks(fx.late.clone());
    let check = |id: &str| &checks.iter().find(|(k, _)| *k == id).expect(id).1;
    let item = |id: &str| ConditionItem {
        type_id: id.into(),
        subject_ref: Some(key.parse().unwrap()),
        source_ref: None,
        dedupe_key: None,
    };
    let cx = fx.cx(admin(4));
    assert!(
        check("ab.exposure_gap")
            .still_true(&cx, &item("ab.exposure_gap"))
            .await
    );
    assert!(
        !check("ab.srm_alert")
            .still_true(&cx, &item("ab.srm_alert"))
            .await
    );
    assert!(
        !check("ab.guardrail_alert")
            .still_true(&cx, &item("ab.guardrail_alert"))
            .await
    );
    assert!(
        !check("ab.decision_due")
            .still_true(&cx, &item("ab.decision_due"))
            .await
    );

    fx.clock.set(ts(start.as_microsecond() + 15 * DAY));
    fx.exposures
        .set(counts(5_000, 5_000, 0, start, fx.now_ts()));
    refresh(&fx, &key).await;
    assert!(
        !check("ab.exposure_gap")
            .still_true(&cx, &item("ab.exposure_gap"))
            .await
    );
    assert!(
        check("ab.decision_due")
            .still_true(&cx, &item("ab.decision_due"))
            .await
    );
}

#[tokio::test]
async fn counts_fetched_for_an_earlier_phase_are_not_stored_for_the_new_one() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let start = fx.get(&key).await.started_at.unwrap();
    fx.clock.set(ts(start.as_microsecond() + DAY));
    // Phase 1's counts are badly skewed (a sample ratio mismatch); phase 2's are balanced.
    fx.exposures
        .set(counts(52_000, 48_000, 0, start, fx.now_ts()));
    let service = fx.service.clone();
    let cx = fx.cx(member(1));
    let exposures = fx.exposures.clone();
    let (k, now) = (key.clone(), fx.now_ts());
    *fx.exposures.during_read.lock().unwrap() = Some(Box::pin(async move {
        // While phase 1's counts are being read, the owner changes the weights: phase 2 starts.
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
        service
            .update(
                &cx,
                &k,
                wrapt_ab_api::UpdateExperiment {
                    variants: Some(variants),
                    phase_reason: Some("Shift traffic".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        exposures.set(counts(600, 400, 0, start, now));
    }));
    refresh(&fx, &key).await;

    assert_eq!(fx.get(&key).await.phase, 2);
    let phases: Vec<i64> = fx
        .exposures
        .asked
        .lock()
        .unwrap()
        .iter()
        .map(|a| a.1)
        .collect();
    assert_eq!(phases.last(), Some(&2), "{phases:?}");
    let h = health(&fx, &key).await;
    assert_eq!(
        h.arms.iter().map(|a| a.units).collect::<Vec<_>>(),
        [600, 400],
        "the stored health is phase 2's"
    );
    assert!(open_alerts(&fx, &key).await.is_empty());
}
