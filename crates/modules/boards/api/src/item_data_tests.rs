//! Per-kind `d` validation shared by every writer (plan BD7a, G3).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Map, Value, json};

use crate::{
    AGENT_TYPES, AgentBatch, BoardsError, ITEM_TYPES, MAX_ITEM_DATA_CHARS, check_item_data,
    is_http_url,
};

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn problems(t: &str, s: Value, d: Value) -> Vec<String> {
    check_item_data(t, &obj(s), &obj(d), "/items/0", true)
        .into_iter()
        .map(|f| f.pointer)
        .collect()
}

fn ok(t: &str, s: Value, d: Value) {
    let p = problems(t, s, d);
    assert!(p.is_empty(), "unexpected problems: {p:?}");
}

fn bad(t: &str, s: Value, d: Value, pointer: &str) {
    let p = problems(t, s, d);
    assert!(
        p.iter().any(|x| x == pointer),
        "expected {pointer} in {p:?}"
    );
}

fn flat(points: usize) -> Vec<f64> {
    (0..points * 2)
        .map(|n| f64::from(u32::try_from(n % 900).unwrap()) + 0.5)
        .collect()
}

#[test]
fn stroke_valid_and_invalid() {
    ok(
        "stroke",
        json!({"color": "ink", "width": 3}),
        json!({"pts": [0, 0, 10, 10.5, 20, 5], "bw": 20, "bh": 10}),
    );
    bad(
        "stroke",
        json!({}),
        json!({"pts": [0, 0, 10], "bw": 20, "bh": 10}),
        "/items/0/d/pts",
    );
    bad(
        "stroke",
        json!({}),
        json!({"pts": [0, "x"], "bw": 20, "bh": 10}),
        "/items/0/d/pts",
    );
    bad(
        "stroke",
        json!({}),
        json!({"bw": 20, "bh": 10}),
        "/items/0/d/pts",
    );
    bad(
        "stroke",
        json!({}),
        json!({"pts": flat(1001), "bw": 20, "bh": 10}),
        "/items/0/d/pts",
    );
    ok(
        "stroke",
        json!({}),
        json!({"pts": flat(1000), "bw": 20, "bh": 10}),
    );
    bad(
        "stroke",
        json!({}),
        json!({"pts": [0, 0, 1, 1], "bw": 0, "bh": 10}),
        "/items/0/d/bw",
    );
    bad(
        "stroke",
        json!({}),
        json!({"pts": [0, 0, 1, 1], "bw": 5, "bh": -1}),
        "/items/0/d/bh",
    );
    bad(
        "stroke",
        json!({"width": 25}),
        json!({"pts": [0, 0, 1, 1], "bw": 5, "bh": 5}),
        "/items/0/s/width",
    );
}

#[test]
fn table_valid_and_invalid() {
    ok(
        "table",
        json!({"header": true}),
        json!({"cells": [["a", "b"], ["c", "d"]], "widths": [100, 120]}),
    );
    ok("table", json!({}), json!({"cells": [["a"]]}));
    bad("table", json!({}), json!({}), "/items/0/d/cells");
    bad("table", json!({}), json!({"cells": []}), "/items/0/d/cells");
    bad(
        "table",
        json!({}),
        json!({"cells": [[]]}),
        "/items/0/d/cells/0",
    );
    bad(
        "table",
        json!({}),
        json!({"cells": [["a", "b"], ["c"]]}),
        "/items/0/d/cells/1",
    );
    bad(
        "table",
        json!({}),
        json!({"cells": [["a", 1]]}),
        "/items/0/d/cells/0/1",
    );
    let wide: Vec<Vec<String>> = vec![vec![String::new(); 21]];
    bad(
        "table",
        json!({}),
        json!({"cells": wide}),
        "/items/0/d/cells/0",
    );
    let tall: Vec<Vec<String>> = vec![vec![String::new()]; 21];
    bad(
        "table",
        json!({}),
        json!({"cells": tall}),
        "/items/0/d/cells",
    );
    let big = "x".repeat(501);
    bad(
        "table",
        json!({}),
        json!({"cells": [[big]]}),
        "/items/0/d/cells/0/0",
    );
    // 20 x 20 cells of 21 characters is 8,400 characters: over the table total.
    let cell = "y".repeat(21);
    let all: Vec<Vec<String>> = vec![vec![cell; 20]; 20];
    bad(
        "table",
        json!({}),
        json!({"cells": all}),
        "/items/0/d/cells",
    );
    bad(
        "table",
        json!({}),
        json!({"cells": [["a"]], "widths": ["x"]}),
        "/items/0/d/widths",
    );
}

#[test]
fn embed_urls() {
    ok(
        "embed",
        json!({}),
        json!({"url": "https://docs.example/a?b=1#c", "title": "T", "description": "D", "site": "S"}),
    );
    ok("embed", json!({}), json!({"url": "http://docs.example"}));
    for url in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,hi",
        "ftp://docs.example",
        "https://",
        "https://user:pw@docs.example/",
        "https://docs.example/a b",
        "//docs.example",
        "docs.example",
    ] {
        bad("embed", json!({}), json!({"url": url}), "/items/0/d/url");
    }
    let long = format!("https://docs.example/{}", "a".repeat(2000));
    bad("embed", json!({}), json!({"url": long}), "/items/0/d/url");
    bad("embed", json!({}), json!({}), "/items/0/d/url");
    bad(
        "embed",
        json!({}),
        json!({"url": "https://docs.example", "title": "t".repeat(201)}),
        "/items/0/d/title",
    );
    bad(
        "embed",
        json!({}),
        json!({"url": "https://docs.example", "description": "t".repeat(501)}),
        "/items/0/d/description",
    );
    bad(
        "embed",
        json!({}),
        json!({"url": "https://docs.example", "site": "t".repeat(101)}),
        "/items/0/d/site",
    );
}

#[test]
fn http_url_helper() {
    assert!(is_http_url("https://docs.example/x"));
    assert!(is_http_url("HTTP://docs.example"));
    assert!(!is_http_url("javascript:alert(1)"));
    assert!(!is_http_url("https://docs.example/\n"));
}

#[test]
fn file_data() {
    ok(
        "file",
        json!({}),
        json!({"file": "0193c5a0-0000-7000-8000-000000000001", "name": "plan.pdf", "size": 1234, "mime": "application/pdf"}),
    );
    bad("file", json!({}), json!({"name": "a"}), "/items/0/d/file");
    bad("file", json!({}), json!({"file": 7}), "/items/0/d/file");
    bad(
        "file",
        json!({}),
        json!({"file": "f1", "size": -1}),
        "/items/0/d/size",
    );
    bad(
        "file",
        json!({}),
        json!({"file": "f1", "name": "n".repeat(256)}),
        "/items/0/d/name",
    );
    bad(
        "file",
        json!({}),
        json!({"file": "f1", "mime": "m".repeat(101)}),
        "/items/0/d/mime",
    );
}

#[test]
fn tags_on_any_kind() {
    ok("sticky", json!({}), json!({"tags": ["a", "b"]}));
    bad("sticky", json!({}), json!({"tags": "a"}), "/items/0/d/tags");
    bad(
        "sticky",
        json!({}),
        json!({"tags": (0..11).map(|n| format!("t{n}")).collect::<Vec<_>>()}),
        "/items/0/d/tags",
    );
    bad(
        "sticky",
        json!({}),
        json!({"tags": ["x".repeat(25)]}),
        "/items/0/d/tags/0",
    );
    bad(
        "sticky",
        json!({}),
        json!({"tags": [1]}),
        "/items/0/d/tags/0",
    );
    ok(
        "sticky",
        json!({}),
        json!({"tags": vec!["y".repeat(24); 10]}),
    );
}

#[test]
fn shape_kind_names() {
    ok("shape", json!({"shape": "hexagon"}), json!({}));
    ok("shape", json!({"shape": "pill"}), json!({}));
    bad(
        "shape",
        json!({"shape": "blob"}),
        json!({}),
        "/items/0/s/shape",
    );
}

#[test]
fn an_item_over_16000_serialized_characters_is_refused() {
    let big = "z".repeat(MAX_ITEM_DATA_CHARS);
    bad("card", json!({}), json!({"title": big}), "/items/0/d");
    ok("card", json!({}), json!({"title": "z".repeat(1000)}));
}

#[test]
fn partial_validation_does_not_demand_required_keys() {
    let p = check_item_data(
        "embed",
        &obj(json!({})),
        &obj(json!({"title": "x"})),
        "/patches/0",
        false,
    );
    assert!(p.is_empty(), "{p:?}");
    let p = check_item_data(
        "embed",
        &obj(json!({})),
        &obj(json!({"url": "javascript:x"})),
        "/patches/0",
        false,
    );
    assert_eq!(p.len(), 1);
}

#[test]
fn agents_create_the_v1_kinds() {
    for t in ["stroke", "table", "embed", "file", "shape"] {
        assert!(AGENT_TYPES.contains(&t), "{t}");
    }
    assert!(!AGENT_TYPES.contains(&"image"));
    for t in AGENT_TYPES {
        assert!(ITEM_TYPES.contains(t));
    }
}

fn batch(v: Value) -> AgentBatch {
    serde_json::from_value(v).unwrap()
}

#[test]
fn batch_validation_checks_d_and_tags_on_create() {
    let good = batch(json!({"items": [
        {"t": "stroke", "d": {"pts": [0, 0, 5, 5], "bw": 5, "bh": 5}},
        {"t": "table", "d": {"cells": [["a", "b"]]}},
        {"t": "embed", "d": {"url": "https://docs.example"}},
        {"t": "file", "d": {"file": "f-1", "name": "a.pdf"}},
        {"t": "shape", "s": {"shape": "star"}},
        {"t": "sticky", "tags": ["x", "y"]}
    ]}));
    good.validate().unwrap();
    let evil = batch(json!({"items": [
        {"t": "embed", "d": {"url": "javascript:alert(1)"}},
        {"t": "sticky", "tags": ["x".repeat(30)]}
    ]}));
    match evil.validate().unwrap_err() {
        BoardsError::Invalid(errors) => {
            let at: Vec<&str> = errors.iter().map(|e| e.pointer.as_str()).collect();
            assert!(at.contains(&"/items/0/d/url"), "{at:?}");
            assert!(at.contains(&"/items/1/tags/0"), "{at:?}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn caps_count_unicode_scalar_values_not_bytes_or_utf16_units() {
    // Each emoji is one scalar value (4 UTF-8 bytes, 2 UTF-16 units); the TypeScript engine counts
    // code points the same way.
    let emoji = |n: usize| Value::String("😀".repeat(n));
    ok("table", json!({}), json!({"cells": [[emoji(300)]]}));
    ok("table", json!({}), json!({"cells": [[emoji(500)]]}));
    bad(
        "table",
        json!({}),
        json!({"cells": [[emoji(501)]]}),
        "/items/0/d/cells/0/0",
    );
    ok("sticky", json!({}), json!({"tags": [emoji(24)]}));
    bad(
        "sticky",
        json!({}),
        json!({"tags": [emoji(25)]}),
        "/items/0/d/tags/0",
    );
}
