//! The module's settings: defaults, validation and the kill switch.

use wrapt_ab::{
    AA_POLICY, AaPolicy, CONSENT_OPTION, DEFAULTS, ENABLED, ENVIRONMENTS, FLAG_WRITERS, REVIEWERS,
    SELF_APPROVAL, SHOW_CHANCE_TO_BEAT, SelfApproval,
};
use wrapt_settings::SettingsRegistry;

fn registry() -> SettingsRegistry {
    SettingsRegistry::build(
        wrapt_ab::settings()
            .into_iter()
            .map(|s| ("ab".into(), s))
            .collect(),
    )
    .unwrap()
}

#[test]
fn the_defaults_are_the_owner_decisions_of_plan_d25() {
    assert_eq!(
        SELF_APPROVAL.default_value(),
        SelfApproval::BelowTwoReviewers
    );
    assert_eq!(AA_POLICY.default_value(), AaPolicy::Recommended);
    assert!(!SHOW_CHANCE_TO_BEAT.default_value());
    assert_eq!(CONSENT_OPTION.default_value(), "not_enrolled");
    assert!(REVIEWERS.default_value().0.is_empty());
    assert!(FLAG_WRITERS.default_value().0.is_empty());
    assert_eq!(
        ENVIRONMENTS.default_value().0,
        ["production", "staging", "development"]
    );
    let d = DEFAULTS.default_value();
    assert_eq!(
        (d.alpha, d.power, d.ni_margin, d.max_duration_days),
        (0.05, 0.8, 0.02, 42)
    );
    assert!(ENABLED.default_value().all);
}

#[test]
fn every_setting_is_registered_under_the_ab_owner() {
    let registry = registry();
    for key in [
        "ab.enabled",
        "ab.reviewers",
        "ab.self_approval",
        "ab.flag_writers",
        "ab.environments",
        "ab.aa_policy",
        "ab.defaults",
        "ab.show_chance_to_beat",
        "ab.consent_option",
    ] {
        assert_eq!(registry.get(key).unwrap().owner(), "ab", "{key}");
    }
    assert!(!registry.get("ab.enabled").unwrap().admin_only());
}

#[test]
fn bad_values_are_refused() {
    let registry = registry();
    let envs = registry.get("ab.environments").unwrap();
    assert!(envs.decode(&serde_json::json!(["staging"])).is_err());
    assert!(
        envs.decode(&serde_json::json!(["production", "Staging"]))
            .is_err()
    );
    assert!(
        envs.decode(&serde_json::json!(["production", "qa"]))
            .is_ok()
    );
    let defaults = registry.get("ab.defaults").unwrap();
    assert!(
        defaults
            .decode(&serde_json::json!({"alpha": 1.5, "power": 0.8, "ni_margin": 0.02, "max_duration_days": 42}))
            .is_err()
    );
    assert!(
        defaults
            .decode(&serde_json::json!({"alpha": 0.05, "power": 0.8, "ni_margin": 0.02, "max_duration_days": 0}))
            .is_err()
    );
    let consent = registry.get("ab.consent_option").unwrap();
    assert!(consent.decode(&serde_json::json!("enrolled")).is_err());
    assert!(
        registry
            .get("ab.self_approval")
            .unwrap()
            .decode(&serde_json::json!("whenever"))
            .is_err()
    );
}
