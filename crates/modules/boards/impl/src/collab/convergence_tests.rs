//! Concurrent-script convergence of the document with two `yrs` replicas (ADR-0101 sections 2 and
//! 4): each replica makes its change from the same base, normalizes on its own, the replicas
//! exchange everything, and both must hold the same items with no dangling reference. The
//! engine's Node tests run the same scripts through Yjs (`board-engine`, CI only).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Map, Value, json};
use wrapt_boards_api::{BoardItem, Connector, Endpoint, MAX_FRAMES, MAX_ITEMS, MAX_TEXT_CHARS};
use wrapt_doc_format::yjs;
use yrs::updates::decoder::Decode;
use yrs::{Doc, ReadTxn, Transact, Update};

use super::model::{apply_ops, check_limits, new_board_doc, normalize, read_items};
use crate::docs::{DocsError, ItemOp};

fn id(name: &str) -> String {
    format!("{name:_<12}")
}

fn sticky(name: &str, x: f64, y: f64) -> BoardItem {
    BoardItem {
        id: id(name),
        t: "sticky".into(),
        x,
        y,
        w: 100.0,
        h: 80.0,
        z: Some("a0".into()),
        text: Some("Fictional note".into()),
        ..BoardItem::default()
    }
}

fn frame(name: &str, x: f64, y: f64) -> BoardItem {
    BoardItem {
        id: id(name),
        t: "frame".into(),
        x,
        y,
        w: 400.0,
        h: 300.0,
        z: Some("a0".into()),
        ..BoardItem::default()
    }
}

fn connector(name: &str, from: &str, to: &str) -> BoardItem {
    BoardItem {
        id: id(name),
        t: "connector".into(),
        z: Some("a1".into()),
        c: Some(Connector {
            a: Endpoint::attached(&id(from), "r", 0.5, Some([150.0, 40.0])),
            b: Endpoint::attached(&id(to), "l", 0.5, Some([300.0, 40.0])),
            ..Connector::default()
        }),
        ..BoardItem::default()
    }
}

fn base(items: Vec<BoardItem>) -> Doc {
    let doc = new_board_doc(Some(1));
    apply_ops(
        &doc,
        &items
            .into_iter()
            .map(|i| ItemOp::Add(Box::new(i)))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    doc
}

fn replica(of: &Doc, client: u64) -> Doc {
    yjs::fork(of, Some(client)).unwrap()
}

fn exchange(a: &Doc, b: &Doc) {
    let to_b = a.transact().encode_diff_v1(&b.transact().state_vector());
    let to_a = b.transact().encode_diff_v1(&a.transact().state_vector());
    b.transact_mut()
        .apply_update(Update::decode_v1(&to_b).unwrap())
        .unwrap();
    a.transact_mut()
        .apply_update(Update::decode_v1(&to_a).unwrap())
        .unwrap();
}

fn set(id_: &str, set: Value) -> ItemOp {
    let Value::Object(set) = set else {
        panic!("an object")
    };
    ItemOp::Set {
        id: id(id_),
        set,
        unset: Vec::new(),
    }
}

/// Both replicas normalize on their own, exchange, normalize again and must be equal; a further
/// normalization writes nothing.
fn converge(a: &Doc, b: &Doc) -> Vec<BoardItem> {
    normalize(a);
    normalize(b);
    exchange(a, b);
    normalize(a);
    normalize(b);
    exchange(a, b);
    assert_eq!(read_items(a), read_items(b), "the replicas diverged");
    assert!(
        !normalize(a) && !normalize(b),
        "a repaired board needs no repair"
    );
    let items = read_items(a);
    assert_no_dangling(&items);
    items
}

fn assert_no_dangling(items: &[BoardItem]) {
    let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
    for item in items {
        if let Some(p) = &item.p {
            assert!(
                ids.contains(&p.as_str()),
                "{} has a missing parent",
                item.id
            );
        }
        if let Some(c) = &item.c {
            for end in [&c.a, &c.b] {
                if let Some(i) = &end.i {
                    assert!(
                        ids.contains(&i.as_str()),
                        "{} is attached to a missing item",
                        item.id
                    );
                }
            }
        }
    }
}

fn find<'a>(items: &'a [BoardItem], name: &str) -> &'a BoardItem {
    items.iter().find(|i| i.id == id(name)).expect("the item")
}

#[test]
fn a_connector_added_to_a_concurrently_deleted_item_becomes_a_free_end() {
    let doc = base(vec![sticky("A", 0.0, 0.0), sticky("B", 300.0, 0.0)]);
    let (r1, r2) = (replica(&doc, 11), replica(&doc, 22));
    apply_ops(&r1, &[ItemOp::Remove(id("A"))]).unwrap();
    apply_ops(&r2, &[ItemOp::Add(Box::new(connector("C", "A", "B")))]).unwrap();
    let items = converge(&r1, &r2);
    let c = find(&items, "C").c.clone().unwrap();
    assert_eq!(c.a.i, None);
    assert_eq!((c.a.x, c.a.y), (Some(150.0), Some(40.0)), "free at pt");
    assert!(c.a.was.is_some(), "the old attachment is kept as was");
    assert_eq!(
        c.b.i.as_deref(),
        Some(id("B").as_str()),
        "the other end stays"
    );
    assert!(!items.iter().any(|i| i.id == id("A")));
}

#[test]
fn a_child_moved_into_a_concurrently_deleted_frame_becomes_a_root_item() {
    let doc = base(vec![frame("F", 100.0, 100.0), sticky("X", 500.0, 500.0)]);
    let (r1, r2) = (replica(&doc, 11), replica(&doc, 22));
    apply_ops(&r1, &[ItemOp::Remove(id("F"))]).unwrap();
    apply_ops(
        &r2,
        &[set("X", json!({"p": id("F"), "x": 20.0, "y": 30.0}))],
    )
    .unwrap();
    let items = converge(&r1, &r2);
    let x = find(&items, "X");
    assert_eq!(x.p, None);
    // The numbers are kept as world coordinates (the documented jump).
    assert_eq!((x.x, x.y), (20.0, 30.0));
}

#[test]
fn deleting_an_item_that_a_connector_end_is_attached_to_concurrently() {
    let doc = base(vec![
        sticky("A", 0.0, 0.0),
        sticky("B", 300.0, 0.0),
        sticky("D", 600.0, 0.0),
        BoardItem {
            id: id("C"),
            t: "connector".into(),
            z: Some("a1".into()),
            c: Some(Connector {
                a: Endpoint::attached(&id("A"), "r", 0.5, Some([100.0, 40.0])),
                b: Endpoint::free(450.0, 40.0),
                ..Connector::default()
            }),
            ..BoardItem::default()
        },
    ]);
    let (r1, r2) = (replica(&doc, 11), replica(&doc, 22));
    // One person deletes D; the other re-attaches the free end of C to D.
    apply_ops(&r1, &[ItemOp::Remove(id("D"))]).unwrap();
    apply_ops(
        &r2,
        &[set(
            "C",
            json!({"c": {"a": {"i": id("A"), "s": "r", "o": 0.5, "pt": [100.0, 40.0]},
                         "b": {"i": id("D"), "s": "l", "o": 0.5, "pt": [600.0, 40.0]}}}),
        )],
    )
    .unwrap();
    let items = converge(&r1, &r2);
    let c = find(&items, "C").c.clone().unwrap();
    assert_eq!(c.b.i, None);
    assert_eq!((c.b.x, c.b.y), (Some(600.0), Some(40.0)));
    assert_eq!(c.a.i.as_deref(), Some(id("A").as_str()));
}

#[test]
fn geometry_is_atomic_a_move_against_a_reparent_keeps_one_of_them_whole() {
    let doc = base(vec![frame("F", 100.0, 100.0), sticky("X", 500.0, 500.0)]);
    let (r1, r2) = (replica(&doc, 11), replica(&doc, 22));
    apply_ops(&r1, &[set("X", json!({"x": 700.0, "y": 710.0}))]).unwrap();
    apply_ops(
        &r2,
        &[set("X", json!({"p": id("F"), "x": 10.0, "y": 20.0}))],
    )
    .unwrap();
    let items = converge(&r1, &r2);
    let x = find(&items, "X");
    let moved = (x.p.is_none(), x.x, x.y) == (true, 700.0, 710.0);
    let reparented = (x.p.as_deref(), x.x, x.y) == (Some(id("F").as_str()), 10.0, 20.0);
    assert!(
        moved || reparented,
        "the geometry must be one writer's, never a mix: {:?} {} {}",
        x.p,
        x.x,
        x.y
    );
}

#[test]
fn a_move_against_a_recolour_merges() {
    let doc = base(vec![sticky("X", 0.0, 0.0)]);
    let (r1, r2) = (replica(&doc, 11), replica(&doc, 22));
    apply_ops(&r1, &[set("X", json!({"x": 40.0, "y": 50.0}))]).unwrap();
    apply_ops(&r2, &[set("X", json!({"s": {"fill": "yellow"}}))]).unwrap();
    let items = converge(&r1, &r2);
    let x = find(&items, "X");
    assert_eq!((x.x, x.y), (40.0, 50.0));
    assert_eq!(x.s.get("fill"), Some(&json!("yellow")));
}

#[test]
fn a_restore_against_an_edit_keeps_both_and_converges() {
    let doc = base(vec![sticky("K", 0.0, 0.0), sticky("L", 200.0, 0.0)]);
    let version: Vec<BoardItem> = read_items(&doc);
    // K is deleted; then one replica restores it from the version while the other edits L.
    apply_ops(&doc, &[ItemOp::Remove(id("K"))]).unwrap();
    let (r1, r2) = (replica(&doc, 11), replica(&doc, 22));
    let k = version.iter().find(|i| i.id == id("K")).unwrap().clone();
    apply_ops(&r1, &[ItemOp::Add(Box::new(k))]).unwrap();
    apply_ops(&r2, &[set("L", json!({"s": {"fill": "blue"}, "x": 250.0}))]).unwrap();
    let items = converge(&r1, &r2);
    assert!(items.iter().any(|i| i.id == id("K")), "K is back");
    let l = find(&items, "L");
    assert_eq!(l.x, 250.0);
    assert_eq!(l.s.get("fill"), Some(&json!("blue")));
    assert_eq!(find(&items, "K").text.as_deref(), Some("Fictional note"));
}

#[test]
fn two_restores_of_the_same_item_and_an_edit_of_it_converge() {
    let doc = base(vec![sticky("K", 0.0, 0.0)]);
    let version = read_items(&doc);
    apply_ops(&doc, &[ItemOp::Remove(id("K"))]).unwrap();
    let (r1, r2) = (replica(&doc, 11), replica(&doc, 22));
    let k = version[0].clone();
    apply_ops(&r1, &[ItemOp::Add(Box::new(k.clone()))]).unwrap();
    apply_ops(&r2, &[ItemOp::Add(Box::new(k))]).unwrap();
    let items = converge(&r1, &r2);
    assert_eq!(items.iter().filter(|i| i.id == id("K")).count(), 1);
}

#[test]
fn deleting_an_item_captures_its_connectors_and_a_restore_reattaches_them() {
    let doc = base(vec![
        sticky("A", 0.0, 0.0),
        sticky("B", 300.0, 0.0),
        connector("C", "A", "B"),
    ]);
    let version = read_items(&doc);
    apply_ops(&doc, &[ItemOp::Remove(id("A"))]).unwrap();
    let after_delete = read_items(&doc);
    let c = find(&after_delete, "C").c.clone().unwrap();
    assert_eq!(c.a.i, None, "captured as a free end");
    assert_eq!(
        (c.a.x, c.a.y),
        (Some(100.0), Some(40.0)),
        "at the side point it occupied"
    );
    assert_eq!(
        c.a.was.as_ref().and_then(|w| w.get("i")),
        Some(&json!(id("A")))
    );
    // Restoring A brings the attachment back (normalizer rule 3).
    let a = version.iter().find(|i| i.id == id("A")).unwrap().clone();
    apply_ops(&doc, &[ItemOp::Add(Box::new(a))]).unwrap();
    normalize(&doc);
    let restored = read_items(&doc);
    let c = find(&restored, "C").c.clone().unwrap();
    assert_eq!(c.a.i.as_deref(), Some(id("A").as_str()));
    assert!(!normalize(&doc));
}

#[test]
fn deleting_a_frame_keeps_its_children_at_their_world_position() {
    let doc = base(vec![frame("F", 100.0, 100.0), {
        let mut child = sticky("X", 20.0, 30.0);
        child.p = Some(id("F"));
        child
    }]);
    apply_ops(&doc, &[ItemOp::Remove(id("F"))]).unwrap();
    let items = read_items(&doc);
    let x = find(&items, "X");
    assert_eq!((x.p.clone(), x.x, x.y), (None, 120.0, 130.0));
}

#[test]
fn a_new_document_gets_its_format_version_once() {
    let doc = yjs::new_doc(Some(5));
    assert!(normalize(&doc));
    assert!(!normalize(&doc));
}

#[test]
fn text_round_trips_through_the_document() {
    let mut item = sticky("T", 0.0, 0.0);
    item.text = Some("**Bold** and [[T-205]]\n- one\n- two".into());
    let doc = base(vec![item.clone()]);
    let back = read_items(&doc);
    assert_eq!(back[0].text, item.text);
    // Setting the text replaces it, and clearing it empties the fragment.
    apply_ops(&doc, &[set("T", json!({"text": "new"}))]).unwrap();
    assert_eq!(read_items(&doc)[0].text.as_deref(), Some("new"));
    apply_ops(
        &doc,
        &[ItemOp::Set {
            id: id("T"),
            set: Map::new(),
            unset: vec!["text".into()],
        }],
    )
    .unwrap();
    assert_eq!(read_items(&doc)[0].text.as_deref(), Some(""));
}

// ---------------------------------------------------------------- limits and validation

#[test]
fn the_limits_are_refused_with_their_names() {
    let doc = base(vec![sticky("A", 0.0, 0.0)]);
    let adds = |n: usize, t: &str| -> Vec<ItemOp> {
        (0..n)
            .map(|k| {
                let mut item = sticky("Z", 0.0, 0.0);
                item.id = format!("{k:_>12}");
                item.t = t.to_owned();
                item.text = None;
                ItemOp::Add(Box::new(item))
            })
            .collect()
    };
    let refused = |ops: Vec<ItemOp>| match check_limits(&doc, &ops) {
        Err(DocsError::Limit(message)) => message,
        other => panic!("expected a limit, got {other:?}"),
    };
    assert!(refused(adds(MAX_ITEMS, "sticky")).contains("25000"));
    assert!(check_limits(&doc, &adds(MAX_ITEMS - 1, "sticky")).is_ok());
    assert!(refused(adds(MAX_FRAMES + 1, "frame")).contains("1000 frames"));
    assert!(check_limits(&doc, &adds(MAX_FRAMES, "frame")).is_ok());
    let mut long = sticky("L", 0.0, 0.0);
    long.text = Some("x".repeat(MAX_TEXT_CHARS + 1));
    assert!(refused(vec![ItemOp::Add(Box::new(long))]).contains("20000 characters"));
    let mut fits = sticky("M", 0.0, 0.0);
    fits.text = Some("x".repeat(MAX_TEXT_CHARS));
    assert!(check_limits(&doc, &[ItemOp::Add(Box::new(fits))]).is_ok());
    // A set of too long text is refused too, and a removal makes room.
    assert!(
        refused(vec![set(
            "A",
            json!({"text": "y".repeat(MAX_TEXT_CHARS + 1)})
        )])
        .contains("20000 characters")
    );
}

#[test]
fn a_bad_operation_writes_nothing() {
    let doc = base(vec![sticky("A", 0.0, 0.0)]);
    let before = read_items(&doc);
    let dup = apply_ops(
        &doc,
        &[
            ItemOp::Add(Box::new(sticky("B", 0.0, 0.0))),
            ItemOp::Add(Box::new(sticky("A", 1.0, 1.0))),
        ],
    );
    assert!(matches!(dup, Err(DocsError::Invalid(_))));
    let mut bad = sticky("Q", 0.0, 0.0);
    bad.id = "short".into();
    assert!(matches!(
        apply_ops(&doc, &[ItemOp::Add(Box::new(bad))]),
        Err(DocsError::Invalid(_))
    ));
    let mut unknown = sticky("U", 0.0, 0.0);
    unknown.t = "hologram".into();
    assert!(matches!(
        apply_ops(&doc, &[ItemOp::Add(Box::new(unknown))]),
        Err(DocsError::Invalid(_))
    ));
    assert_eq!(read_items(&doc), before);
}
