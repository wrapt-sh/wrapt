//! Revenue runtime settings (plan D2, KR11): defaults, the gate, validation.

use serde_json::json;
use wrapt_settings::{Gate, SettingKind, SettingsRegistry};

fn spec(key: &str) -> wrapt_settings::SettingSpec {
    wrapt_revenue::settings()
        .into_iter()
        .find(|s| s.key() == key)
        .unwrap_or_else(|| panic!("no setting {key}"))
}

#[test]
fn the_gate_is_public_and_on_and_the_rest_are_admin_only_with_the_plan_defaults() {
    assert_eq!(wrapt_revenue::ENABLED.name(), "revenue.enabled");
    assert_eq!(wrapt_revenue::ENABLED.default_value(), Gate::on());
    let registry = SettingsRegistry::build(
        wrapt_revenue::settings()
            .into_iter()
            .map(|s| ("revenue".into(), s))
            .collect(),
    )
    .unwrap();
    let gate = registry.get("revenue.enabled").unwrap();
    assert_eq!(gate.kind(), SettingKind::Gate);
    assert!(!gate.admin_only());
    let defaults = [
        ("revenue.reporting_timezone", json!("Europe/London")),
        ("revenue.business_hours", json!("08:00-20:00")),
        ("revenue.build_interval_business_min", json!(30)),
        ("revenue.build_interval_other_min", json!(60)),
        ("revenue.nightly_cron", json!("0 2 * * *")),
        ("revenue.recorded_window_days", json!(7)),
        ("revenue.drift_alert_bp", json!(50)),
        ("revenue.webhook_failure_alert_min", json!(15)),
        ("revenue.l8_threshold_cents", json!(-20000)),
        ("revenue.archive_retention_years", json!(10)),
        ("revenue.metrics_namespace", json!("")),
    ];
    for (key, default) in defaults {
        let s = registry.get(key).unwrap_or_else(|| panic!("missing {key}"));
        assert_eq!(s.default_json(), &default, "{key}");
        assert!(s.admin_only(), "{key}");
        assert!(!s.description().is_empty(), "{key}");
    }
    assert_eq!(wrapt_revenue::settings().len(), 12);
}

#[test]
fn the_reporting_timezone_must_be_a_real_zone() {
    let s = spec("revenue.reporting_timezone");
    for bad in [json!("Mars/Olympus"), json!(""), json!(5)] {
        assert!(s.decode(&bad).is_err(), "{bad}");
    }
    for good in ["Europe/London", "UTC", "America/New_York"] {
        assert!(s.decode(&json!(good)).is_ok(), "{good}");
    }
}

#[test]
fn business_hours_are_two_clock_times_in_order() {
    let s = spec("revenue.business_hours");
    for bad in [
        json!("8-20"),
        json!("25:00-26:00"),
        json!("20:00-08:00"),
        json!("08:00-08:00"),
        json!("08:00"),
        json!("08:60-20:00"),
    ] {
        assert!(s.decode(&bad).is_err(), "{bad}");
    }
    assert!(s.decode(&json!("08:00-20:00")).is_ok());
    assert!(s.decode(&json!("00:00-23:59")).is_ok());
    // The en dash of the plan text is accepted and stored with a hyphen.
    let decoded = s.decode(&json!("08:00\u{2013}20:00")).unwrap();
    assert_eq!(decoded.json(), &json!("08:00-20:00"));
}

#[test]
fn intervals_windows_and_thresholds_are_bounded() {
    for (key, bad, good) in [
        (
            "revenue.build_interval_business_min",
            vec![0, 1441],
            vec![1, 30, 1440],
        ),
        (
            "revenue.build_interval_other_min",
            vec![0, 1441],
            vec![1, 60, 1440],
        ),
        ("revenue.recorded_window_days", vec![0, 91], vec![1, 7, 90]),
        ("revenue.drift_alert_bp", vec![0, 10001], vec![1, 50, 10000]),
        (
            "revenue.webhook_failure_alert_min",
            vec![0, 1441],
            vec![1, 15, 1440],
        ),
        (
            "revenue.archive_retention_years",
            vec![0, 51],
            vec![1, 10, 50],
        ),
    ] {
        let s = spec(key);
        for v in bad {
            assert!(s.decode(&json!(v)).is_err(), "{key} {v}");
        }
        for v in good {
            assert!(s.decode(&json!(v)).is_ok(), "{key} {v}");
        }
    }
    let l8 = spec("revenue.l8_threshold_cents");
    assert!(
        l8.decode(&json!(0)).is_err(),
        "a contraction threshold is negative"
    );
    assert!(l8.decode(&json!(5)).is_err());
    assert!(l8.decode(&json!(-1)).is_ok());
}

#[test]
fn the_nightly_cron_is_a_five_field_pattern() {
    let s = spec("revenue.nightly_cron");
    for bad in [json!("every night"), json!("0 0 2 * * *"), json!("")] {
        assert!(s.decode(&bad).is_err(), "{bad}");
    }
    assert!(s.decode(&json!("30 3 * * 1-5")).is_ok());
}

#[test]
fn the_metrics_namespace_is_empty_or_a_clean_namespace() {
    let s = spec("revenue.metrics_namespace");
    for bad in [
        json!(" acme"),
        json!("a\nb"),
        json!("x".repeat(101)),
        json!(5),
    ] {
        assert!(s.decode(&bad).is_err(), "{bad}");
    }
    for good in [json!(""), json!("acme"), json!("demo")] {
        assert!(s.decode(&good).is_ok(), "{good}");
    }
}
