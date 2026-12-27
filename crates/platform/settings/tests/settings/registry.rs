//! Typed setting specs, registration checks and audit-safe keys (KR11 D3–D4).

#![allow(clippy::expect_used)]

use serde_json::json;
use uuid::Uuid;
use wrapt_core::FieldError;
use wrapt_settings::{
    Gate, SettingKey, SettingKind, SettingSpec, SettingsRegistry, validate_key_name,
};

const ENABLED: SettingKey<Gate> = SettingKey::new("tasks.enabled", Gate::on);
const LIMIT: SettingKey<u32> = SettingKey::new("tasks.limit", || 10);

fn positive(value: &u32) -> Result<(), Vec<FieldError>> {
    if *value > 0 {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "positive",
            "Must be positive",
        )])
    }
}

#[test]
fn key_grammar_accepts_valid_names_including_one_hundred_characters() {
    for name in [
        "a.b",
        "tasks.enabled",
        "meetings.capture.enabled",
        "a_1.b2_c",
        "system.maintenance",
    ] {
        assert_eq!(validate_key_name(name), Ok(()), "{name}");
    }
    let name = format!("a.{}", "b".repeat(98));
    assert_eq!(name.len(), 100);
    assert_eq!(validate_key_name(&name), Ok(()));
}

#[test]
fn key_grammar_refuses_bad_segments_and_excess_length() {
    let too_long = format!("a.{}", "b".repeat(99));
    for name in [
        "", "Bad.key", "nodot", "a..b", "1a.b", ".a", "a.", "a.1b", "a.b-c", "a.b\n", "a.é",
        &too_long,
    ] {
        assert!(validate_key_name(name).is_err(), "{name:?}");
    }
}

#[test]
fn key_name_must_pass_the_audit_content_gate() {
    let error = validate_key_name("tasks.rollout20261024").expect_err("phone-like digit run");
    assert!(error.contains("audit"), "{error}");
}

#[test]
fn specs_preserve_typed_defaults_metadata_and_json_schema() {
    assert_eq!(ENABLED.name(), "tasks.enabled");
    assert_eq!(ENABLED.default_value(), Gate::on());
    let spec = ENABLED
        .spec()
        .description("Enable the tasks module")
        .admin_only(false)
        .build();
    assert_eq!(spec.key(), "tasks.enabled");
    assert_eq!(spec.owner(), "tasks");
    assert_eq!(spec.description(), "Enable the tasks module");
    assert_eq!(spec.kind(), SettingKind::Gate);
    assert!(!spec.admin_only());
    assert_eq!(
        spec.default_json(),
        &json!({"all": true, "groups": [], "users": [], "percentage": 0})
    );
    assert_eq!(spec.schema()["type"], "object");
    assert_eq!(spec.schema()["additionalProperties"], false);
    assert!(spec.schema()["properties"]["percentage"].is_object());
    for field in ["users", "groups"] {
        assert_eq!(
            spec.schema()["properties"][field]["items"]["type"],
            "string"
        );
        assert_eq!(
            spec.schema()["properties"][field]["items"]["format"],
            "uuid"
        );
    }
    let value_spec = LIMIT.spec().build();
    assert!(value_spec.admin_only());
    assert_eq!(value_spec.description(), "");
    assert_eq!(value_spec.kind(), SettingKind::Value);
    assert_eq!(value_spec.default_json(), &json!(10));
    assert_eq!(
        serde_json::to_value(SettingKind::Value).expect("value kind"),
        json!("value")
    );
    assert_eq!(
        serde_json::to_value(SettingKind::Gate).expect("gate kind"),
        json!("gate")
    );
}

#[test]
fn decode_refuses_unknown_gate_members_and_wrong_types() {
    let spec = ENABLED.spec().build();
    for value in [
        json!({"unknown": true}),
        json!({"percentage": "50"}),
        json!(true),
        json!(null),
    ] {
        let errors = spec.decode(&value).err().expect("invalid gate");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].pointer, "/value");
        assert_eq!(errors[0].code, "invalid");
        assert!(!errors[0].message.is_empty());
    }
    assert!(LIMIT.spec().build().decode(&json!(-1)).is_err());
}

#[test]
fn decode_normalizes_before_builtin_checks_and_custom_validation() {
    fn normalized(gate: &Gate) -> Result<(), Vec<FieldError>> {
        assert!(gate.users.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(gate.groups.windows(2).all(|pair| pair[0] < pair[1]));
        Ok(())
    }
    let spec = ENABLED.spec().validate(normalized).build();
    let one = Uuid::from_u128(1);
    let two = Uuid::from_u128(2);
    let decoded = spec
        .decode(&json!({"users": [two, one, two], "groups": [two, one, one]}))
        .expect("normalized gate");
    let expected = Gate {
        users: vec![one, two],
        groups: vec![one, two],
        ..Gate::off()
    };
    assert_eq!(decoded.downcast::<Gate>(), Some(&expected));
    assert_eq!(decoded.downcast::<bool>(), None);
    assert_eq!(
        decoded.json(),
        &serde_json::to_value(expected).expect("normalized JSON")
    );
    // Limits apply after deduplication, so duplicate entries do not exhaust the limit.
    let decoded = spec
        .decode(&json!({"users": vec![one; 1_001]}))
        .expect("deduplicated within limit");
    assert_eq!(decoded.downcast::<Gate>().expect("typed gate").users, [one]);
}

#[test]
fn builtin_checks_precede_the_custom_validator() {
    fn reject(_: &Gate) -> Result<(), Vec<FieldError>> {
        Err(vec![FieldError::new(
            "/custom",
            "rejected",
            "Custom validator",
        )])
    }
    let spec = ENABLED.spec().validate(reject).build();
    let errors = spec
        .decode(&json!({"percentage": 101}))
        .err()
        .expect("builtin validation");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].pointer, "/value/percentage");
    let errors = spec.decode(&json!({})).err().expect("custom validation");
    assert_eq!(
        errors,
        [FieldError::new(
            "/value/custom",
            "rejected",
            "Custom validator"
        )]
    );
}

#[test]
fn validator_errors_are_scoped_under_value_without_double_prefixing() {
    fn reject(_: &u32) -> Result<(), Vec<FieldError>> {
        Err(["", "/member", "/value/already", "/valueish", "bare"]
            .into_iter()
            .map(|pointer| FieldError::new(pointer, "rejected", "Invalid value"))
            .collect())
    }
    let errors = LIMIT
        .spec()
        .validate(reject)
        .build()
        .decode(&json!(1))
        .err()
        .expect("validator errors");
    let pointers: Vec<_> = errors.iter().map(|error| error.pointer.as_str()).collect();
    assert_eq!(
        pointers,
        [
            "/value",
            "/value/member",
            "/value/already",
            "/value/valueish",
            "/value/bare"
        ]
    );
    assert!(
        errors
            .iter()
            .all(|error| error.code == "rejected" && error.message == "Invalid value")
    );
}

#[test]
fn registry_reports_all_registration_problems_together() {
    let registrations = vec![
        ("tasks".into(), ENABLED.spec().build()),
        ("other".into(), ENABLED.spec().build()),
        (
            "widgets".into(),
            SettingKey::new("notes.mismatch", || false).spec().build(),
        ),
        (
            "tasks".into(),
            SettingKey::new("system.reserved", || false).spec().build(),
        ),
        (
            "platform".into(),
            SettingKey::new("tasks.platform", || false).spec().build(),
        ),
        (
            "tasks".into(),
            SettingKey::new("tasks.rollout20261024", || false)
                .spec()
                .build(),
        ),
        (
            "tasks".into(),
            SettingKey::new("tasks.zero", || 0u32)
                .spec()
                .validate(positive)
                .build(),
        ),
    ];
    let errors = SettingsRegistry::build(registrations)
        .err()
        .expect("all registration errors");
    let has = |parts: &[&str]| {
        errors
            .iter()
            .any(|error| parts.iter().all(|part| error.contains(part)))
    };
    assert!(
        has(&["tasks.enabled", "duplicate", "tasks", "other"]),
        "{errors:?}"
    );
    assert!(
        has(&["notes.mismatch", "owner", "widgets", "notes"]),
        "{errors:?}"
    );
    assert!(has(&["system.reserved", "system", "tasks"]), "{errors:?}");
    assert!(has(&["tasks.platform", "platform", "system"]), "{errors:?}");
    assert!(
        has(&["tasks.rollout20261024", "tasks", "audit"]),
        "{errors:?}"
    );
    assert!(
        has(&["tasks.zero", "tasks", "default", "positive"]),
        "{errors:?}"
    );
    assert!(errors.len() >= 6, "{errors:?}");
}

#[test]
fn registry_checks_key_grammar_and_defaults_through_serde() {
    // Serializing this default succeeds, but the derived decoder refuses its unknown member.
    #[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct BadDefault {
        #[serde(skip_deserializing)]
        unknown: bool,
    }
    impl wrapt_settings::SettingValue for BadDefault {}

    let errors = SettingsRegistry::build(vec![
        (
            "tasks".into(),
            SettingKey::new("Bad.key", || false).spec().build(),
        ),
        (
            "tasks".into(),
            SettingKey::new("tasks.bad_default", || BadDefault { unknown: true })
                .spec()
                .build(),
        ),
    ])
    .err()
    .expect("grammar and serde default errors");
    assert!(
        errors
            .iter()
            .any(|error| error.contains("Bad.key") && error.contains("tasks"))
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("tasks.bad_default") && error.contains("default"))
    );
}

#[test]
fn valid_registry_iterates_sorted_and_supports_lookup() {
    let registry = SettingsRegistry::build(vec![
        (
            "tasks".into(),
            SettingKey::new("tasks.zebra", || "fictional".to_owned())
                .spec()
                .build(),
        ),
        (
            "platform".into(),
            SettingKey::new("system.maintenance", || false)
                .spec()
                .build(),
        ),
        ("tasks".into(), ENABLED.spec().build()),
    ])
    .expect("valid registry");
    assert_eq!(registry.len(), 3);
    assert!(!registry.is_empty());
    let keys: Vec<_> = registry.iter().map(SettingSpec::key).collect();
    assert_eq!(keys, ["system.maintenance", "tasks.enabled", "tasks.zebra"]);
    assert_eq!(
        registry.get("tasks.enabled").expect("known key").kind(),
        SettingKind::Gate
    );
    assert!(registry.get("tasks.unknown").is_none());
    let empty = SettingsRegistry::build(vec![]).expect("empty registry");
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.iter().count(), 0);
}

#[test]
fn optional_values_accept_null_and_validate_some() {
    let spec = SettingKey::new("tasks.optional", || None::<u32>)
        .spec()
        .validate(|value| value.as_ref().map_or(Ok(()), positive))
        .build();
    assert_eq!(
        spec.decode(&json!(null))
            .expect("null")
            .downcast::<Option<u32>>(),
        Some(&None)
    );
    assert_eq!(
        spec.decode(&json!(7))
            .expect("some")
            .downcast::<Option<u32>>(),
        Some(&Some(7))
    );
    assert!(spec.decode(&json!(0)).is_err());
}

#[test]
fn builtin_check_errors_are_also_scoped_under_value() {
    #[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
    struct Checked(u32);
    impl wrapt_settings::SettingValue for Checked {
        fn check(&self) -> Result<(), Vec<FieldError>> {
            Err(vec![FieldError::new("/count", "invalid", "Invalid count")])
        }
    }
    let spec = SettingKey::new("tasks.checked", || Checked(0))
        .spec()
        .build();
    let errors = spec.decode(&json!(1)).err().expect("built-in check");
    assert_eq!(
        errors,
        [FieldError::new("/value/count", "invalid", "Invalid count")]
    );
}

#[test]
fn decode_and_registration_report_serialization_errors() {
    #[derive(Clone, PartialEq, serde::Deserialize, schemars::JsonSchema)]
    struct Unserializable;
    impl serde::Serialize for Unserializable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom(
                "Cannot serialize this fictional value",
            ))
        }
    }
    impl wrapt_settings::SettingValue for Unserializable {}
    let spec = SettingKey::new("tasks.unserializable", || Unserializable)
        .spec()
        .build();
    let errors = spec
        .decode(&json!(null))
        .err()
        .expect("serialization error");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].pointer, "/value");
    assert_eq!(errors[0].code, "invalid");
    let errors = SettingsRegistry::build(vec![("tasks".into(), spec)])
        .err()
        .expect("bad default");
    assert!(
        errors
            .iter()
            .any(|error| error.contains("tasks.unserializable") && error.contains("default"))
    );
}
