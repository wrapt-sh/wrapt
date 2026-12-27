//! A22: the planner over a catalog metric (C3 baseline, variance and eligible traffic) and the
//! "metric version changed" flag (plan D12, D20).

use serde_json::json;
use uuid::Uuid;
use wrapt_ab::Baseline;
use wrapt_ab_api::{AbError, PlanMetricRef, PlanSample};

use crate::support::{Fx, member};

fn from_catalog(mde: f64) -> PlanSample {
    PlanSample {
        mde_rel: Some(mde),
        metric: Some(PlanMetricRef {
            key: "signup_rate".into(),
            version: 3,
        }),
        ..Default::default()
    }
}

fn baseline() -> Baseline {
    Baseline {
        mean: 0.0407,
        variance: 0.0407 * (1.0 - 0.0407),
        units: 19_320,
        eligible_units_per_day: 690.0,
        audience_applied: false,
    }
}

#[tokio::test]
async fn a_plan_from_a_catalog_metric_takes_baseline_variance_and_traffic_from_c3() {
    let fx = Fx::new().await;
    *fx.metrics.baseline.lock().unwrap() = Some(baseline());
    let cx = fx.cx(member(1));
    let plan = fx
        .service
        .plan(&cx, from_catalog(0.13), None)
        .await
        .unwrap();
    // The PRD's worked example: the same numbers as explicit inputs.
    for n in &plan.units_per_arm {
        assert!((22_800..=23_600).contains(n), "{n}");
    }
    assert_eq!(plan.duration_days, Some(70));
    let b = plan.baseline.expect("the baseline used is reported");
    assert!((b.mean - 0.0407).abs() < 1e-12);
    assert!((b.eligible_units_per_day - 690.0).abs() < 1e-12);
    assert_eq!(b.days, 28);
    assert!(!b.audience_applied);
    let asked = fx.metrics.baselines_asked.lock().unwrap().clone();
    assert_eq!(asked, [("signup_rate".to_owned(), None, 28)]);
}

#[tokio::test]
async fn explicit_inputs_win_over_the_catalog_and_an_unwired_catalog_is_unavailable() {
    let fx = Fx::new().await;
    *fx.metrics.baseline.lock().unwrap() = Some(baseline());
    let cx = fx.cx(member(1));
    let mut input = from_catalog(0.13);
    input.eligible_units_per_day = Some(2_000.0);
    let plan = fx.service.plan(&cx, input, None).await.unwrap();
    assert_eq!(plan.duration_days, Some(28), "2,000 a day, not 690");
    // No baseline from C3 (the catalog cannot give one for this metric): the port's error shows.
    *fx.metrics.baseline.lock().unwrap() = None;
    assert_eq!(
        fx.service
            .plan(&cx, from_catalog(0.13), None)
            .await
            .unwrap_err(),
        AbError::MetricsUnavailable
    );
    // An unknown metric version is a not found.
    let mut unknown = from_catalog(0.13);
    unknown.metric.as_mut().unwrap().version = 9;
    assert_eq!(
        fx.service.plan(&cx, unknown, None).await.unwrap_err(),
        AbError::NotFound
    );
}

#[tokio::test]
async fn an_audience_must_be_a_saved_one_and_is_passed_to_the_catalog() {
    let fx = Fx::new().await;
    *fx.metrics.baseline.lock().unwrap() = Some(baseline());
    let cx = fx.cx(member(1));
    let mut input = from_catalog(0.13);
    input.audience = Some("Returning visitors".into());
    let AbError::Invalid(errors) = fx.service.plan(&cx, input.clone(), None).await.unwrap_err()
    else {
        panic!("expected a field error");
    };
    assert_eq!(errors[0].pointer, "/audience");
    sqlx::query(
        "INSERT INTO experiments.audience (id, name, property_id, condition, created_by)
         VALUES ($1, 'Returning visitors', 1, $2, $3)",
    )
    .bind(Uuid::now_v7())
    .bind(json!({"returning": true}))
    .bind(crate::support::user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.service.plan(&cx, input, None).await.unwrap();
    let asked = fx.metrics.baselines_asked.lock().unwrap().clone();
    assert_eq!(asked[0].1.as_deref(), Some("Returning visitors"));
    // An audience without a metric has nothing to take traffic from.
    let AbError::Invalid(errors) = fx
        .service
        .plan(
            &cx,
            PlanSample {
                audience: Some("Returning visitors".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err()
    else {
        panic!("expected a field error");
    };
    assert!(errors.iter().any(|e| e.pointer == "/audience"));
}

fn versioned(key: &str, version: u32) -> serde_json::Value {
    json!({
        "key": key, "slug": "signup_rate", "namespace": "web", "source": "product",
        "version": version, "status": "certified", "name": "Signup rate",
    })
}

#[tokio::test]
async fn the_metrics_consumer_flags_experiments_pinned_to_an_older_version() {
    let fx = Fx::new().await;
    let key = fx.running().await; // pins signup_rate@3 and arpu_ratio@3
    let other = fx.ready().await; // a draft pins the same metrics
    // Only the first has anything to do with the event below, but both pin the same metrics;
    // an event for another metric changes neither.
    fx.inject_payload(
        "analytics.metric.versioned",
        "analytics",
        "MET-7",
        Uuid::now_v7(),
        versioned("revenue_per_user", 4),
    )
    .await;
    fx.drain().await;
    let e = fx.get(&key).await;
    assert!(!e.metric_version_changed);
    assert!(e.metrics.iter().all(|m| m.newer_version.is_none()));

    // The same version, or an older one, is not a change.
    for v in [3, 2] {
        fx.inject_payload(
            "analytics.metric.versioned",
            "analytics",
            "MET-1",
            Uuid::now_v7(),
            versioned("signup_rate", v),
        )
        .await;
    }
    fx.drain().await;
    assert!(!fx.get(&key).await.metric_version_changed);

    // A newer one sets the flag on every experiment that pins the metric, on that metric only.
    fx.inject_payload(
        "analytics.metric.versioned",
        "analytics",
        "MET-1",
        Uuid::now_v7(),
        versioned("signup_rate", 4),
    )
    .await;
    fx.drain().await;
    for k in [&key, &other] {
        let e = fx.get(k).await;
        assert!(e.metric_version_changed, "{k}");
        let signup = e
            .metrics
            .iter()
            .find(|m| m.key.as_deref() == Some("signup_rate"))
            .unwrap();
        assert_eq!(signup.version, Some(3), "the pin does not move");
        assert_eq!(signup.newer_version, Some(4));
        let arpu = e
            .metrics
            .iter()
            .find(|m| m.key.as_deref() == Some("arpu_ratio"))
            .unwrap();
        assert_eq!(arpu.newer_version, None);
    }

    // A later event with an even newer version moves the note; a repeat changes nothing.
    fx.inject_payload(
        "analytics.metric.versioned",
        "analytics",
        "MET-1",
        Uuid::now_v7(),
        versioned("signup_rate", 6),
    )
    .await;
    fx.drain().await;
    let signup = fx
        .get(&key)
        .await
        .metrics
        .into_iter()
        .find(|m| m.key.as_deref() == Some("signup_rate"))
        .unwrap();
    assert_eq!(signup.newer_version, Some(6));
}
