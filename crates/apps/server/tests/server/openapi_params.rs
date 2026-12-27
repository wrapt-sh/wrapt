//! Parameter locations in the committed server OpenAPI document (ADR-0004): a parameter is
//! `in: path` only when its URL template has `{name}`; query DTOs must say `parameter_in = Query`.
//! Reads the committed document (`cargo xtask openapi --check` ties it to the code); no database.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;

fn doc() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/openapi.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn param<'a>(doc: &'a Value, path: &str, method: &str, name: &str) -> &'a Value {
    doc["paths"][path][method]["parameters"]
        .as_array()
        .unwrap_or_else(|| panic!("{method} {path} has no parameters"))
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("{method} {path} has no parameter {name}"))
}

#[test]
fn every_path_parameter_is_in_its_url_template() {
    let doc = doc();
    let mut bad = Vec::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            let Some(params) = op["parameters"].as_array() else {
                continue;
            };
            for p in params.iter().filter(|p| p["in"] == "path") {
                let name = p["name"].as_str().unwrap();
                if !path.contains(&format!("{{{name}}}")) {
                    bad.push(format!("{method} {path}: {name}"));
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "path parameters missing from their URL: {bad:#?}"
    );
}

#[test]
fn merge_preview_into_is_a_required_query_parameter() {
    let doc = doc();
    for path in [
        "/api/v1/companies/{key}/merge-preview",
        "/api/v1/people/{key}/merge-preview",
    ] {
        let into = param(&doc, path, "get", "into");
        assert_eq!(into["in"], "query", "{path}");
        assert_eq!(into["required"], true, "{path}");
        assert_eq!(param(&doc, path, "get", "key")["in"], "path", "{path}");
    }
}

#[test]
fn optional_query_parameters_stay_optional() {
    let doc = doc();
    let timeline = "/api/v1/companies/{key}/timeline";
    for name in ["kinds", "cursor", "limit"] {
        let p = param(&doc, timeline, "get", name);
        assert_eq!(p["in"], "query", "{name}");
        assert_ne!(p["required"], true, "{name} must be optional");
    }
    let resolve = "/api/v1/crm/resolve";
    for name in ["domain", "email"] {
        let p = param(&doc, resolve, "get", name);
        assert_eq!(p["in"], "query", "{name}");
        assert_ne!(p["required"], true, "{name} must be optional");
    }
}
