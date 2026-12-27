//! HTTP methods in the committed server OpenAPI document (ADR-0004): "No `PUT`", and the
//! idempotency layer only covers `POST` and `PATCH`, so a mutation declared as `PUT` is not
//! protected against a retry. Reads the committed document; no database.
//!
//! Every path is checked: the analytics registry (review A3-4) and the A/B module (its three
//! former `PUT` routes) are `PATCH`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;

#[test]
fn no_operation_uses_put() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/openapi.json");
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut bad = Vec::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        if let Some(op) = item.get("put") {
            bad.push(format!("{path}: {}", op["operationId"]));
        }
    }
    assert!(bad.is_empty(), "ADR-0004 has no PUT: {bad:#?}");
}
