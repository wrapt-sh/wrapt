//! The Notes kill switch is a plain platform registration item (module author guide §11).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use wrapt_settings::{Gate, SettingKind, SettingsRegistry};

#[test]
fn the_exported_key_is_client_visible_and_defaults_to_on() {
    let specs = wrapt_notes::settings();
    assert_eq!(specs.len(), 1);
    assert_eq!(wrapt_notes::ENABLED.name(), "notes.enabled");
    assert_eq!(wrapt_notes::ENABLED.default_value(), Gate::on());
    let registry = SettingsRegistry::build(
        specs
            .into_iter()
            .map(|spec| ("notes".into(), spec))
            .collect(),
    )
    .unwrap();
    let spec = registry.get(wrapt_notes::ENABLED.name()).unwrap();
    assert_eq!(spec.owner(), "notes");
    assert_eq!(spec.kind(), SettingKind::Gate);
    assert!(!spec.admin_only());
    assert!(!spec.description().is_empty());
    assert_eq!(
        spec.default_json(),
        &json!({"all": true, "groups": [], "users": [], "percentage": 0})
    );
}
