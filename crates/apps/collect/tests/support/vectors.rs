//! Loads `sdks/conformance/vectors/**` and turns each vector's expected messages into concrete
//! wire messages (the matchers `<uuidv7>`, `<iso8601>` and `<any>` replaced by fixture values).

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use serde_json::{Value, json};

pub fn vectors_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../sdks/conformance/vectors")
}

/// `(file name, vector document)` of every vector under `web` or `server`.
pub fn load(kind: &str) -> Vec<(String, Value)> {
    let dir = vectors_dir().join(kind);
    let mut out: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .map(|p| {
            let name = p.file_stem().unwrap().to_string_lossy().into_owned();
            (
                name,
                serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap(),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn fill(key: &str, v: &mut Value, counter: &mut u64) {
    match v {
        Value::String(s) if s == "<uuidv7>" => {
            *counter += 1;
            *s = format!("0190a5c0-0000-7000-8000-{:012x}", *counter);
        }
        Value::String(s) if s == "<iso8601>" => *s = "2026-10-27T10:00:00.000Z".to_owned(),
        Value::String(s) if s == "<any>" => {
            *v = match key {
                "page" => json!({"path": "/pricing", "referrer": "", "search": "",
                                 "title": "Pricing", "url": "https://www.shop.example/pricing"}),
                "screen" => json!({"width": 1440, "height": 900}),
                "locale" => json!("en-US"),
                "consent" => json!({"analytics": "granted", "ad_storage": "denied",
                                    "ad_user_data": "denied", "ad_personalization": "denied"}),
                "previous" | "current" | "properties" => json!({}),
                _ => json!("x"),
            };
        }
        Value::Object(map) => {
            for (k, child) in map.iter_mut() {
                fill(k, child, counter);
            }
        }
        Value::Array(items) => {
            for child in items {
                fill(key, child, counter);
            }
        }
        _ => {}
    }
}

/// The expected messages of a vector with matchers replaced.
pub fn messages(vector: &Value) -> Vec<Value> {
    let mut counter = 0;
    let mut expect = vector["expect"]["messages"].clone();
    fill("", &mut expect, &mut counter);
    expect.as_array().cloned().unwrap_or_default()
}
