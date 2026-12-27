//! Tasks runtime registration and archive-window validation (module author guide §11).

use serde_json::json;
use wrapt_settings::{Gate, SettingKind, SettingsRegistry};

#[test]
fn the_gate_is_public_and_the_archive_window_is_admin_only() {
    let specs = wrapt_tasks::settings();
    assert_eq!(specs.len(), 3);
    assert_eq!(wrapt_tasks::ENABLED.name(), "tasks.enabled");
    assert_eq!(wrapt_tasks::ENABLED.default_value(), Gate::on());
    assert_eq!(
        wrapt_tasks::ARCHIVE_AFTER_DAYS.name(),
        "tasks.archive_after_days"
    );
    assert_eq!(wrapt_tasks::ARCHIVE_AFTER_DAYS.default_value(), 180);
    let registry =
        SettingsRegistry::build(specs.into_iter().map(|s| ("tasks".into(), s)).collect()).unwrap();
    let gate = registry.get("tasks.enabled").unwrap();
    assert_eq!(gate.owner(), "tasks");
    assert_eq!(gate.kind(), SettingKind::Gate);
    assert!(!gate.admin_only());
    assert!(!gate.description().is_empty());
    assert_eq!(
        gate.default_json(),
        &json!({"all":true,"groups":[],"users":[],"percentage":0})
    );
    let days = registry.get("tasks.archive_after_days").unwrap();
    assert_eq!(days.owner(), "tasks");
    assert_eq!(days.kind(), SettingKind::Value);
    assert!(days.admin_only());
    assert!(!days.description().is_empty());
    assert_eq!(days.default_json(), &json!(180));
}

#[test]
fn archive_days_accepts_only_the_inclusive_one_to_3650_range() {
    let spec = wrapt_tasks::settings()
        .into_iter()
        .find(|s| s.key() == "tasks.archive_after_days")
        .unwrap();
    for value in [json!(-1), json!(0), json!(3651), json!(1.5), json!("180")] {
        let errors = spec.decode(&value).err().unwrap();
        assert!(errors.iter().all(|e| e.pointer == "/value"), "{errors:?}");
    }
    for value in [1, 180, 3650] {
        assert!(spec.decode(&json!(value)).is_ok());
    }
}
