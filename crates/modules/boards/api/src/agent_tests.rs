//! Agent contract: the item hash, batch validation and error mapping (ADR-0103).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use wrapt_core::{ErrorCode, HasErrorCode};

use crate::{
    AgentBatch, AgentUpdate, BoardItem, BoardsError, ExpectConflict, ItemPatch, item_hash,
};

fn batch(v: Value) -> AgentBatch {
    serde_json::from_value(v).unwrap()
}

fn update(v: Value) -> AgentUpdate {
    serde_json::from_value(v).unwrap()
}

fn invalid_pointers(e: BoardsError) -> Vec<String> {
    match e {
        BoardsError::Invalid(errors) => errors.into_iter().map(|f| f.pointer).collect(),
        other => panic!("not invalid: {other:?}"),
    }
}

fn sticky(id: &str) -> BoardItem {
    serde_json::from_value(
        json!({"id": id, "t": "sticky", "x": 1, "y": 2, "w": 3, "h": 4,
        "text": "hi", "s": {"fill": "yellow"}}),
    )
    .unwrap()
}

// ------------------------------------------------------------------ hash

#[test]
fn hash_is_twelve_hex_chars_and_ignores_up() {
    let mut a = sticky("aaaaaaaaaaaa");
    let h = item_hash(&a);
    assert_eq!(h.len(), 12);
    assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
    a.up = Some(99);
    assert_eq!(item_hash(&a), h);
    a.text = Some("other".into());
    assert_ne!(item_hash(&a), h);
}

#[test]
fn hash_is_stable_across_key_order() {
    let a: BoardItem = serde_json::from_str(
        r#"{"id":"aaaaaaaaaaaa","t":"sticky","s":{"fill":"red","fs":14},"zzz":{"b":1,"a":2}}"#,
    )
    .unwrap();
    let b: BoardItem = serde_json::from_str(
        r#"{"zzz":{"a":2,"b":1},"t":"sticky","s":{"fs":14,"fill":"red"},"id":"aaaaaaaaaaaa"}"#,
    )
    .unwrap();
    assert_eq!(item_hash(&a), item_hash(&b));
}

// ------------------------------------------------------------------ add batches

fn ok_batch() -> Value {
    json!({"items": [
        {"id": "tmp:f", "t": "frame", "text": "Plan"},
        {"id": "tmp:a", "t": "sticky", "text": "A", "p": "tmp:f", "s": {"fill": "light_yellow"}},
        {"id": "tmp:b", "t": "sticky", "text": "B"},
        {"t": "connector", "c": {"a": {"i": "tmp:a"}, "b": {"i": "tmp:b"}}}
    ]})
}

#[test]
fn a_good_batch_validates() {
    batch(ok_batch()).validate().unwrap();
}

#[test]
fn twenty_one_items_are_refused_and_twenty_pass() {
    let items = |n: usize| -> Value {
        json!({"items": (0..n).map(|i| json!({"t": "sticky", "text": format!("n{i}")})).collect::<Vec<_>>()})
    };
    batch(items(20)).validate().unwrap();
    assert_eq!(
        invalid_pointers(batch(items(21)).validate().unwrap_err()),
        ["/items"]
    );
    assert!(batch(json!({"items": []})).validate().is_err());
}

#[test]
fn a_batch_over_48_kb_is_refused() {
    let text = "x".repeat(5_000);
    let items: Vec<Value> = (0..10)
        .map(|_| json!({"t": "text", "text": text}))
        .collect();
    let err = batch(json!({ "items": items })).validate().unwrap_err();
    assert_eq!(invalid_pointers(err), ["/items"]);
}

#[test]
fn bad_temp_id_graph_is_refused() {
    // duplicate tmp id
    let e = batch(json!({"items": [{"id":"tmp:a","t":"sticky"},{"id":"tmp:a","t":"sticky"}]}))
        .validate()
        .unwrap_err();
    assert_eq!(invalid_pointers(e), ["/items/1/id"]);
    // not a temporary id (a real-looking id)
    let e = batch(json!({"items": [{"id":"aaaaaaaaaaaa","t":"sticky"}]}))
        .validate()
        .unwrap_err();
    assert_eq!(invalid_pointers(e), ["/items/0/id"]);
    // connector end names a tmp id that is not in the batch
    let e = batch(json!({"items": [{"id":"tmp:a","t":"sticky"},
        {"t":"connector","c":{"a":{"i":"tmp:a"},"b":{"i":"tmp:zz"}}}]}))
    .validate()
    .unwrap_err();
    assert_eq!(invalid_pointers(e), ["/items/1/c/b/i"]);
    // parent tmp id that is not a frame
    let e = batch(json!({"items": [{"id":"tmp:a","t":"sticky"},{"t":"sticky","p":"tmp:a"}]}))
        .validate()
        .unwrap_err();
    assert_eq!(invalid_pointers(e), ["/items/1/p"]);
    // a connector without ends, a frame inside a frame
    assert!(
        batch(json!({"items":[{"t":"connector"}]}))
            .validate()
            .is_err()
    );
    let e = batch(json!({"items": [{"id":"tmp:f","t":"frame"},{"t":"frame","p":"tmp:f"}]}))
        .validate()
        .unwrap_err();
    assert_eq!(invalid_pointers(e), ["/items/1/p"]);
}

#[test]
fn unknown_palette_and_types_are_refused() {
    let e = batch(json!({"items":[{"t":"sticky","s":{"fill":"chartreuse"}}]}))
        .validate()
        .unwrap_err();
    assert_eq!(invalid_pointers(e), ["/items/0/s/fill"]);
    batch(json!({"items":[{"t":"shape","s":{"fill":"accent","stroke":"#aabbcc","color":"none"}}]}))
        .validate()
        .unwrap();
    let e = batch(json!({"items":[{"t":"image"}]}))
        .validate()
        .unwrap_err();
    assert_eq!(invalid_pointers(e), ["/items/0/t"]);
}

#[test]
fn half_a_position_and_bad_layout_are_refused() {
    assert!(
        batch(json!({"items":[{"t":"sticky","x":10}]}))
            .validate()
            .is_err()
    );
    assert!(
        batch(json!({"items":[{"t":"sticky"}],"layout":{"grid":{"cols":0}}}))
            .validate()
            .is_err()
    );
    assert!(
        batch(json!({"items":[{"t":"sticky"}],"layout":{"near":"tmp:a"}}))
            .validate()
            .is_err()
    );
    batch(json!({"items":[{"t":"sticky"}],"layout":{"near":"aaaaaaaaaaaa","grid":{"cols":3,"gap":8}}}))
        .validate()
        .unwrap();
}

#[test]
fn unknown_fields_are_refused_on_input() {
    assert!(
        serde_json::from_value::<AgentBatch>(json!({"items":[{"t":"sticky","bogus":1}]})).is_err()
    );
}

// ------------------------------------------------------------------ update batches

#[test]
fn update_without_expect_is_428() {
    let u = update(json!({"patches":[{"id":"aaaaaaaaaaaa","x":5}]}));
    assert_eq!(u.validate().unwrap_err(), BoardsError::PreconditionRequired);
    update(json!({"patches":[{"id":"aaaaaaaaaaaa","x":5,"expect":"0123456789ab"}]}))
        .validate()
        .unwrap();
}

#[test]
fn update_validation_rules() {
    let p = |v: Value| update(json!({"patches": [v]})).validate();
    // bad expect, bad id, empty patch, bad palette, bad parent id
    assert!(p(json!({"id":"aaaaaaaaaaaa","x":1,"expect":"nothex"})).is_err());
    assert!(p(json!({"id":"short","x":1,"expect":"0123456789ab"})).is_err());
    assert!(p(json!({"id":"aaaaaaaaaaaa","expect":"0123456789ab"})).is_err());
    assert!(p(json!({"id":"aaaaaaaaaaaa","s":{"fill":"mauve"},"expect":"0123456789ab"})).is_err());
    assert!(p(json!({"id":"aaaaaaaaaaaa","p":"tmp:a","expect":"0123456789ab"})).is_err());
    assert!(p(json!({"id":"aaaaaaaaaaaa","w":-1,"expect":"0123456789ab"})).is_err());
    // detach from a frame is `p: null`; z-order front/back; tags
    let u = update(
        json!({"patches":[{"id":"aaaaaaaaaaaa","p":null,"z":"front","tags":["a"],"expect":"0123456789ab"}]}),
    );
    u.validate().unwrap();
    assert_eq!(u.patches[0].p, Some(None));
    let none: ItemPatch = serde_json::from_value(json!({"id":"aaaaaaaaaaaa","x":1})).unwrap();
    assert_eq!(none.p, None);
    // 21 patches, duplicate ids
    let many: Vec<Value> = (0..21)
        .map(|i| json!({"id": format!("{i:012}"), "x": 1, "expect": "0123456789ab"}))
        .collect();
    assert!(update(json!({"patches": many})).validate().is_err());
    let dup = json!([{"id":"aaaaaaaaaaaa","x":1,"expect":"0123456789ab"},
        {"id":"aaaaaaaaaaaa","y":1,"expect":"0123456789ab"}]);
    assert!(update(json!({"patches": dup})).validate().is_err());
}

// ------------------------------------------------------------------ errors

#[test]
fn rate_limited_maps_to_429_and_edit_conflict_to_409() {
    let e = BoardsError::RateLimited {
        retry_after_secs: 12,
    };
    assert_eq!(e.error_code(), ErrorCode::RateLimited);
    assert_eq!(e.error_code().status(), 429);
    let c = BoardsError::EditConflict(vec![ExpectConflict {
        id: "aaaaaaaaaaaa".into(),
        expected: "0123456789ab".into(),
        hash: None,
        current: None,
    }]);
    assert_eq!(c.error_code(), ErrorCode::Conflict);
}
