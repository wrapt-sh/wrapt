//! Meetings runtime settings: the gate, the import rules and the retention windows (plan D6, D19).

use serde_json::json;
use wrapt_settings::{Gate, SettingKind, SettingsRegistry};

fn registry() -> SettingsRegistry {
    SettingsRegistry::build(
        wrapt_meetings::settings()
            .into_iter()
            .map(|s| ("meetings".into(), s))
            .collect(),
    )
    .unwrap()
}

#[test]
fn defaults_follow_the_plan() {
    assert_eq!(wrapt_meetings::ENABLED.name(), "meetings.enabled");
    assert_eq!(wrapt_meetings::ENABLED.default_value(), Gate::on());
    assert_eq!(
        wrapt_meetings::OPT_OUT_MARKERS.name(),
        "meetings.rules.opt_out_markers"
    );
    assert_eq!(
        wrapt_meetings::OPT_OUT_MARKERS.default_value().0,
        ["[no-record]", "#norecord"]
    );
    assert_eq!(wrapt_meetings::OPT_OUT_ACTION.default_value(), "private");
    assert!(wrapt_meetings::IMPORT_HOSTED_BY_OTHERS.default_value());
}

#[test]
fn the_gate_is_public_and_the_rest_are_admin_only() {
    let registry = registry();
    let gate = registry.get("meetings.enabled").unwrap();
    assert_eq!(gate.kind(), SettingKind::Gate);
    assert!(!gate.admin_only());
    for key in [
        "meetings.rules.opt_out_markers",
        "meetings.rules.opt_out_action",
        "meetings.rules.import_hosted_by_others",
    ] {
        let spec = registry.get(key).unwrap();
        assert_eq!(spec.owner(), "meetings");
        assert_eq!(spec.kind(), SettingKind::Value);
        assert!(spec.admin_only(), "{key}");
        assert!(!spec.description().is_empty(), "{key}");
    }
}

fn spec(key: &str) -> wrapt_settings::SettingSpec {
    wrapt_meetings::settings()
        .into_iter()
        .find(|s| s.key() == key)
        .unwrap()
}

#[test]
fn opt_out_action_is_private_or_skip() {
    let spec = spec("meetings.rules.opt_out_action");
    for ok in ["private", "skip"] {
        assert!(spec.decode(&json!(ok)).is_ok(), "{ok}");
    }
    for bad in [json!("import"), json!(""), json!(3)] {
        assert!(spec.decode(&bad).is_err(), "{bad}");
    }
}

#[test]
fn markers_are_trimmed_deduplicated_and_bounded() {
    let spec = spec("meetings.rules.opt_out_markers");
    assert!(
        spec.decode(&json!([])).is_ok(),
        "an empty list switches the rule off"
    );
    assert!(
        spec.decode(&json!([" [no-record] ", "[no-record]", ""]))
            .is_ok()
    );
    assert!(spec.decode(&json!(["x".repeat(81)])).is_err());
    let many: Vec<String> = (0..21).map(|i| format!("#m{i}")).collect();
    assert!(spec.decode(&json!(many)).is_err());
    assert!(spec.decode(&json!("[no-record]")).is_err());
}

#[tokio::test]
async fn gate_off_means_disabled_and_back_on_reopens() {
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{Principal, PrincipalKind, Role};
    use wrapt_meetings_api::MeetingsError;
    use wrapt_settings::{Settings, SettingsConfig};
    use wrapt_testkit::{TestDb, manual_clock};

    let test = TestDb::new().await.unwrap();
    let settings = Settings::new(
        test.db().clone(),
        manual_clock(),
        registry(),
        SettingsConfig::default(),
    );
    let user = UserId::from_uuid(uuid::Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0001,
    ));
    let principal = Principal::new(user, Role::Member, PrincipalKind::Session);
    assert_eq!(
        wrapt_meetings::ensure_enabled(&settings, &principal),
        Ok(())
    );
    for (all, expected) in [(false, Err(MeetingsError::Disabled)), (true, Ok(()))] {
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
             VALUES ('meetings.enabled', $1, 1, $2, now())
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1",
        )
        .bind(json!({"all":all,"groups":[],"users":[],"percentage":0}))
        .bind(json!({"type":"user","user_id":user}))
        .execute(test.admin())
        .await
        .unwrap();
        settings.load().await.unwrap();
        assert_eq!(
            wrapt_meetings::ensure_enabled(&settings, &principal),
            expected
        );
    }
}

#[test]
fn recording_settings_default_and_validate() {
    assert_eq!(
        wrapt_meetings::RECORDINGS_MAX_BYTES.default_value(),
        20 * 1024 * 1024 * 1024
    );
    assert_eq!(wrapt_meetings::RECORDINGS_UNMATCHED_DAYS.default_value(), 7);
    let max = spec("meetings.recordings.max_bytes");
    assert!(max.admin_only());
    for bad in [json!(0), json!(-5), json!(2_000_000_000_000_i64)] {
        assert!(max.decode(&bad).is_err(), "{bad}");
    }
    assert!(max.decode(&json!(1_000_000)).is_ok());
    let days = spec("meetings.recordings.unmatched_days");
    for bad in [json!(0), json!(91)] {
        assert!(days.decode(&bad).is_err(), "{bad}");
    }
    assert!(days.decode(&json!(7)).is_ok());
}

#[test]
fn keyword_rules_default_to_hr_interview_performance_salary_private() {
    assert_eq!(wrapt_meetings::KEYWORDS.name(), "meetings.rules.keywords");
    let defaults = wrapt_meetings::KEYWORDS.default_value().0;
    let words: Vec<&str> = defaults.iter().map(|k| k.keyword.as_str()).collect();
    assert_eq!(words, ["HR", "Interview", "Performance", "Salary"]);
    assert!(
        defaults
            .iter()
            .all(|k| k.action == wrapt_meetings::rules::KeywordAction::Private)
    );
    let registry = registry();
    let spec = registry.get("meetings.rules.keywords").unwrap();
    assert!(spec.admin_only());
    assert!(!spec.description().is_empty());
}

#[test]
fn keyword_rules_are_validated_trimmed_and_deduplicated() {
    let spec = spec("meetings.rules.keywords");
    assert!(
        spec.decode(&json!([])).is_ok(),
        "an empty list switches the rules off"
    );
    assert!(
        spec.decode(&json!([
            {"keyword": " Layoff ", "action": "skip"},
            {"keyword": "layoff", "action": "private"},
            {"keyword": "", "action": "private"}
        ]))
        .is_ok()
    );
    for bad in [
        json!([{"keyword": "x", "action": "import"}]),
        json!([{"keyword": "x"}]),
        json!(["x"]),
        json!([{"keyword": "x".repeat(81), "action": "skip"}]),
    ] {
        assert!(spec.decode(&bad).is_err(), "{bad}");
    }
}
