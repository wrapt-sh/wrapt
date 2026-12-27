//! Golden-vector tests: `compare` and `confidence_sequence` against gbstats (plan DT8, D5).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{DIST, MOMENT, Recorder, Tol, load, num};
use serde_json::Value;
use wrapt_ab_stats::{
    AnalysisConfig, AnalysisMode, ArmStats, Effect, MetricKind, NotComparable, NotEstimableReason,
    PowerConfig, PowerMetric, PowerTarget, SrmEvidence, benjamini_hochberg, compare,
    confidence_sequence, holm, plan, srm_chi2, srm_sequential,
};

fn metric(s: &str) -> MetricKind {
    match s {
        "conversion" => MetricKind::Conversion,
        "mean" => MetricKind::Mean,
        "ratio" => MetricKind::Ratio,
        other => panic!("unknown metric {other}"),
    }
}

fn config(case: &Value) -> AnalysisConfig {
    let mut cfg = AnalysisConfig::new(metric(case["metric"].as_str().unwrap()));
    cfg.cuped = case["cuped"].as_bool().unwrap();
    cfg.alpha = num(&case["alpha"]);
    cfg.mode = match case["mode"]["kind"].as_str().unwrap() {
        "fixed" => AnalysisMode::Fixed,
        "sequential" => AnalysisMode::Sequential {
            n_star: case["mode"]["n_star"].as_u64().unwrap(),
        },
        other => panic!("unknown mode {other}"),
    };
    // the fixtures include arms below the production minimums
    cfg.min_units = 2;
    cfg.min_conversions = 0;
    cfg
}

fn arm(case: &Value, key: &str) -> ArmStats {
    serde_json::from_value(case[key].clone()).unwrap()
}

fn reason(code: &str) -> NotEstimableReason {
    match code {
        "ZERO_NEGATIVE_VARIANCE" => NotEstimableReason::ZeroVariance,
        "ZERO_NEGATIVE_BASELINE_VARIATION" => NotEstimableReason::ZeroControlMean,
        other => panic!("unknown oracle error {other}"),
    }
}

fn check_effect(
    rec: &mut Recorder,
    id: &str,
    scale: &str,
    ours: &Effect,
    exp: &Value,
    sequential: bool,
) {
    let f = |name: &str| format!("{scale}.{name}");
    rec.check(
        "moment",
        MOMENT,
        id,
        &f("estimate"),
        ours.estimate,
        num(&exp["estimate"]),
    );
    rec.check("moment", MOMENT, id, &f("se"), ours.se, num(&exp["se"]));
    rec.check(
        "dist",
        DIST,
        id,
        &f("ci.lower"),
        ours.ci.0,
        num(&exp["ci"][0]),
    );
    rec.check(
        "dist",
        DIST,
        id,
        &f("ci.upper"),
        ours.ci.1,
        num(&exp["ci"][1]),
    );
    rec.check(
        "dist",
        DIST,
        id,
        &f("p_value"),
        ours.p_value,
        num(&exp["p_value"]),
    );
    rec.check(
        "dist",
        DIST,
        id,
        &f("chance_to_beat_control"),
        ours.chance_to_beat_control,
        num(&exp["chance_to_win"]),
    );
    match (&ours.one_sided, sequential) {
        (None, true) => {}
        (Some((lo, hi)), false) => {
            rec.check(
                "dist",
                DIST,
                id,
                &f("one_sided.lower"),
                *lo,
                num(&exp["one_sided"][0]),
            );
            rec.check(
                "dist",
                DIST,
                id,
                &f("one_sided.upper"),
                *hi,
                num(&exp["one_sided"][1]),
            );
        }
        _ => rec.fail(id, &format!("{scale}.one_sided presence differs from mode")),
    }
}

#[test]
fn compare_matches_gbstats() {
    let file = load("compare.json");
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 100, "fixture shrank: {}", cases.len());
    let mut rec = Recorder::default();
    for case in cases {
        let id = case["id"].as_str().unwrap();
        let exp = &case["expected"];
        let cfg = config(case);
        let sequential = matches!(cfg.mode, AnalysisMode::Sequential { .. });
        let got = compare(&arm(case, "control"), &arm(case, "treatment"), &cfg);

        if let Some(code) = exp["error"].as_str() {
            let want = NotComparable::NotEstimable(reason(code));
            if got != Err(want.clone()) {
                rec.fail(id, &format!("expected {want:?}, got {got:?}"));
            }
            continue;
        }
        let est = match got {
            Ok(e) => e,
            Err(e) => {
                rec.fail(id, &format!("expected an estimate, got {e:?}"));
                continue;
            }
        };
        // theta
        match (&exp["theta"], est.theta) {
            (Value::Null, None) => {}
            (v, Some(t)) if !v.is_null() => rec.check("moment", MOMENT, id, "theta", t, num(v)),
            (v, t) => rec.fail(id, &format!("theta: oracle {v}, ours {t:?}")),
        }
        rec.check("moment", MOMENT, id, "dof", est.dof, num(&exp["dof"]));
        let pooled = exp["pooled_pre_mean"].as_f64();
        for (name, ours) in [("control", &est.control), ("treatment", &est.treatment)] {
            let e = &exp[name];
            rec.check(
                "moment",
                MOMENT,
                id,
                &format!("{name}.mean"),
                ours.mean,
                num(&e["mean"]),
            );
            rec.check(
                "moment",
                MOMENT,
                id,
                &format!("{name}.variance"),
                ours.variance,
                num(&e["variance"]),
            );
            if ours.n != e["n"].as_u64().unwrap() {
                rec.fail(id, &format!("{name}.n differs"));
            }
            let gb = num(&e["gbstats_mean"]);
            let adjusted = match (est.theta, pooled) {
                (Some(t), Some(p)) => gb + t * p,
                _ => gb,
            };
            rec.check(
                "moment",
                MOMENT,
                id,
                &format!("{name}.adjusted_mean"),
                ours.adjusted_mean,
                adjusted,
            );
            // without CUPED (or after a fallback) the adjusted mean is the mean
            if est.theta.is_none() {
                rec.check(
                    "moment",
                    MOMENT,
                    id,
                    &format!("{name}.adjusted_mean==mean"),
                    ours.adjusted_mean,
                    ours.mean,
                );
            }
        }
        check_effect(
            &mut rec,
            id,
            "absolute",
            &est.absolute,
            &exp["absolute"],
            sequential,
        );
        check_effect(
            &mut rec,
            id,
            "relative",
            &est.relative,
            &exp["relative"],
            sequential,
        );
    }
    rec.finish("compare.json");
}

#[test]
fn confidence_sequence_matches_gbstats() {
    let file = load("sequential.json");
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 30);
    let mut rec = Recorder::default();
    for case in cases {
        let id = case["id"].as_str().unwrap();
        let exp = &case["expected"];
        let (lo, hi) = confidence_sequence(
            num(&case["est"]),
            num(&case["sd"]),
            case["t"].as_u64().unwrap(),
            case["n_star"].as_u64().unwrap(),
            num(&case["alpha"]),
        );
        rec.check("dist", DIST, id, "lower", lo, num(&exp["lower"]));
        rec.check("dist", DIST, id, "upper", hi, num(&exp["upper"]));
    }
    rec.finish("sequential.json");
}

// ---- SRM, power and multiple-comparison families (plan DT8, G3) ----

fn int_vec(v: &Value) -> Vec<u64> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_u64().unwrap())
        .collect()
}

fn f64_vec(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(num).collect()
}

#[test]
fn srm_chi2_matches_gbstats() {
    let file = load("srm.json");
    let cases = file["chi2"].as_array().unwrap();
    assert!(cases.len() >= 15);
    let mut rec = Recorder::default();
    for case in cases {
        let id = case["id"].as_str().unwrap();
        let p = srm_chi2(&int_vec(&case["observed"]), &f64_vec(&case["weights"]));
        rec.check(
            "dist",
            DIST,
            id,
            "p_value",
            p,
            num(&case["expected"]["p_value"]),
        );
    }
    rec.finish("srm.json chi2");
}

#[test]
fn srm_sequential_matches_ssrm_test() {
    let file = load("srm.json");
    let cases = file["sequential"].as_array().unwrap();
    assert!(cases.len() >= 10);
    let mut rec = Recorder::default();
    for case in cases {
        let id = case["id"].as_str().unwrap();
        let exp = &case["expected"];
        let alpha = num(&case["alpha"]);
        let got = srm_sequential(
            &int_vec(&case["cumulative"]),
            &f64_vec(&case["weights"]),
            alpha,
        );
        let Ok(SrmEvidence::BayesFactor {
            log_bayes_factor,
            p_value,
            alert,
        }) = got
        else {
            rec.fail(id, &format!("expected a Bayes factor, got {got:?}"));
            continue;
        };
        rec.check(
            "dist",
            DIST,
            id,
            "log_bayes_factor",
            log_bayes_factor,
            num(&exp["log_bayes_factor"]),
        );
        rec.check(
            "dist",
            DIST,
            id,
            "p_value",
            p_value,
            num(&exp["bayes_factor_p_value"]),
        );
        if alert != exp["alert"].as_bool().unwrap() {
            rec.fail(id, "alert differs");
        }
    }
    rec.finish("srm.json sequential");
}

fn power_config(c: &Value) -> PowerConfig {
    let metric = if let Some(m) = c["metric"].get("conversion") {
        PowerMetric::Conversion {
            baseline: num(&m["baseline"]),
        }
    } else {
        let m = &c["metric"]["continuous"];
        PowerMetric::Continuous {
            mean: num(&m["mean"]),
            variance: num(&m["variance"]),
        }
    };
    let target = if let Some(m) = c["target"].get("mde") {
        PowerTarget::Mde(num(m))
    } else {
        PowerTarget::TotalUnits(c["target"]["total_units"].as_u64().unwrap())
    };
    let mut cfg = PowerConfig::new(metric, target, num(&c["eligible_units_per_day"]));
    cfg.alpha = num(&c["alpha"]);
    cfg.power = num(&c["power"]);
    cfg.weights = f64_vec(&c["weights"]);
    cfg.cuped_correlation = c["cuped_correlation"].as_f64();
    cfg.max_duration_days = u32::try_from(c["max_duration_days"].as_u64().unwrap()).unwrap();
    cfg
}

#[test]
fn power_plan_matches_closed_forms() {
    let file = load("power.json");
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 20);
    let mut rec = Recorder::default();
    for case in cases {
        let id = case["id"].as_str().unwrap();
        let exp = &case["expected"];
        let got = match plan(&power_config(&case["config"])) {
            Ok(p) => p,
            Err(e) => {
                rec.fail(id, &format!("expected a plan, got {e:?}"));
                continue;
            }
        };
        if got.units_per_arm != int_vec(&exp["units_per_arm"]) {
            rec.fail(id, &format!("units_per_arm {:?}", got.units_per_arm));
        }
        if got.total_units != exp["total_units"].as_u64().unwrap() {
            rec.fail(id, "total_units differs");
        }
        if u64::from(got.duration_days) != exp["duration_days"].as_u64().unwrap() {
            rec.fail(id, &format!("duration_days {}", got.duration_days));
        }
        if got.exceeds_max_duration != exp["exceeds_max_duration"].as_bool().unwrap() {
            rec.fail(id, "exceeds_max_duration differs");
        }
        match (got.mde_relative, &exp["mde_relative"]) {
            (None, Value::Null) => {}
            (Some(m), v) if !v.is_null() => rec.check("dist", DIST, id, "mde_relative", m, num(v)),
            (m, v) => rec.fail(id, &format!("mde_relative: ours {m:?}, oracle {v}")),
        }
    }
    rec.finish("power.json");
}

#[test]
fn multiple_comparisons_match_oracle() {
    const TIGHT: Tol = Tol {
        rtol: 1e-12,
        atol: 1e-15,
    };
    let file = load("multiple.json");
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 10);
    let mut rec = Recorder::default();
    for case in cases {
        let id = case["id"].as_str().unwrap();
        let p = f64_vec(&case["p_values"]);
        for (name, got) in [
            ("holm", holm(&p).unwrap()),
            ("bh", benjamini_hochberg(&p).unwrap()),
        ] {
            let want = f64_vec(&case["expected"][name]);
            assert_eq!(got.len(), want.len(), "{id}");
            for (i, (g, w)) in got.iter().zip(&want).enumerate() {
                rec.check("dist", TIGHT, id, &format!("{name}[{i}]"), *g, *w);
            }
        }
    }
    rec.finish("multiple.json");
}
