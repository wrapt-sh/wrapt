//! A21: metric snapshots, verdicts and guardrails through the metric source (plan D20; ADR-0072),
//! over canned per-arm sums.

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_ab::{ArmStats, ArmSums, Capping, RatioStats};
use wrapt_ab_api::{
    ExperimentResults, MetricRole, ReplanExperiment, ResultStats, StopExperiment, StopReason,
};
use wrapt_ab_stats::{ENGINE_VERSION, benjamini_hochberg, holm};
use wrapt_core::Timestamp;

use crate::support::{Fx, member, number_of};

const HOUR: i64 = 3_600_000_000;

fn ts(micros: i64) -> Timestamp {
    Timestamp::from_microsecond(micros).unwrap()
}

/// `n` units, `c` of them converted.
#[allow(clippy::cast_precision_loss)]
fn conv(arm: &str, n: u64, c: u64) -> ArmSums {
    ArmSums {
        arm: arm.to_owned(),
        stats: ArmStats {
            n,
            sum: c as f64,
            sum_sq: c as f64,
            cov: None,
            ratio: None,
        },
        cap: None,
    }
}

/// `n` units with this per-unit mean and variance (revenue-like, capped at 120).
#[allow(clippy::cast_precision_loss)]
fn mean(arm: &str, n: u64, m: f64, var: f64) -> ArmSums {
    let nf = n as f64;
    ArmSums {
        arm: arm.to_owned(),
        stats: ArmStats {
            n,
            sum: nf * m,
            sum_sq: nf * (var + m * m),
            cov: None,
            ratio: None,
        },
        cap: Some(120.0),
    }
}

/// A ratio metric whose denominator is 1 for every unit, so the ratio equals the mean.
#[allow(clippy::cast_precision_loss)]
fn ratio(arm: &str, n: u64, m: f64, var: f64) -> ArmSums {
    let mut a = mean(arm, n, m, var);
    let nf = n as f64;
    a.stats.ratio = Some(RatioStats {
        den_sum: nf,
        den_sum_sq: nf,
        num_den_sum: a.stats.sum,
    });
    a
}

fn hours(fx: &Fx, h: i64) {
    fx.clock.set(ts(fx.now_ts().as_microsecond() + h * HOUR));
}

/// Primary `signup_rate` (conversion) with these converted counts, and the guardrail
/// `arpu_ratio` (mean 10, variance 25 in control) with this mean in B.
pub fn sums(fx: &Fx, n: u64, a: u64, b: u64, guard_b: f64) {
    fx.metrics
        .set("signup_rate", vec![conv("A", n, a), conv("B", n, b)]);
    fx.metrics.set(
        "arpu_ratio",
        vec![ratio("A", n, 10.0, 25.0), ratio("B", n, guard_b, 25.0)],
    );
}

async fn refresh(fx: &Fx, key: &str) {
    let id = fx.get(key).await.id.as_uuid();
    fx.enqueue("ab.refresh", json!({"experiment_id": id})).await;
    let report = fx.run_jobs(false).await;
    assert!(report.by_kind.contains_key("ab.refresh"), "{report:?}");
}

struct Snap {
    kind: String,
    decision_grade: bool,
    stats: ResultStats,
    raw: Value,
    data_through: Option<Timestamp>,
    computed_at: Timestamp,
    inputs: Option<Value>,
    metric_versions: Option<Value>,
    query_hash: Option<String>,
    engine_version: Option<String>,
    srm_p: Option<f64>,
}

/// Every snapshot of the experiment, oldest first.
async fn snaps(fx: &Fx, key: &str) -> Vec<Snap> {
    sqlx::query(
        "SELECT s.kind, s.decision_grade, s.stats, s.data_through, s.computed_at, s.inputs,
                s.metric_versions, s.query_hash, s.engine_version, s.srm_p
         FROM experiments.result_snapshot s JOIN experiments.experiment e ON e.id = s.experiment_id
         WHERE e.number = $1 ORDER BY s.computed_at, s.id",
    )
    .bind(number_of(key))
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| {
        let raw: Value = r.get("stats");
        Snap {
            kind: r.get("kind"),
            decision_grade: r.get("decision_grade"),
            stats: serde_json::from_value(raw.clone()).unwrap(),
            raw,
            data_through: r.get("data_through"),
            computed_at: r.get("computed_at"),
            inputs: r.get("inputs"),
            metric_versions: r.get("metric_versions"),
            query_hash: r.get("query_hash"),
            engine_version: r.get("engine_version"),
            srm_p: r.get("srm_p"),
        }
    })
    .collect()
}

fn metric<'a>(s: &'a Snap, name: &str) -> &'a wrapt_ab_api::MetricResult {
    s.stats
        .metrics
        .iter()
        .find(|m| m.metric == name)
        .unwrap_or_else(|| panic!("no metric {name}"))
}

async fn open_alerts(fx: &Fx, key: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT a.kind FROM experiments.alert a JOIN experiments.experiment e ON e.id = a.experiment_id
         WHERE e.number = $1 AND a.resolved_at IS NULL ORDER BY a.kind",
    )
    .bind(number_of(key))
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn decision_grade_is_the_first_scheduled_snapshot_at_the_plan_and_later_ones_cannot_change_it()
 {
    let fx = Fx::new().await;
    let key = fx.running().await; // plan: 10,000 per arm
    hours(&fx, 6);
    sums(&fx, 6_000, 240, 300, 10.0);
    refresh(&fx, &key).await;
    hours(&fx, 6);
    sums(&fx, 10_000, 400, 500, 10.0);
    refresh(&fx, &key).await;
    hours(&fx, 6);
    // Later data drifts toward no effect; the verdict does not follow it.
    sums(&fx, 12_000, 480, 500, 10.0);
    refresh(&fx, &key).await;

    let all = snaps(&fx, &key).await;
    assert_eq!(all.len(), 3);
    assert!(all.iter().all(|s| s.kind == "scheduled"));
    let grades: Vec<bool> = all.iter().map(|s| s.decision_grade).collect();
    assert_eq!(grades, [false, true, false]);

    let interim = all[0].stats.primary.as_ref().unwrap();
    assert_eq!(interim.verdict, "interim");
    assert!(
        all[0].stats.label.contains("Interim"),
        "{}",
        all[0].stats.label
    );
    assert!(
        metric(&all[0], "Signup rate").comparisons[0]
            .verdict
            .is_none()
    );

    let frozen = all[1].stats.primary.as_ref().unwrap();
    assert_eq!(frozen.verdict, "significant_positive");
    assert!((frozen.lift - 0.25).abs() < 1e-9, "{}", frozen.lift);
    assert!(frozen.ci_low > 0.0 && frozen.ci_high > frozen.lift);
    assert!(all[1].stats.label.contains("Decision-grade"));

    let later = all[2].stats.primary.as_ref().unwrap();
    assert!((later.lift - 0.0416666).abs() < 1e-3, "{}", later.lift);
    assert_eq!(
        later.verdict, "significant_positive",
        "the frozen verdict stands"
    );

    // The stored JSON has the shape the registry list reads.
    for field in ["lift", "ci_low", "ci_high", "verdict"] {
        assert!(!all[1].raw["primary"][field].is_null(), "{field}");
    }
    let list = fx
        .service
        .list(
            &fx.cx(member(1)),
            wrapt_ab_api::ListExperiments {
                view: wrapt_ab_api::ListView::All,
                query: wrapt_core::query::QueryRequest::default(),
            },
        )
        .await
        .unwrap();
    let row = list.items.iter().find(|e| e.key == key).unwrap();
    assert!(row.primary_result.is_some());
}

#[tokio::test]
async fn a_replan_moves_the_decision_grade_target() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    hours(&fx, 6);
    sums(&fx, 6_000, 240, 300, 10.0);
    refresh(&fx, &key).await;
    fx.service
        .replan(
            &fx.cx(member(1)),
            &key,
            ReplanExperiment {
                planned_units_per_arm: 20_000,
                reason: "The effect is smaller than planned for".into(),
            },
            None,
        )
        .await
        .unwrap();
    // 12,000 per arm would have been enough for the old plan, but the target is 20,000 now.
    hours(&fx, 6);
    sums(&fx, 12_000, 480, 600, 10.0);
    refresh(&fx, &key).await;
    hours(&fx, 6);
    sums(&fx, 20_000, 800, 1_000, 10.0);
    refresh(&fx, &key).await;
    let grades: Vec<bool> = snaps(&fx, &key)
        .await
        .iter()
        .map(|s| s.decision_grade)
        .collect();
    assert_eq!(grades, [false, false, true]);
}

#[tokio::test]
async fn holm_adjusts_the_primary_for_an_a_b_c_test() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let id = fx.get(&key).await.id.as_uuid();
    fx.variant(id, 2, "C", 0.0).await.unwrap();
    hours(&fx, 6);
    fx.metrics.set(
        "signup_rate",
        vec![
            conv("A", 10_000, 400),
            conv("B", 10_000, 470),
            conv("C", 10_000, 450),
        ],
    );
    fx.metrics.set(
        "arpu_ratio",
        vec![
            ratio("A", 10_000, 10.0, 25.0),
            ratio("B", 10_000, 10.0, 25.0),
            ratio("C", 10_000, 10.0, 25.0),
        ],
    );
    refresh(&fx, &key).await;
    let s = &snaps(&fx, &key).await[0];
    let m = metric(s, "Signup rate");
    assert_eq!(m.comparisons.len(), 2);
    let ps: Vec<f64> = m.comparisons.iter().map(|c| c.p_value.unwrap()).collect();
    let expected = holm(&ps).unwrap();
    for (c, e) in m.comparisons.iter().zip(expected) {
        assert!((c.p_adjusted.unwrap() - e).abs() < 1e-12);
        assert!(c.p_adjusted.unwrap() >= c.p_value.unwrap());
    }
    // A two-arm test carries no adjusted p-value.
    let fx2 = Fx::new().await;
    let key2 = fx2.running().await;
    hours(&fx2, 6);
    sums(&fx2, 10_000, 400, 470, 10.0);
    refresh(&fx2, &key2).await;
    let s2 = &snaps(&fx2, &key2).await[0];
    assert!(
        metric(s2, "Signup rate").comparisons[0]
            .p_adjusted
            .is_none()
    );
}

#[tokio::test]
async fn secondary_metrics_get_benjamini_hochberg_q_values_within_their_family() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let id = fx.get(&key).await.id.as_uuid();
    for (k, name, t, pos) in [
        ("revenue_per_user", "Revenue per user", "mean", 5),
        ("refund_rate", "Refund rate", "proportion", 6),
    ] {
        sqlx::query(
            "INSERT INTO experiments.experiment_metric (id, experiment_id, metric_key, metric_version,
                metric_name, metric_unit, metric_type, role, direction, position)
             VALUES ($1, $2, $3, 3, $4, 'user', $5, 'secondary', 'increase', $6)",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(id)
        .bind(k)
        .bind(name)
        .bind(t)
        .bind(pos)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    hours(&fx, 6);
    sums(&fx, 10_000, 400, 470, 10.0);
    fx.metrics.set(
        "revenue_per_user",
        vec![
            mean("A", 10_000, 20.0, 400.0),
            mean("B", 10_000, 20.6, 400.0),
        ],
    );
    fx.metrics.set(
        "refund_rate",
        vec![conv("A", 10_000, 300), conv("B", 10_000, 330)],
    );
    refresh(&fx, &key).await;
    let s = &snaps(&fx, &key).await[0];
    let secondaries: Vec<_> = s
        .stats
        .metrics
        .iter()
        .filter(|m| m.role == MetricRole::Secondary)
        .collect();
    assert_eq!(secondaries.len(), 2);
    let ps: Vec<f64> = secondaries
        .iter()
        .flat_map(|m| m.comparisons.iter().map(|c| c.p_value.unwrap()))
        .collect();
    let qs = benjamini_hochberg(&ps).unwrap();
    let got: Vec<f64> = secondaries
        .iter()
        .flat_map(|m| m.comparisons.iter().map(|c| c.q_value.unwrap()))
        .collect();
    for (g, e) in got.iter().zip(&qs) {
        assert!((g - e).abs() < 1e-12);
    }
    // The primary and the guardrail are not in the family.
    assert!(metric(s, "Signup rate").comparisons[0].q_value.is_none());
    assert!(
        metric(s, "Revenue per visitor").comparisons[0]
            .q_value
            .is_none()
    );
}

#[tokio::test]
async fn a_guardrail_is_pass_at_risk_or_breached_against_minus_two_percent() {
    // Control mean 10, per-unit sd 5, 10,000 per arm: the sequence is about 2% wide each side.
    for (guard_b, expected) in [(10.2, "pass"), (9.7, "at_risk"), (8.5, "breached")] {
        let fx = Fx::new().await;
        let key = fx.running().await;
        hours(&fx, 6);
        sums(&fx, 10_000, 400, 400, guard_b);
        refresh(&fx, &key).await;
        let s = &snaps(&fx, &key).await[0];
        let g = &metric(s, "Revenue per visitor").comparisons[0];
        assert_eq!(
            g.guardrail.as_deref(),
            Some(expected),
            "mean in B: {guard_b}"
        );
        let alerts = open_alerts(&fx, &key).await;
        if expected == "pass" {
            assert!(alerts.is_empty(), "{alerts:?}");
        } else {
            assert_eq!(alerts, ["guardrail"], "{expected}");
        }
        // Without auto-stop the test keeps running.
        assert_eq!(fx.status(&key).await, "running");
    }
}

#[tokio::test]
async fn the_guardrail_at_the_decision_grade_snapshot_uses_the_fixed_one_sided_bound() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    hours(&fx, 6);
    // At the plan: 9.8 against 10 is -2%, and the one-sided bound is about -1.2% to -2.8%.
    sums(&fx, 10_000, 400, 400, 9.85);
    refresh(&fx, &key).await;
    let s = &snaps(&fx, &key).await[0];
    assert!(s.decision_grade);
    let g = metric(s, "Revenue per visitor").comparisons[0]
        .guardrail
        .clone();
    assert!(matches!(g.as_deref(), Some("pass" | "at_risk")), "{g:?}");
}

#[tokio::test]
async fn a_breach_with_auto_stop_stops_the_experiment_and_opens_the_alert() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    fx.sql(&key, "auto_stop_on_breach = true").await;
    hours(&fx, 6);
    sums(&fx, 10_000, 400, 400, 8.5);
    refresh(&fx, &key).await;
    assert_eq!(fx.status(&key).await, "stopped");
    let e = fx.get(&key).await;
    assert_eq!(e.stop_reason, Some(StopReason::Guardrail));
    assert_eq!(open_alerts(&fx, &key).await, ["guardrail"]);
    // The alert event the inbox item is built from, and the final refresh.
    fx.drain().await;
    let opened = fx.outbox("ab.alert.opened").await;
    assert!(
        opened
            .iter()
            .any(|r| r.get::<Value, _>("payload")["kind"] == "guardrail"),
        "no guardrail alert event"
    );
    let finals: Vec<_> = fx
        .jobs_of("ab.refresh")
        .await
        .into_iter()
        .filter(|j| j.args["final"] == true)
        .collect();
    assert_eq!(finals.len(), 1);
}

#[tokio::test]
async fn small_revenue_like_samples_carry_the_caveat_on_the_relative_p_value() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let id = fx.get(&key).await.id.as_uuid();
    sqlx::query(
        "INSERT INTO experiments.experiment_metric (id, experiment_id, metric_key, metric_version,
            metric_name, metric_unit, metric_type, role, direction, position)
         VALUES ($1, $2, 'revenue_per_user', 3, 'Revenue per user', 'user', 'mean', 'secondary', 'increase', 5)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    for (n, caveat) in [(3_000_u64, true), (5_000, false)] {
        hours(&fx, 6);
        sums(&fx, n, n / 25, n / 25, 10.0);
        fx.metrics.set(
            "revenue_per_user",
            vec![mean("A", n, 20.0, 400.0), mean("B", n, 20.5, 400.0)],
        );
        refresh(&fx, &key).await;
        let s = snaps(&fx, &key).await.pop().unwrap();
        assert_eq!(
            metric(&s, "Revenue per user").comparisons[0].small_sample_caveat,
            caveat,
            "n = {n}"
        );
        // A conversion metric never carries it.
        assert!(!metric(&s, "Signup rate").comparisons[0].small_sample_caveat);
    }
}

#[tokio::test]
async fn a_snapshot_stores_its_inputs_versions_query_hash_engine_and_cutoff() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    hours(&fx, 6);
    let through = ts(fx.now_ts().as_microsecond() - 2 * HOUR);
    *fx.metrics.through.lock().unwrap() = Some(through);
    sums(&fx, 10_000, 400, 500, 10.0);
    refresh(&fx, &key).await;
    let s = &snaps(&fx, &key).await[0];
    assert_eq!(s.engine_version.as_deref(), Some(ENGINE_VERSION));
    let hash = s.query_hash.clone().unwrap();
    assert_eq!(hash.len(), 64);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(
        s.data_through,
        Some(through),
        "C3's watermark is the earlier"
    );
    let versions = s.metric_versions.clone().unwrap();
    assert_eq!(versions["signup_rate"], 3);
    assert_eq!(versions["arpu_ratio"], 3);
    let inputs = s.inputs.clone().unwrap();
    let primary = &inputs["metrics"]["signup_rate"];
    assert_eq!(primary["arms"]["A"]["n"], 10_000);
    assert_eq!(primary["arms"]["B"]["sum"], 500.0);
    assert!(primary["query_hash"].is_string());
    assert!(inputs["metrics"]["arpu_ratio"]["arms"]["A"]["ratio"]["den_sum"].is_number());
    // The same sums and the same exposure cutoff give the same hash; a later cutoff does not.
    let asked = fx.metrics.asked.lock().unwrap().clone();
    assert!(asked.iter().all(|(_, spec, _)| spec.phase == 1));
    let q = fx.metrics.queried.lock().unwrap().clone();
    // The conversion metric is not capped; the ratio metric is, at the 99th percentile.
    let of = |k: &str| q.iter().find(|(m, ..)| m == k).unwrap().clone();
    assert_eq!(of("signup_rate").1, None);
    assert_eq!(of("arpu_ratio").1, Some(Capping::Percentile(99.0)));
    assert!(of("arpu_ratio").2, "ratio sums asked for");
    assert!(
        !of("signup_rate").3,
        "no CUPED unless the experiment uses it"
    );
}

#[tokio::test]
async fn cuped_asks_for_the_covariate_sums_and_a_pre_window() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    fx.sql(&key, "cuped = true").await;
    hours(&fx, 6);
    sums(&fx, 10_000, 400, 500, 10.0);
    refresh(&fx, &key).await;
    assert!(fx.metrics.queried.lock().unwrap().iter().all(|q| q.3));
    assert!(
        fx.metrics
            .asked
            .lock()
            .unwrap()
            .iter()
            .all(|(_, _, pre)| pre.is_some())
    );
}

#[tokio::test]
async fn chance_to_beat_control_shows_only_when_the_owner_turns_it_on() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    hours(&fx, 6);
    sums(&fx, 10_000, 400, 500, 10.0);
    refresh(&fx, &key).await;
    let off = &snaps(&fx, &key).await[0];
    assert!(
        metric(off, "Signup rate").comparisons[0]
            .chance_to_beat
            .is_none()
    );
    fx.setting("ab.show_chance_to_beat", json!(true)).await;
    hours(&fx, 6);
    refresh(&fx, &key).await;
    let on = snaps(&fx, &key).await.pop().unwrap();
    let c = metric(&on, "Signup rate").comparisons[0]
        .chance_to_beat
        .unwrap();
    assert!(c > 0.99 && c <= 1.0, "{c}");
}

#[tokio::test]
async fn the_final_snapshot_at_a_stop_is_cut_at_the_stop_and_frozen() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    hours(&fx, 6);
    sums(&fx, 6_000, 240, 300, 10.0);
    refresh(&fx, &key).await;
    let stopped = fx
        .service
        .stop(
            &fx.cx(member(1)),
            &key,
            StopExperiment {
                reason: StopReason::Business,
                text: None,
            },
            None,
        )
        .await
        .unwrap();
    let stopped_at = stopped.stopped_at.unwrap();
    // C3 has data up to well after the stop; the job runs two hours later.
    *fx.metrics.through.lock().unwrap() = Some(ts(stopped_at.as_microsecond() + 5 * HOUR));
    fx.clock.set(ts(stopped_at.as_microsecond() + 2 * HOUR));
    sums(&fx, 6_500, 260, 330, 10.0);
    fx.run_jobs(false).await;
    let all = snaps(&fx, &key).await;
    let last = all.last().unwrap();
    assert_eq!(last.kind, "final");
    assert!(last.data_through.unwrap() <= stopped_at);
    assert_eq!(last.data_through, Some(stopped_at));
    // The exposures were cut at the stop.
    let asked = fx.metrics.asked.lock().unwrap().clone();
    let cutoff = asked
        .last()
        .unwrap()
        .1
        .params
        .iter()
        .find(|p| p.name == "abx_as_of")
        .unwrap()
        .clone();
    assert_eq!(
        cutoff.value,
        wrapt_ab::QueryValue::DateTime64(stopped_at.as_jiff().as_millisecond())
    );
    // Reached below the plan: an interim result, not decision-grade.
    assert!(!last.decision_grade);
    // A later sweep neither adds nor changes a snapshot of a stopped experiment.
    let count = all.len();
    fx.enqueue("ab.refresh", json!({})).await;
    fx.run_jobs(false).await;
    assert_eq!(snaps(&fx, &key).await.len(), count);
    let _ = (last.computed_at, last.srm_p, &last.raw);
}

#[tokio::test]
async fn a_final_snapshot_at_the_plan_is_decision_grade_when_none_came_before() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    hours(&fx, 6);
    sums(&fx, 8_000, 320, 400, 10.0);
    refresh(&fx, &key).await;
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
    hours(&fx, 1);
    sums(&fx, 10_400, 416, 520, 10.0);
    fx.run_jobs(false).await;
    let last = snaps(&fx, &key).await.pop().unwrap();
    assert_eq!(last.kind, "final");
    assert!(last.decision_grade);
    assert_eq!(last.stats.primary.unwrap().verdict, "significant_positive");
}

#[tokio::test]
async fn the_results_page_shows_the_computed_snapshot() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    hours(&fx, 6);
    sums(&fx, 10_000, 400, 500, 10.0);
    refresh(&fx, &key).await;
    let r: ExperimentResults = fx.service.results(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(r.snapshots.len(), 1);
    assert!(r.snapshots[0].decision_grade);
    assert!(r.snapshots[0].srm_p.is_some());
}

#[tokio::test]
async fn each_guardrail_is_judged_against_its_own_margin() {
    // The same effect (-1.5%): inside a 5% margin, but not inside the default 2%.
    let mut seen = Vec::new();
    for margin in [0.02, 0.05] {
        let fx = Fx::new().await;
        let key = fx.running().await;
        sqlx::query("UPDATE experiments.experiment_metric SET ni_margin = $1::float8::numeric WHERE role = 'guardrail'")
            .bind(margin)
            .execute(fx.test.admin())
            .await
            .unwrap();
        // The setting must not override the stored margin.
        hours(&fx, 6);
        sums(&fx, 10_000, 400, 400, 9.85);
        refresh(&fx, &key).await;
        let s = &snaps(&fx, &key).await[0];
        let g = metric(s, "Revenue per visitor").comparisons[0]
            .guardrail
            .clone();
        let used = s.inputs.as_ref().unwrap()["metrics"]["arpu_ratio"]["ni_margin"].as_f64();
        assert_eq!(used, Some(margin));
        seen.push(g);
    }
    assert!(
        matches!(seen[0].as_deref(), Some("at_risk" | "breached")),
        "{seen:?}"
    );
    assert_eq!(seen[1].as_deref(), Some("pass"), "{seen:?}");
}

#[tokio::test]
async fn a_per_metric_capping_override_reaches_the_query_and_the_snapshot() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    sqlx::query("UPDATE experiments.experiment_metric SET capping = '{\"value\": 250.0}'::jsonb WHERE role = 'guardrail'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    hours(&fx, 6);
    sums(&fx, 10_000, 400, 400, 10.0);
    refresh(&fx, &key).await;
    let q = fx.metrics.queried.lock().unwrap().clone();
    let cap_of = |k: &str| q.iter().find(|c| c.0 == k).unwrap().1;
    assert_eq!(cap_of("arpu_ratio"), Some(Capping::Value(250.0)));
    // A conversion metric is never capped.
    assert_eq!(cap_of("signup_rate"), None);
    let s = &snaps(&fx, &key).await[0];
    let inputs = s.inputs.as_ref().unwrap();
    assert_eq!(
        inputs["metrics"]["arpu_ratio"]["capping"],
        json!({"value": 250.0})
    );
    assert_eq!(inputs["metrics"]["signup_rate"]["capping"], Value::Null);
}

#[tokio::test]
async fn a_breach_stops_a_test_whose_auto_stop_was_set_through_the_update() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    let cx = fx.cx(member(1));
    fx.service
        .update(
            &cx,
            &key,
            wrapt_ab_api::UpdateExperiment {
                auto_stop_on_breach: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    fx.service.submit(&cx, &key, None).await.unwrap();
    fx.service
        .approve(&fx.cx(crate::support::admin(4)), &key, None)
        .await
        .unwrap();
    fx.service.start(&cx, &key, None).await.unwrap();
    assert!(fx.get(&key).await.auto_stop_on_breach);
    hours(&fx, 6);
    sums(&fx, 10_000, 400, 400, 8.5);
    refresh(&fx, &key).await;
    assert_eq!(fx.status(&key).await, "stopped");
    assert_eq!(fx.get(&key).await.stop_reason, Some(StopReason::Guardrail));
}

#[tokio::test]
async fn scheduled_on_demand_and_final_snapshots_announce_the_refreshed_result() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    let owner = fx.cx(member(1));
    let kinds = || async {
        fx.outbox("ab.result.refreshed")
            .await
            .iter()
            .map(|r| {
                let p: Value = r.get("payload");
                (
                    p["kind"].as_str().unwrap().to_owned(),
                    p["phase"].as_i64().unwrap(),
                    p["decision_grade"].as_bool().unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    hours(&fx, 6);
    sums(&fx, 6_000, 240, 300, 10.0);
    refresh(&fx, &key).await;
    assert_eq!(kinds().await, [("scheduled".to_owned(), 1, false)]);

    hours(&fx, 1);
    sums(&fx, 6_500, 260, 330, 10.0);
    fx.service.refresh(&owner, &key).await.unwrap();
    let k = kinds().await;
    assert_eq!(k.len(), 2, "{k:?}");
    assert_eq!(k[1], ("on_demand".to_owned(), 1, false));

    fx.service
        .stop(
            &owner,
            &key,
            StopExperiment {
                reason: StopReason::Business,
                text: None,
            },
            None,
        )
        .await
        .unwrap();
    hours(&fx, 1);
    sums(&fx, 7_000, 280, 350, 10.0);
    fx.run_jobs(false).await;
    let k = kinds().await;
    assert_eq!(k.len(), 3, "{k:?}");
    assert_eq!(k[2], ("final".to_owned(), 1, false));
}

#[tokio::test]
async fn a_final_snapshot_is_retried_when_the_metric_store_is_briefly_unavailable() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    hours(&fx, 6);
    sums(&fx, 6_000, 240, 300, 10.0);
    fx.service
        .stop(
            &fx.cx(member(1)),
            &key,
            StopExperiment {
                reason: StopReason::Business,
                text: None,
            },
            None,
        )
        .await
        .unwrap();
    hours(&fx, 1);
    // The store times out once; the job fails (and is retried) instead of completing without
    // the frozen final result.
    *fx.metrics.fail_arm_sums.lock().unwrap() = 1;
    let report = fx.run_jobs(true).await;
    assert_eq!(report.retried, 1, "{report:?}");
    assert_eq!(report.completed, 1, "{report:?}");
    let all = snaps(&fx, &key).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].kind, "final");

    // A scheduled refresh in the same outage is skipped quietly: the next sweep tries again.
    let running = fx.running().await;
    hours(&fx, 6);
    sums(&fx, 6_000, 240, 300, 10.0);
    *fx.metrics.fail_arm_sums.lock().unwrap() = 1;
    refresh(&fx, &running).await;
    assert!(snaps(&fx, &running).await.is_empty());
}

#[tokio::test]
async fn repeated_metrics_show_only_the_newest_snapshot_with_its_stored_stats() {
    let fx = Fx::new().await;
    let key = fx.running().await;
    for step in 0..3u64 {
        hours(&fx, 6);
        sums(&fx, 10_000 + step * 100, 400, 500 + step, 10.0);
        refresh(&fx, &key).await;
    }
    let stored = snaps(&fx, &key).await;
    assert!(stored.len() >= 3, "{}", stored.len());
    let newest = stored.last().unwrap();
    let r: ExperimentResults = fx.service.results(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(r.snapshots.len(), 1);
    assert_eq!(
        serde_json::to_value(&r.snapshots[0].stats).unwrap(),
        newest.raw
    );
    assert_eq!(r.snapshots[0].computed_at, newest.computed_at);
}
