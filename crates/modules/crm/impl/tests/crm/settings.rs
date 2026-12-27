//! CRM runtime registration and retention validation (module author guide section 11).

use serde_json::json;
use wrapt_settings::{Gate, SettingKind, SettingsRegistry};

#[test]
fn the_gate_is_public_and_the_retention_window_is_admin_only() {
    let specs = wrapt_crm::settings();
    assert_eq!(specs.len(), 3);
    assert_eq!(wrapt_crm::ENABLED.name(), "crm.enabled");
    assert_eq!(wrapt_crm::ENABLED.default_value(), Gate::on());
    assert_eq!(
        wrapt_crm::PERSON_RETENTION_MONTHS.name(),
        "crm.person_retention_months"
    );
    assert_eq!(wrapt_crm::PERSON_RETENTION_MONTHS.default_value(), 24);
    let registry =
        SettingsRegistry::build(specs.into_iter().map(|s| ("crm".into(), s)).collect()).unwrap();
    let gate = registry.get("crm.enabled").unwrap();
    assert_eq!(gate.owner(), "crm");
    assert_eq!(gate.kind(), SettingKind::Gate);
    assert!(!gate.admin_only());
    assert!(!gate.description().is_empty());
    assert_eq!(
        gate.default_json(),
        &json!({"all":true,"groups":[],"users":[],"percentage":0})
    );
    let months = registry.get("crm.person_retention_months").unwrap();
    assert_eq!(months.owner(), "crm");
    assert_eq!(months.kind(), SettingKind::Value);
    assert!(months.admin_only());
    assert!(!months.description().is_empty());
    assert_eq!(months.default_json(), &json!(24));
    // The web lead source is an admin-only gate that is off until the owner turns it on.
    assert_eq!(wrapt_crm::WEB_LEAD_SOURCE.name(), "crm.web_lead_source");
    assert_eq!(wrapt_crm::WEB_LEAD_SOURCE.default_value(), Gate::off());
    let lead = registry.get("crm.web_lead_source").unwrap();
    assert_eq!(lead.kind(), SettingKind::Gate);
    assert!(lead.admin_only());
    assert!(!lead.description().is_empty());
}

#[test]
fn retention_accepts_only_the_inclusive_one_to_240_range() {
    let spec = wrapt_crm::settings()
        .into_iter()
        .find(|s| s.key() == "crm.person_retention_months")
        .unwrap();
    for value in [json!(-1), json!(0), json!(241), json!(1.5), json!("24")] {
        let errors = spec.decode(&value).err().unwrap();
        assert!(errors.iter().all(|e| e.pointer == "/value"), "{errors:?}");
    }
    for value in [1, 24, 240] {
        assert!(spec.decode(&json!(value)).is_ok());
    }
}
