//! The portable board JSON, the flat <-> atomic converter and the item-id grammar.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;
use serde_json::{Map, Value, json};

use crate::{
    BoardItem, BoardJson, Connector, Endpoint, FORMAT, Geometry, ItemError, Reuse, ReuseHooks,
    Stamp, VERSION, is_item_id, is_temp_id, item_id_from_bytes,
};

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        other => panic!("not an object: {other}"),
    }
}

fn sticky(id: &str, x: f64, y: f64) -> BoardItem {
    BoardItem {
        id: id.to_owned(),
        t: "sticky".to_owned(),
        x,
        y,
        w: 120.0,
        h: 120.0,
        ..BoardItem::default()
    }
}

// ---------------------------------------------------------------- id grammar

#[test]
fn item_ids_are_twelve_url_safe_characters() {
    assert!(is_item_id("k3f9Xa2LmQ7p"));
    assert!(is_item_id("A-_0aZ9z-_Ab"));
    for bad in [
        "",
        "short",
        "k3f9Xa2LmQ7pX",
        "k3f9Xa2LmQ7 ",
        "k3f9Xa2LmQ7#",
        "k3f9Xa2LmQ7é",
        "tmp:a",
        "B-12#k3f9Xa2",
    ] {
        assert!(!is_item_id(bad), "{bad:?}");
    }
}

#[test]
fn temporary_ids_are_tmp_prefixed_and_never_item_ids() {
    assert!(is_temp_id("tmp:a"));
    assert!(is_temp_id("tmp:row-1_b"));
    for bad in [
        "tmp:",
        "tmp",
        "a",
        "tmp:a b",
        "tmp:é",
        "TMP:a",
        "k3f9Xa2LmQ7p",
    ] {
        assert!(!is_temp_id(bad), "{bad:?}");
    }
    assert!(!is_item_id("tmp:abcdefgh"));
}

#[test]
fn nine_bytes_make_a_valid_twelve_character_id() {
    assert_eq!(item_id_from_bytes([0; 9]), "AAAAAAAAAAAA");
    assert_eq!(item_id_from_bytes([0xFF; 9]), "____________");
    assert!(is_item_id(&item_id_from_bytes([1, 2, 3, 4, 5, 6, 7, 8, 9])));
}

proptest! {
    #[test]
    fn every_byte_pattern_encodes_to_a_distinct_valid_id(a in any::<[u8; 9]>(), b in any::<[u8; 9]>()) {
        let (ia, ib) = (item_id_from_bytes(a), item_id_from_bytes(b));
        prop_assert!(is_item_id(&ia));
        prop_assert_eq!(a == b, ia == ib);
    }
}

// ---------------------------------------------------------------- geometry

#[test]
fn geometry_is_one_atomic_array() {
    let g = Geometry {
        x: 10.0,
        y: -20.5,
        w: 300.0,
        h: 200.0,
        r: 15.0,
        p: Some("k3f9Xa2LmQ7p".to_owned()),
    };
    assert_eq!(
        g.to_atomic(),
        json!([10.0, -20.5, 300.0, 200.0, 15.0, "k3f9Xa2LmQ7p"])
    );
    assert_eq!(Geometry::from_atomic(&g.to_atomic()).unwrap(), g);
    let root = Geometry::from_atomic(&json!([1, 2, 3, 4, 0, null])).unwrap();
    assert_eq!(root.p, None);
    assert_eq!((root.x, root.w), (1.0, 3.0));
}

#[test]
fn bad_atomic_geometry_is_refused() {
    for bad in [
        json!("g"),
        json!([1, 2, 3]),
        json!([1, 2, 3, 4, 0, null, 9]),
        json!([1, 2, "3", 4, 0, null]),
        json!([1, 2, 3, 4, 0, 7]),
    ] {
        assert!(
            matches!(Geometry::from_atomic(&bad), Err(ItemError::Geometry(_))),
            "{bad}"
        );
    }
}

// ---------------------------------------------------------------- flat <-> atomic

#[test]
fn flat_to_atomic_packs_x_y_w_h_r_p_into_g() {
    let mut item = sticky("k3f9Xa2LmQ7p", 10.0, 20.0);
    item.r = 90.0;
    item.p = Some("fRaMe0000001".to_owned());
    item.z = Some("a0".to_owned());
    item.text = Some("Ship **it**".to_owned());
    item.s = obj(json!({"fill": "yellow"}));
    let atomic = item.to_atomic();
    assert_eq!(atomic["t"], "sticky");
    assert_eq!(
        atomic["g"],
        json!([10.0, 20.0, 120.0, 120.0, 90.0, "fRaMe0000001"])
    );
    assert_eq!(atomic["z"], "a0");
    assert_eq!(atomic["tx"], "Ship **it**");
    assert_eq!(atomic["s"], json!({"fill": "yellow"}));
    for flat_key in ["x", "y", "w", "h", "r", "p", "id", "text"] {
        assert!(!atomic.contains_key(flat_key), "{flat_key}");
    }
    assert_eq!(BoardItem::from_atomic(&item.id, &atomic).unwrap(), item);
}

#[test]
fn unknown_keys_survive_json_and_atomic_round_trips() {
    let source = json!({
        "format": "harness-board", "version": 1, "future": {"a": 1},
        "items": [{
            "id": "k3f9Xa2LmQ7p", "t": "sticky", "x": 1, "y": 2, "w": 3, "h": 4, "r": 0,
            "s": {"fill": "yellow", "glow": "none"}, "d": {"n": 3, "weird": [1, 2]},
            "newkey": "kept", "was": {"i": "k3f9Xa2LmQ7q"}
        }]
    });
    let board: BoardJson = serde_json::from_value(source.clone()).unwrap();
    assert_eq!(board.extra["future"], json!({"a": 1}));
    let item = &board.items[0];
    assert_eq!(item.extra["newkey"], "kept");
    assert_eq!(item.s["glow"], "none");
    let atomic = item.to_atomic();
    assert_eq!(atomic["newkey"], "kept");
    assert_eq!(&BoardItem::from_atomic(&item.id, &atomic).unwrap(), item);
    let back = serde_json::to_value(&board).unwrap();
    assert_eq!(back["future"], source["future"]);
    assert_eq!(back["items"][0]["newkey"], "kept");
    assert_eq!(back["items"][0]["s"], source["items"][0]["s"]);
    assert_eq!(back["items"][0]["was"], source["items"][0]["was"]);
}

#[test]
fn absent_keys_are_defaults_and_defaults_are_not_written() {
    let item: BoardItem =
        serde_json::from_value(json!({"id": "k3f9Xa2LmQ7p", "t": "text"})).unwrap();
    assert_eq!(
        (item.x, item.y, item.w, item.h, item.r),
        (0.0, 0.0, 0.0, 0.0, 0.0)
    );
    assert!(item.s.is_empty() && item.d.is_empty() && !item.lock);
    let written = serde_json::to_value(&item).unwrap();
    assert_eq!(
        written,
        json!({"id": "k3f9Xa2LmQ7p", "t": "text", "x": 0.0, "y": 0.0, "w": 0.0, "h": 0.0, "r": 0.0})
    );
}

#[test]
fn a_connector_keeps_both_endpoint_forms() {
    let connector = BoardItem {
        id: "cOnNeCt00001".to_owned(),
        t: "connector".to_owned(),
        c: Some(Connector {
            a: Endpoint::attached("k3f9Xa2LmQ7p", "r", 0.5, Some([10.0, 20.0])),
            b: Endpoint::free(300.0, 40.0),
            shape: Some("elbow".to_owned()),
            ..Connector::default()
        }),
        ..BoardItem::default()
    };
    let flat = serde_json::to_value(&connector).unwrap();
    assert_eq!(
        flat["c"]["a"],
        json!({"i": "k3f9Xa2LmQ7p", "s": "r", "o": 0.5, "pt": [10.0, 20.0]})
    );
    assert_eq!(flat["c"]["b"], json!({"x": 300.0, "y": 40.0}));
    let back: BoardItem = serde_json::from_value(flat).unwrap();
    assert_eq!(back, connector);
    let atomic = connector.to_atomic();
    assert_eq!(
        BoardItem::from_atomic(&connector.id, &atomic).unwrap(),
        connector
    );
}

fn finite() -> impl Strategy<Value = f64> {
    (-1_000_000i32..1_000_000, 0u8..4).prop_map(|(n, d)| f64::from(n) / f64::from(1u32 << d))
}

fn id_strategy() -> impl Strategy<Value = String> {
    any::<[u8; 9]>().prop_map(item_id_from_bytes)
}

fn item_strategy() -> impl Strategy<Value = BoardItem> {
    (
        id_strategy(),
        prop::sample::select(vec!["sticky", "text", "shape", "card", "ref_card", "image"]),
        (finite(), finite(), finite(), finite(), finite()),
        prop::option::of(id_strategy()),
        prop::option::of("[a-z0-9]{1,8}"),
        any::<bool>(),
        prop::option::of("[ -~]{0,40}"),
        prop::collection::btree_map("[a-z]{1,5}", 0i64..100, 0..4),
        prop::collection::btree_map("[a-z]{1,5}", "[a-z]{0,5}", 0..3),
    )
        .prop_map(
            |(id, t, (x, y, w, h, r), p, z, lock, text, s, extra)| BoardItem {
                id,
                t: t.to_owned(),
                x,
                y,
                w,
                h,
                r,
                p,
                z,
                lock,
                text,
                s: s.into_iter().map(|(k, v)| (k, json!(v))).collect(),
                extra: extra
                    .into_iter()
                    .map(|(k, v)| (format!("x_{k}"), json!(v)))
                    .collect(),
                ..BoardItem::default()
            },
        )
}

proptest! {
    #[test]
    fn flat_atomic_flat_is_the_identity(item in item_strategy()) {
        let atomic = item.to_atomic();
        prop_assert!(atomic.contains_key("g"));
        prop_assert_eq!(BoardItem::from_atomic(&item.id, &atomic).unwrap(), item);
    }

    #[test]
    fn json_text_round_trip_is_the_identity(item in item_strategy()) {
        let text = serde_json::to_string(&item).unwrap();
        prop_assert_eq!(serde_json::from_str::<BoardItem>(&text).unwrap(), item);
    }

    #[test]
    fn atomic_to_flat_to_atomic_is_the_identity(item in item_strategy()) {
        let atomic = item.to_atomic();
        let flat = BoardItem::from_atomic(&item.id, &atomic).unwrap();
        prop_assert_eq!(flat.to_atomic(), atomic);
    }
}

// ---------------------------------------------------------------- validation

fn board(items: Vec<BoardItem>) -> BoardJson {
    BoardJson {
        format: FORMAT.to_owned(),
        version: VERSION,
        items,
        extra: Map::new(),
    }
}

#[test]
fn a_valid_board_passes_and_problems_name_the_item() {
    let mut frame = sticky("fRaMe0000001", 0.0, 0.0);
    frame.t = "frame".to_owned();
    let mut child = sticky("k3f9Xa2LmQ7p", 5.0, 5.0);
    child.p = Some(frame.id.clone());
    board(vec![frame.clone(), child.clone()])
        .validate()
        .unwrap();

    let bad = |mutate: &dyn Fn(&mut BoardJson)| {
        let mut b = board(vec![frame.clone(), child.clone()]);
        mutate(&mut b);
        b.validate().unwrap_err()
    };
    assert!(matches!(
        bad(&|b| b.format = "other".into()),
        ItemError::Format(_)
    ));
    assert!(matches!(bad(&|b| b.version = 2), ItemError::Version(2)));
    assert!(matches!(
        bad(&|b| b.items[1].id = "short".into()),
        ItemError::Id(_)
    ));
    assert!(matches!(
        bad(&|b| b.items[1].id = b.items[0].id.clone()),
        ItemError::DuplicateId(_)
    ));
    assert!(matches!(
        bad(&|b| b.items[1].t = "hologram".into()),
        ItemError::Type(_)
    ));
    assert!(matches!(
        bad(&|b| b.items[1].x = f64::NAN),
        ItemError::Geometry(_)
    ));
    assert!(matches!(
        bad(&|b| b.items[1].p = Some("gone00000000".into())),
        ItemError::Parent(_)
    ));
    // Frames never nest, and a parent must be a frame.
    assert!(matches!(
        bad(&|b| b.items[0].p = Some("k3f9Xa2LmQ7p".into())),
        ItemError::Parent(_)
    ));
    assert!(matches!(
        bad(&|b| b.items[1].text = Some("x".repeat(20_001))),
        ItemError::Limit(_)
    ));
}

#[test]
fn text_limit_counts_characters_not_bytes() {
    let mut item = sticky("k3f9Xa2LmQ7p", 0.0, 0.0);
    item.text = Some("é".repeat(20_000));
    board(vec![item]).validate().unwrap();
}

#[test]
fn connector_endpoints_must_name_an_existing_item_or_a_free_point() {
    let target = sticky("k3f9Xa2LmQ7p", 0.0, 0.0);
    let connector = |a: Endpoint, b: Endpoint| BoardItem {
        id: "cOnNeCt00001".to_owned(),
        t: "connector".to_owned(),
        c: Some(Connector {
            a,
            b,
            ..Connector::default()
        }),
        ..BoardItem::default()
    };
    let ok = connector(
        Endpoint::attached("k3f9Xa2LmQ7p", "auto", 0.5, None),
        Endpoint::free(1.0, 2.0),
    );
    board(vec![target.clone(), ok]).validate().unwrap();
    let dangling = connector(
        Endpoint::attached("gone00000000", "auto", 0.5, None),
        Endpoint::free(1.0, 2.0),
    );
    assert!(matches!(
        board(vec![target.clone(), dangling]).validate(),
        Err(ItemError::Endpoint(_))
    ));
    let both_missing = connector(Endpoint::default(), Endpoint::free(1.0, 2.0));
    assert!(matches!(
        board(vec![target.clone(), both_missing]).validate(),
        Err(ItemError::Endpoint(_))
    ));
    let no_c = BoardItem {
        id: "cOnNeCt00002".to_owned(),
        t: "connector".to_owned(),
        ..BoardItem::default()
    };
    assert!(matches!(
        board(vec![target, no_c]).validate(),
        Err(ItemError::Endpoint(_))
    ));
}

#[test]
fn board_limits_hold() {
    let many: Vec<BoardItem> = (0..25_001u32)
        .map(|n| {
            let mut bytes = [0u8; 9];
            bytes[..4].copy_from_slice(&n.to_be_bytes());
            sticky(&item_id_from_bytes(bytes), 0.0, 0.0)
        })
        .collect();
    assert!(matches!(board(many).validate(), Err(ItemError::Limit(_))));
}

// ---------------------------------------------------------------- reuse (copy, template, paste)

struct Counter {
    ids: u32,
    z: u32,
    pr: u32,
}

impl ReuseHooks for Counter {
    fn new_id(&mut self) -> String {
        self.ids += 1;
        let mut bytes = [0u8; 9];
        bytes[..4].copy_from_slice(&(self.ids + 1_000).to_be_bytes());
        item_id_from_bytes(bytes)
    }
    fn rank_z(&mut self, _old: &str) -> String {
        self.z += 1;
        format!("z{:03}", self.z)
    }
    fn rank_pr(&mut self, _old: &str) -> String {
        self.pr += 1;
        format!("p{:03}", self.pr)
    }
}

fn sample() -> Vec<BoardItem> {
    let mut frame = sticky("fRaMe0000001", 0.0, 0.0);
    frame.t = "frame".to_owned();
    frame.pr = Some("a1".to_owned());
    frame.z = Some("b0".to_owned());
    let mut frame2 = sticky("fRaMe0000002", 500.0, 0.0);
    frame2.t = "frame".to_owned();
    frame2.pr = Some("a0".to_owned());
    frame2.z = Some("a5".to_owned());
    let mut child = sticky("k3f9Xa2LmQ7p", 5.0, 5.0);
    child.p = Some(frame.id.clone());
    child.z = Some("c0".to_owned());
    child.by = Some("user:00000000-0000-7000-8000-000000000001".to_owned());
    child.ts = Some(1);
    child.up = Some(2);
    let connector = BoardItem {
        id: "cOnNeCt00001".to_owned(),
        t: "connector".to_owned(),
        c: Some(Connector {
            a: Endpoint::attached(&child.id, "r", 0.5, Some([1.0, 2.0])),
            b: Endpoint::attached(&frame2.id, "l", 0.5, Some([3.0, 4.0])),
            ..Connector::default()
        }),
        ..BoardItem::default()
    };
    vec![frame, frame2, child, connector]
}

const STAMP_BY: &str = "agent:TH-7";

fn stamp() -> Stamp {
    Stamp {
        by: STAMP_BY.to_owned(),
        ts: 1_800_000_000_000,
    }
}

#[test]
fn board_copy_keeps_ids_ranks_and_authorship() {
    let items = sample();
    let mut hooks = Counter {
        ids: 0,
        z: 0,
        pr: 0,
    };
    let out = crate::reuse_items(&items, Reuse::Copy, &mut hooks, &stamp()).unwrap();
    assert_eq!(out, items);
    assert_eq!((hooks.ids, hooks.z, hooks.pr), (0, 0, 0));
}

#[test]
fn template_use_regenerates_ids_and_rewrites_references_but_keeps_ranks() {
    let items = sample();
    let mut hooks = Counter {
        ids: 0,
        z: 0,
        pr: 0,
    };
    let out = crate::reuse_items(&items, Reuse::Template, &mut hooks, &stamp()).unwrap();
    assert_eq!(out.len(), items.len());
    let old: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
    for (before, after) in items.iter().zip(&out) {
        assert!(is_item_id(&after.id) && !old.contains(&after.id.as_str()));
        assert_eq!(after.pr, before.pr);
        assert_eq!(after.z, before.z);
        assert_eq!(after.by.as_deref(), Some(STAMP_BY));
        assert_eq!(
            (after.ts, after.up),
            (Some(1_800_000_000_000), Some(1_800_000_000_000))
        );
        assert_eq!((after.x, after.y, after.w), (before.x, before.y, before.w));
    }
    // The child's parent and both connector ends point at the new ids.
    assert_eq!(out[2].p.as_deref(), Some(out[0].id.as_str()));
    let c = out[3].c.as_ref().unwrap();
    assert_eq!(c.a.i.as_deref(), Some(out[2].id.as_str()));
    assert_eq!(c.b.i.as_deref(), Some(out[1].id.as_str()));
    out_validates(out);
}

fn out_validates(items: Vec<BoardItem>) {
    board(items).validate().unwrap();
}

#[test]
fn paste_reranks_z_and_presentation_order_in_their_original_relative_order() {
    let items = sample();
    let mut hooks = Counter {
        ids: 0,
        z: 0,
        pr: 0,
    };
    let out = crate::reuse_items(&items, Reuse::Paste, &mut hooks, &stamp()).unwrap();
    // Frame 2 (pr a0) is presented before frame 1 (pr a1); z order a5 < b0 < c0 gives
    // frame 2, frame 1, child.
    assert_eq!(out[1].pr.as_deref(), Some("p001"));
    assert_eq!(out[0].pr.as_deref(), Some("p002"));
    assert_eq!(out[1].z.as_deref(), Some("z001"));
    assert_eq!(out[0].z.as_deref(), Some("z002"));
    assert_eq!(out[2].z.as_deref(), Some("z003"));
    // Items with no z keep none.
    assert_eq!(out[3].z, None);
    out_validates(out);
}

#[test]
fn reuse_refuses_a_reference_it_cannot_rewrite() {
    let mut items = sample();
    items.remove(0); // the child's frame is gone
    let mut hooks = Counter {
        ids: 0,
        z: 0,
        pr: 0,
    };
    assert!(matches!(
        crate::reuse_items(&items, Reuse::Paste, &mut hooks, &stamp()),
        Err(ItemError::Parent(_))
    ));
    // A connector end on a missing item becomes a free end at its captured point.
    let mut items = sample();
    items.remove(2); // the connector's first target
    items[1].p = None;
    let mut hooks = Counter {
        ids: 0,
        z: 0,
        pr: 0,
    };
    let out = crate::reuse_items(&items, Reuse::Template, &mut hooks, &stamp()).unwrap();
    let c = out[2].c.as_ref().unwrap();
    assert_eq!((c.a.i.as_ref(), c.a.x, c.a.y), (None, Some(1.0), Some(2.0)));
    assert!(c.b.i.is_some());
    // Without a captured point it cannot.
    let mut items = sample();
    items.remove(2);
    items[2].c.as_mut().unwrap().a.pt = None;
    let mut hooks = Counter {
        ids: 0,
        z: 0,
        pr: 0,
    };
    assert!(matches!(
        crate::reuse_items(&items, Reuse::Template, &mut hooks, &stamp()),
        Err(ItemError::Endpoint(_))
    ));
}

proptest! {
    #[test]
    fn template_use_never_collides_and_keeps_item_count(n in 1usize..30) {
        let items: Vec<BoardItem> = (0..n)
            .map(|k| {
                let mut bytes = [0u8; 9];
                bytes[0] = u8::try_from(k).unwrap();
                sticky(&item_id_from_bytes(bytes), 1.0, 2.0)
            })
            .collect();
        let mut hooks = Counter { ids: 0, z: 0, pr: 0 };
        let out = crate::reuse_items(&items, Reuse::Template, &mut hooks, &stamp()).unwrap();
        let ids: std::collections::BTreeSet<&str> = out.iter().map(|i| i.id.as_str()).collect();
        prop_assert_eq!(ids.len(), n);
        prop_assert!(out.iter().all(|i| is_item_id(&i.id)));
    }
}

#[test]
fn both_format_tags_validate_and_the_writer_keeps_the_old_one() {
    // ADR-0113: boards already exist under `harness-board`; the new tag is read too.
    let mut doc = BoardJson::new(Vec::new());
    assert_eq!(doc.format, FORMAT);
    assert!(doc.validate().is_ok());
    doc.format = crate::item::FORMAT_NEW.to_owned();
    assert!(doc.validate().is_ok());
    doc.format = "other-board".to_owned();
    assert!(matches!(doc.validate(), Err(ItemError::Format(_))));
}
