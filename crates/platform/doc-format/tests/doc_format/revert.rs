//! The operation engine, Group G3: reverting an agent edit (plan D15).

use wrapt_doc_format::yjs::{FIELD, read_doc};
use wrapt_doc_format::{
    BlockRecord, Node, RecordKind, RevertMode, RevertOutcome, canonicalize, parse, revert,
};
use yrs::{Doc, Transact, Xml, XmlFragment};

use super::opsutil::*;

const PAGE: &str = "# Plan\n\nIntro text.\n\nSecond paragraph.\n\n- one\n- two\n\nLast paragraph.";

const REVERTER: u64 = 8001;

fn undo(doc: &Doc, records: &[BlockRecord], mode: RevertMode) -> RevertOutcome {
    let out = revert(doc, records, REVERTER, mode).expect("revert computes");
    if !out.update.is_empty() {
        apply_update(doc, &out.update);
    }
    out
}

fn stripped(doc: &Doc) -> Node {
    fn strip(n: &Node) -> Node {
        let mut out = n.clone();
        out.yid = None;
        out.content = n.content.iter().map(strip).collect();
        out
    }
    strip(&canonicalize(&read_doc(doc)))
}

fn assert_same_content(a: &Doc, b: &Doc) {
    assert!(
        stripped(a).json_eq(&stripped(b)),
        "{}\n---\n{}",
        md_of(a),
        md_of(b)
    );
}

#[test]
fn apply_then_revert_restores_the_page() {
    let cases: Vec<Vec<wrapt_doc_format::Op>> = vec![
        vec![str_replace("Intro text.", "Intro, rewritten.")],
        vec![str_replace("Second paragraph.\n\n", "")],
        vec![append("Appended.\n\n- a\n- b")],
        vec![insert("Plan", "Inserted at the end of the section.")],
        vec![str_replace("- two", "- two\n- three")],
        vec![replace_section("Plan", "A whole new body.")],
        vec![
            str_replace("Intro text.", "Changed."),
            str_replace("Last paragraph.", "Last, too."),
            append("More."),
        ],
        vec![str_replace(
            "Second paragraph.",
            "Second **paragraph** with [[T-1]]",
        )],
    ];
    for ops in cases {
        let doc = doc_of(PAGE);
        let original = person(&doc, 3);
        let out = run_ok(&doc, &ops);
        assert!(!out.records.is_empty(), "{ops:?}");
        let r = undo(&doc, &out.records, RevertMode::AllOrNothing);
        assert!(r.conflicts.is_empty(), "{ops:?}: {:?}", r.conflicts);
        assert_same_content(&doc, &original);
    }
}

#[test]
fn revert_restores_marks_markdown_cannot_express() {
    let mut style = wrapt_doc_format::Mark::new("textStyle");
    style.attrs.insert("color".into(), serde_json::json!("red"));
    let para = Node::with_content(
        "paragraph",
        vec![
            Node::text("Hello "),
            Node::text("styled").marked(vec![style]),
            Node::text(" end"),
        ],
    );
    let doc = doc_of_raw(&Node::with_content("doc", vec![para]), 1);
    let before = read_doc(&doc);
    let out = run_ok(
        &doc,
        &[
            str_replace("Hello", "Howdy"),
            str_replace("styled", "**styled**"),
        ],
    );
    undo(&doc, &out.records, RevertMode::Partial);
    assert!(read_doc(&doc).json_eq(&before), "{}", json_of(&doc));
}

#[test]
fn records_name_blocks_by_identity_and_survive_json() {
    let doc = doc_of(PAGE);
    let t = tops(&doc);
    let out = run_ok(
        &doc,
        &[
            str_replace("Intro text.", "Intro, rewritten."),
            str_replace("Second paragraph.\n\n", ""),
            append("Tail."),
        ],
    );
    let kinds: Vec<(RecordKind, wrapt_doc_format::YId)> =
        out.records.iter().map(|r| (r.kind, r.yid)).collect();
    assert_eq!(kinds[0], (RecordKind::Changed, t[1].0));
    assert_eq!(kinds[1], (RecordKind::Deleted, t[2].0));
    assert_eq!(kinds[2].0, RecordKind::Inserted);
    assert_eq!(out.records[1].prev, Some(t[1].0));
    assert!(out.records[0].before.is_some() && out.records[0].after_hash.is_some());
    assert!(out.records[1].after_hash.is_none());
    assert!(out.records[2].before.is_none() && out.records[2].after_hash.is_some());
    let json = serde_json::to_string(&out.records).unwrap();
    let back: Vec<BlockRecord> = serde_json::from_str(&json).unwrap();
    assert_eq!(back, out.records);
    // a block changed twice, or inserted and changed, is one record
    let doc = doc_of(PAGE);
    let out = run_ok(
        &doc,
        &[
            append("New."),
            str_replace("New.", "Newer."),
            str_replace("Intro text.", "A"),
            str_replace("A", "B"),
        ],
    );
    assert_eq!(out.records.len(), 2, "{:?}", out.records);
    let inserted = out
        .records
        .iter()
        .find(|r| r.kind == RecordKind::Inserted)
        .unwrap();
    assert!(inserted.after_hash.is_some());
    // inserted and deleted again in one call leaves no record
    let doc = doc_of(PAGE);
    let out = run_ok(&doc, &[append("Gone."), str_replace("Gone.", "")]);
    assert!(out.records.is_empty(), "{:?}", out.records);
}

#[test]
fn a_concurrent_change_to_one_edited_block_is_a_conflict_and_the_rest_is_reverted() {
    let doc = doc_of(PAGE);
    let original = person(&doc, 3);
    let out = run_ok(
        &doc,
        &[
            str_replace("Intro text.", "Intro, rewritten."),
            str_replace("Last paragraph.", "Last, rewritten."),
        ],
    );
    // a person types into the first edited paragraph afterwards
    type_in(&doc, 1, 0, ">> ");
    let r = undo(&doc, &out.records, RevertMode::Partial);
    assert_eq!(r.conflicts.len(), 1);
    assert_eq!(r.conflicts[0].yid, out.records[0].yid);
    assert_eq!(r.conflicts[0].current_markdown, "\\>> Intro, rewritten.\n");
    assert_eq!(r.reverted, vec![out.records[1].yid]);
    assert!(md_of(&doc).contains("\\>> Intro, rewritten."));
    assert!(md_of(&doc).contains("Last paragraph."));
    // the person's work is never overwritten, and the original is otherwise back
    assert!(!md_of(&doc).contains("Last, rewritten."));
    let _ = original;
}

#[test]
fn all_or_nothing_changes_nothing_when_a_block_is_a_conflict() {
    let doc = doc_of(PAGE);
    let out = run_ok(
        &doc,
        &[
            str_replace("Intro text.", "Intro, rewritten."),
            str_replace("Last paragraph.", "Last, rewritten."),
        ],
    );
    type_in(&doc, 1, 0, ">> ");
    let state = wrapt_doc_format::yjs::encode_state(&doc);
    let r = revert(&doc, &out.records, REVERTER, RevertMode::AllOrNothing).unwrap();
    assert!(r.update.is_empty());
    assert!(r.reverted.is_empty());
    assert_eq!(r.conflicts.len(), 1);
    assert_eq!(wrapt_doc_format::yjs::encode_state(&doc), state);
}

#[test]
fn a_block_deleted_by_a_person_since_is_a_conflict() {
    let doc = doc_of(PAGE);
    let out = run_ok(&doc, &[str_replace("Intro text.", "Intro, rewritten.")]);
    {
        let fragment = doc.get_or_insert_xml_fragment(FIELD);
        let mut txn = doc.transact_mut();
        fragment.remove(&mut txn, 1);
    }
    let r = undo(&doc, &out.records, RevertMode::Partial);
    assert_eq!(r.conflicts.len(), 1);
    assert_eq!(r.conflicts[0].current_markdown, "");
    assert!(r.update.is_empty());
}

#[test]
fn deleted_blocks_come_back_after_their_former_previous_sibling() {
    let doc = doc_of("A.\n\nB.\n\nC.\n\nD.\n\nE.");
    let original = person(&doc, 3);
    let out = run_ok(
        &doc,
        &[str_replace("B.\n\nC.\n\n", ""), str_replace("E.", "")],
    );
    assert_eq!(md_of(&doc), "A.\n\nD.\n");
    assert_eq!(
        out.records
            .iter()
            .filter(|r| r.kind == RecordKind::Deleted)
            .count(),
        3
    );
    let r = undo(&doc, &out.records, RevertMode::AllOrNothing);
    assert_eq!(r.reverted.len(), 3);
    assert_eq!(md_of(&doc), "A.\n\nB.\n\nC.\n\nD.\n\nE.\n");
    assert_same_content(&doc, &original);
}

#[test]
fn a_deleted_block_whose_previous_sibling_is_gone_returns_at_the_start() {
    let doc = doc_of("A.\n\nB.\n\nC.");
    let out = run_ok(&doc, &[str_replace("B.\n\n", "")]);
    {
        // a person deletes A. afterwards
        let fragment = doc.get_or_insert_xml_fragment(FIELD);
        let mut txn = doc.transact_mut();
        fragment.remove(&mut txn, 0);
    }
    undo(&doc, &out.records, RevertMode::Partial);
    assert_eq!(md_of(&doc), "B.\n\nC.\n");
}

#[test]
fn inserted_blocks_are_removed_when_unchanged_and_kept_when_a_person_edited_them() {
    let doc = doc_of(PAGE);
    let out = run_ok(&doc, &[append("Agent one.\n\nAgent two.")]);
    type_in(&doc, 5, 0, "mine ");
    let r = undo(&doc, &out.records, RevertMode::Partial);
    assert_eq!(r.conflicts.len(), 1);
    assert_eq!(r.conflicts[0].current_markdown, "mine Agent one.\n");
    assert_eq!(r.reverted.len(), 1);
    assert!(md_of(&doc).ends_with("mine Agent one.\n"));
    assert!(!md_of(&doc).contains("Agent two."));
}

#[test]
fn duplicate_public_ids_are_handled_by_yjs_identity() {
    let doc = doc_of("same one\n\nsame two\n\nother");
    {
        let fragment = doc.get_or_insert_xml_fragment(FIELD);
        let mut txn = doc.transact_mut();
        for i in 0..2 {
            let yrs::types::xml::XmlOut::Element(el) = fragment.get(&txn, i).unwrap() else {
                panic!()
            };
            el.insert_attribute(&mut txn, "id", "dupdupdup0");
        }
    }
    let out = run_ok(
        &doc,
        &[
            str_replace("same one", "first"),
            str_replace("same two", "second"),
        ],
    );
    assert_eq!(out.records.len(), 2);
    // a person changes the second block only
    type_in(&doc, 1, 0, "!! ");
    let r = undo(&doc, &out.records, RevertMode::Partial);
    assert_eq!(r.conflicts.len(), 1);
    assert_eq!(r.conflicts[0].yid, out.records[1].yid);
    assert_eq!(r.conflicts[0].id.as_deref(), Some("dupdupdup0"));
    assert_eq!(md_of(&doc), "same one\n\n!! second\n\nother\n");
}

#[test]
fn reverting_twice_changes_nothing_the_second_time() {
    let doc = doc_of(PAGE);
    let out = run_ok(
        &doc,
        &[
            str_replace("Intro text.", "Intro, rewritten."),
            append("Tail."),
        ],
    );
    undo(&doc, &out.records, RevertMode::AllOrNothing);
    let after_first = md_of(&doc);
    let again = revert(&doc, &out.records, REVERTER, RevertMode::Partial).unwrap();
    // the changed block no longer hashes to the recorded value: reported, not overwritten
    assert!(again.update.is_empty());
    assert_eq!(md_of(&doc), after_first);
    let _ = parse("");
}

#[test]
fn the_revert_is_attributed_to_the_reverting_client() {
    let doc = doc_of(PAGE);
    let out = run_ok(&doc, &[str_replace("Intro text.", "Intro, rewritten.")]);
    let r = revert(&doc, &out.records, REVERTER, RevertMode::Partial).unwrap();
    let other = person(&doc, 9);
    let before = other.transact().state_vector();
    apply_update(&other, &r.update);
    let after = other.transact().state_vector();
    use yrs::ReadTxn;
    assert!(after.get(&yrs::ClientID::new(REVERTER)) > before.get(&yrs::ClientID::new(REVERTER)));
}

#[test]
fn random_edits_revert_to_the_original_page() {
    use super::docgen::{Rng, generate_doc};
    let mut reverted = 0;
    for seed in 0..500u32 {
        let node = canonicalize(&generate_doc(&mut Rng::new(seed)));
        let doc = doc_of_node(&node, 1);
        let md = md_of(&doc);
        let Some((old, new)) = super::ops_apply::random_edit(seed, &md) else {
            continue;
        };
        let original = person(&doc, 3);
        let Ok(out) = run(&doc, &[str_replace(&old, &new)]) else {
            continue;
        };
        if out.update.is_empty() {
            continue;
        }
        apply_update(&doc, &out.update);
        let r = revert(&doc, &out.records, REVERTER, RevertMode::AllOrNothing)
            .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        assert!(r.conflicts.is_empty(), "seed {seed}: {:?}", r.conflicts);
        if !r.update.is_empty() {
            apply_update(&doc, &r.update);
        }
        assert!(
            stripped(&doc).json_eq(&stripped(&original)),
            "seed {seed}: {old:?} -> {new:?}\n{}\n---\n{}",
            md_of(&doc),
            md_of(&original)
        );
        reverted += 1;
    }
    assert!(reverted > 200, "only {reverted} edits were reverted");
}

#[test]
fn apply_then_revert_on_a_page_with_empty_paragraphs_restores_it_exactly() {
    let par = |t: &str| {
        if t.is_empty() {
            Node::new("paragraph")
        } else {
            Node::with_content("paragraph", vec![Node::text(t)])
        }
    };
    let page = Node::with_content("doc", vec![par("p1"), par(""), par("p2"), par("")]);
    let cases: Vec<Vec<wrapt_doc_format::Op>> = vec![
        vec![str_replace("p1", "p1 edited")],
        vec![str_replace("p2", "p2 edited"), append("tail")],
        vec![str_replace("p1\n\np2", "only")],
        vec![str_replace("p1\n\n", "")],
    ];
    for ops in cases {
        let doc = doc_of_raw(&page, 1);
        let original = person(&doc, 3);
        let out = run_ok(&doc, &ops);
        assert!(
            out.records
                .iter()
                .all(|r| r.before.as_ref().is_none_or(|b| !b.content.is_empty())),
            "an empty paragraph was recorded: {:?}",
            out.records
        );
        let r = undo(&doc, &out.records, RevertMode::AllOrNothing);
        assert!(r.conflicts.is_empty(), "{ops:?}: {:?}", r.conflicts);
        let shape = |d: &Doc| -> Vec<String> {
            read_doc(d)
                .content
                .iter()
                .map(|n| n.to_json().unwrap())
                .collect::<Vec<_>>()
        };
        let strip = |v: Vec<String>| -> Vec<String> {
            v.into_iter()
                .map(|j| {
                    let mut n = Node::from_json(&j).unwrap();
                    n.attrs.remove("id");
                    n.to_json().unwrap()
                })
                .collect()
        };
        assert_eq!(strip(shape(&doc)), strip(shape(&original)), "{ops:?}");
    }
}
