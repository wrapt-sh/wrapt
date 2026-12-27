#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use wrapt_core::fields::{FieldDef, FieldOptions, FieldType, validate};

fn def(kind: &str, options: Value, required: bool) -> FieldDef {
    FieldDef::parse("value", "Value", kind, options, required).unwrap()
}

fn check(definition: &FieldDef, value: Value) -> Result<(), Vec<wrapt_core::FieldError>> {
    let values = serde_json::Map::from_iter([("value".to_owned(), value)]);
    validate(std::slice::from_ref(definition), &values)
}

fn error(definition: &FieldDef, value: Value, code: &str) {
    let errors = check(definition, value).unwrap_err();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].pointer, "/custom/value");
    assert_eq!(errors[0].code, code);
}

#[test]
fn every_type_accepts_values_and_rejects_wrong_json_types() {
    for (kind, good, bad) in [
        ("text", json!("hello"), json!(2)),
        ("number", json!(1.25), json!("1.25")),
        ("date", json!("2024-02-29"), json!(20240229)),
        ("select", json!("bug"), json!(["bug"])),
        ("multi_select", json!(["bug"]), json!("bug")),
        (
            "user",
            json!("018d77c1-8901-7000-8000-000000000001"),
            json!(7),
        ),
        ("ref", json!("C-12"), json!(["C-12"])),
        (
            "url",
            json!("https://wrapt.example/tasks?q=a#top"),
            json!(false),
        ),
        ("checkbox", json!(false), json!("false")),
    ] {
        let definition = def(kind, json!({"choices": ["bug"]}), false);
        assert!(check(&definition, good).is_ok(), "{kind}");
        error(&definition, bad, "invalid_type");
    }
    assert_eq!(
        def("multi_select", json!({}), false).field_type,
        FieldType::MultiSelect
    );
    assert_eq!(
        serde_json::from_value::<FieldOptions>(json!({})).unwrap(),
        FieldOptions::default()
    );
}

#[test]
fn selects_enforce_choices_and_allow_other() {
    for kind in ["select", "multi_select"] {
        let one = if kind == "select" {
            json!("other")
        } else {
            json!(["bug", "other"])
        };
        error(
            &def(kind, json!({"choices": ["bug"]}), false),
            one.clone(),
            "not_a_choice",
        );
        assert!(
            check(
                &def(
                    kind,
                    json!({"choices": ["bug"], "allow_other": true}),
                    false
                ),
                one
            )
            .is_ok()
        );
    }
    error(
        &def("multi_select", json!({"allow_other": true}), false),
        json!(["bug", 3]),
        "invalid_type",
    );
    assert!(check(&def("multi_select", json!({}), false), json!([])).is_ok());
}

#[test]
fn numbers_allow_decimals_and_enforce_integer_and_inclusive_bounds() {
    let definition = def("number", json!({"min": -100, "max": 1000}), false);
    for number in [-100.0, -0.25, 0.0, 1.25, 1000.0] {
        assert!(check(&definition, json!(number)).is_ok());
    }
    for number in [-100.01, 1000.01] {
        error(&definition, json!(number), "out_of_range");
    }
    let integer = def("number", json!({"integer": true}), false);
    for number in [json!(42), json!(42.0), json!(u64::MAX)] {
        assert!(check(&integer, number).is_ok());
    }
    error(&integer, json!(1.5), "not_an_integer");
}

#[test]
fn numeric_bounds_preserve_large_integers_and_compare_mixed_representations() {
    let max = 9_007_199_254_740_992u64;
    error(
        &def("number", json!({"max": max}), false),
        json!(max + 1),
        "out_of_range",
    );
    let limit = def("number", json!({"min": max + 1, "max": max + 1}), false);
    assert!(check(&limit, json!(max + 1)).is_ok());
    error(&limit, json!(max), "out_of_range");
    let limit = def("number", json!({"min": u64::MAX, "max": u64::MAX}), false);
    assert!(check(&limit, json!(u64::MAX)).is_ok());
    error(&limit, json!(u64::MAX - 1), "out_of_range");
    let limit = def("number", json!({"min": i64::MIN, "max": i64::MIN}), false);
    assert!(check(&limit, json!(i64::MIN)).is_ok());
    error(&limit, json!(i64::MIN + 1), "out_of_range");
    for (options, accepted, rejected) in [
        (json!({"min": -1.5}), json!(-1), json!(-2)),
        (json!({"max": 1.5}), json!(1), json!(2)),
        (json!({"min": -1}), json!(-1.0), json!(-1.5)),
        (json!({"max": 1}), json!(1.0), json!(1.5)),
        (
            json!({"min": -1e100, "max": 1e100}),
            json!(u64::MAX),
            json!(1e200),
        ),
    ] {
        let limit = def("number", options, false);
        assert!(check(&limit, accepted).is_ok());
        error(&limit, rejected, "out_of_range");
    }
}

#[test]
fn text_limits_count_characters_and_lines() {
    let definition = def("text", json!({"max_len": 3}), false);
    assert!(check(&definition, json!("é🦀界")).is_ok());
    error(&definition, json!("é🦀界a"), "too_long");
    let lines = def("text", json!({"max_lines": 2}), false);
    assert!(check(&lines, json!("a\nb")).is_ok());
    assert!(check(&lines, json!("a\r\nb")).is_ok());
    error(&lines, json!("a\nb\nc"), "too_many_lines");
    error(&lines, json!("a\nb\n"), "too_many_lines");
}

#[test]
fn dates_and_users_must_parse() {
    for date in [
        "2023-02-29",
        "2026-13-01",
        "2026-1-01",
        "2026-10-24T00:00:00Z",
        "",
    ] {
        error(&def("date", json!({}), false), json!(date), "invalid_type");
    }
    for user in ["maya@wrapt.example", "not-a-uuid", ""] {
        error(&def("user", json!({}), false), json!(user), "invalid_type");
    }
}

#[test]
fn refs_require_a_plain_key_and_an_allowed_prefix() {
    let definition = def("ref", json!({"prefixes": ["C", "P"]}), false);
    for key in ["C-12", "P-1"] {
        assert!(check(&definition, json!(key)).is_ok());
    }
    for key in [
        "T-12",
        "C-0",
        "C-01",
        "C-1000000000000",
        "C-12/run-1",
        "C-12#top",
        "C-12@1s",
        "https:x",
        "",
    ] {
        error(&definition, json!(key), "invalid_ref");
    }
    assert!(check(&def("ref", json!({}), false), json!("T-12")).is_ok());
}

#[test]
fn urls_require_http_or_https_and_a_well_formed_authority() {
    let definition = def("url", json!({}), false);
    for url in [
        "https://wrapt.example",
        "http://wrapt.example:8080/a",
        "https://[::1]:443/a",
        "HTTP://wrapt.example",
        "https://wrapt.example/a%20b",
    ] {
        assert!(check(&definition, json!(url)).is_ok(), "{url}");
    }
    for url in [
        "",
        "ftp://wrapt.example",
        "javascript:alert(1)",
        "https://",
        "https:///path",
        "https://?q=a",
        "https://wrapt.example:bad",
        "https://wrapt.example:65536",
        "https://[not-ipv6]",
        "https://-bad.example",
        "https://wrapt..example",
        "https://wrapt.example/a b",
        "https://wrapt.example/\n",
        "https://wrapt.example/\\evil",
        "https://wrapt.example/%zz",
    ] {
        error(&definition, json!(url), "invalid_url");
    }
}

#[test]
fn required_and_null_treat_only_absence_as_missing() {
    let required = def("text", json!({}), true);
    let errors = validate(std::slice::from_ref(&required), &serde_json::Map::new()).unwrap_err();
    assert_eq!(errors[0].code, "required");
    error(&required, Value::Null, "required");
    assert!(check(&required, json!("")).is_ok());
    assert!(check(&def("checkbox", json!({}), true), json!(false)).is_ok());
    assert!(check(&def("number", json!({}), true), json!(0)).is_ok());
    assert!(check(&def("text", json!({}), false), Value::Null).is_ok());
}

#[test]
fn visible_if_preserves_hidden_values_without_validation_or_requirement() {
    let switch = FieldDef::parse(
        "kind",
        "Kind",
        "select",
        json!({"choices": ["bug", "feature"]}),
        false,
    )
    .unwrap();
    let conditional = def(
        "text",
        json!({"max_len": 2, "visible_if": {"field": "kind", "in": ["bug"]}}),
        true,
    );
    for values in [
        json!({}),
        json!({"kind": "feature"}),
        json!({"kind": "feature", "value": 123}),
    ] {
        let original = values.clone();
        assert!(
            validate(
                &[switch.clone(), conditional.clone()],
                values.as_object().unwrap()
            )
            .is_ok()
        );
        assert_eq!(values, original);
    }
    let errors = validate(
        &[switch.clone(), conditional.clone()],
        json!({"kind": "bug"}).as_object().unwrap(),
    )
    .unwrap_err();
    assert_eq!(errors[0].code, "required");
    let errors = validate(
        &[switch, conditional],
        json!({"kind": "bug", "value": 123}).as_object().unwrap(),
    )
    .unwrap_err();
    assert_eq!(errors[0].code, "invalid_type");
}

#[test]
fn visible_if_matches_an_array_that_contains_any_listed_value() {
    let agents = FieldDef::parse(
        "agents",
        "Agents",
        "multi_select",
        json!({"choices": ["Codex", "OpenCode"], "allow_other": true}),
        false,
    )
    .unwrap();
    let models = FieldDef::parse(
        "models",
        "Models",
        "multi_select",
        json!({"choices": ["Qwen"], "visible_if": {"field": "agents", "in": ["OpenCode"]}}),
        false,
    )
    .unwrap();
    let defs = [agents, models];
    let run = |values: Value| validate(&defs, values.as_object().unwrap());
    // An array containing a listed value shows the field, so a bad value is reported.
    let errors = run(json!({"agents": ["Codex", "OpenCode"], "models": "Qwen"})).unwrap_err();
    assert_eq!(errors[0].code, "invalid_type");
    assert!(run(json!({"agents": ["Codex", "OpenCode"], "models": ["Qwen"]})).is_ok());
    // An array without a listed value, an empty array and null hide it again.
    for agents in [json!(["Codex"]), json!([]), Value::Null] {
        assert!(run(json!({"agents": agents, "models": "not validated"})).is_ok());
    }
    // A scalar controlling value still matches by equality.
    let kind = def_with_scalar();
    assert!(
        validate(
            &kind,
            json!({"kind": "bug", "value": 1}).as_object().unwrap()
        )
        .is_err()
    );
    assert!(
        validate(
            &kind,
            json!({"kind": "feature", "value": 1}).as_object().unwrap()
        )
        .is_ok()
    );
}

fn def_with_scalar() -> Vec<FieldDef> {
    vec![
        FieldDef::parse(
            "kind",
            "Kind",
            "select",
            json!({"choices": ["bug", "feature"]}),
            false,
        )
        .unwrap(),
        def_named("value"),
    ]
}

fn def_named(key: &str) -> FieldDef {
    FieldDef::parse(
        key,
        "Value",
        "text",
        json!({"visible_if": {"field": "kind", "in": ["bug"]}}),
        false,
    )
    .unwrap()
}

#[test]
fn definitions_refuse_unknown_options_and_types() {
    for options in [
        json!({"max_length": 2}),
        json!({"visible_if": {"field": "kind", "in": [], "typo": true}}),
        json!({"integer": "true"}),
    ] {
        assert!(FieldDef::parse("value", "Value", "text", options, false).is_err());
    }
    assert!(FieldDef::parse("value", "Value", "unknown", json!({}), false).is_err());
}

#[test]
fn unknown_value_keys_are_refused_even_when_null_and_pointers_are_escaped() {
    let errors = validate(
        &[],
        json!({"missing": null, "a~/b": 2}).as_object().unwrap(),
    )
    .unwrap_err();
    assert_eq!(errors.len(), 2);
    assert!(errors.iter().all(|e| e.code == "unknown_field"));
    assert!(errors.iter().any(|e| e.pointer == "/custom/a~0~1b"));
    assert!(errors.iter().any(|e| e.pointer == "/custom/missing"));
}
