//! The operation engine, Group G1: resolving operations to blocks, errors, limits and the
//! `replace_all` merge (plan D12).

use wrapt_doc_format::yjs::{FIELD, read_doc};
use wrapt_doc_format::{Op, OpProblemCode, OpsContext, apply_ops};
use yrs::{Transact, XmlFragment};

use super::opsutil::*;

const PAGE: &str = "# Plan\n\nIntro text here.\n\n## Open work\n\nFirst item.\n\n## Done\n\nShipped.\n\n# Notes\n\nTail.";

// ---------------------------------------------------------------- str_replace

#[test]
fn str_replace_edits_the_one_occurrence() {
    let doc = doc_of(PAGE);
    let before = tops(&doc);
    let out = run_ok(&doc, &[str_replace("First item.", "First item, revised.")]);
    assert_eq!(
        md_of(&doc),
        PAGE.replace("First item.", "First item, revised.") + "\n"
    );
    assert_eq!(tops(&doc), before, "no block was replaced");
    assert_eq!(out.summary.changed, 1);
    assert_eq!(out.summary.inserted + out.summary.deleted, 0);
    assert_eq!(out.changed_markdown, "First item, revised.\n");
}

#[test]
fn str_replace_ignores_id_markers_an_agent_copied() {
    let doc = doc_of(PAGE);
    let id = id_of(&doc, "paragraph", "Shipped.");
    let old = format!("<!-- id:{id} -->\nShipped.");
    let new = format!("<!-- id:{id} -->\nShipped on Friday.");
    run_ok(&doc, &[str_replace(&old, &new)]);
    assert!(md_of(&doc).contains("Shipped on Friday."));
    assert!(!md_of(&doc).contains("id:"));
}

#[test]
fn str_replace_not_found_offers_a_closest_match_that_succeeds_when_used() {
    let doc = doc_of(PAGE);
    let p = problem(&doc, &[str_replace("Frist itme.", "x")]);
    assert_code(&p, OpProblemCode::NotFound);
    let closest = p.closest.clone().expect("closest match");
    assert_eq!(closest, "First item.");
    assert_eq!(p.line, Some(7));
    run_ok(&doc, &[str_replace(&closest, "First item, fixed.")]);
    assert!(md_of(&doc).contains("First item, fixed."));
}

#[test]
fn str_replace_closest_is_unique_even_when_lines_repeat() {
    let doc = doc_of("Same line.\n\nOther.\n\nSame line.\n\nSame line!");
    let p = problem(&doc, &[str_replace("Same lne", "x")]);
    assert_code(&p, OpProblemCode::NotFound);
    let closest = p.closest.clone().expect("closest");
    run_ok(&doc, &[str_replace(&closest, "Changed")]);
}

#[test]
fn str_replace_ambiguous_lists_every_occurrence() {
    let doc = doc_of("alpha one\n\nbeta\n\nalpha two\n\nalpha three");
    let p = problem(&doc, &[str_replace("alpha", "gamma")]);
    assert_code(&p, OpProblemCode::Ambiguous);
    let lines: Vec<u32> = p.occurrences.iter().map(|o| o.line).collect();
    assert_eq!(lines, vec![1, 5, 7]);
    assert_eq!(p.occurrences[1].context, "alpha two");
}

#[test]
fn str_replace_with_an_empty_old_is_not_found() {
    let doc = doc_of(PAGE);
    assert_code(
        &problem(&doc, &[str_replace("", "x")]),
        OpProblemCode::NotFound,
    );
}

#[test]
fn str_replace_can_delete_a_whole_block() {
    let doc = doc_of("One.\n\nTwo.\n\nThree.");
    let out = run_ok(&doc, &[str_replace("Two.\n\n", "")]);
    assert_eq!(md_of(&doc), "One.\n\nThree.\n");
    assert_eq!(out.summary.deleted, 1);
}

// ---------------------------------------------------------------- insert

#[test]
fn insert_after_a_block_id() {
    let doc = doc_of(PAGE);
    let id = id_of(&doc, "paragraph", "Intro text");
    run_ok(&doc, &[insert(&id, "Inserted paragraph.")]);
    assert!(
        md_of(&doc).contains("Intro text here.\n\nInserted paragraph.\n\n## Open work"),
        "{}",
        md_of(&doc)
    );
}

#[test]
fn insert_after_a_heading_goes_to_the_end_of_its_section() {
    let doc = doc_of(PAGE);
    let out = run_ok(&doc, &[insert("Open work", "- [ ] Added task")]);
    let md = md_of(&doc);
    assert!(
        md.contains("First item.\n\n- [ ] Added task\n\n## Done"),
        "{md}"
    );
    assert_eq!(out.summary.inserted, 1);
    assert_eq!(out.summary.deleted, 0);
}

#[test]
fn insert_after_the_top_heading_includes_its_subsections() {
    let doc = doc_of(PAGE);
    run_ok(&doc, &[insert("Plan", "End of plan.")]);
    assert!(
        md_of(&doc).contains("Shipped.\n\nEnd of plan.\n\n# Notes"),
        "{}",
        md_of(&doc)
    );
}

#[test]
fn a_list_item_inserted_after_a_list_item_joins_the_list() {
    let doc = doc_of("Before.\n\n- a\n- b\n\nAfter.");
    let top = tops(&doc);
    let item = id_of(&doc, "listItem", "\"b\"");
    run_ok(&doc, &[insert(&item, "- c")]);
    assert_eq!(md_of(&doc), "Before.\n\n- a\n- b\n- c\n\nAfter.\n");
    let after = tops(&doc);
    assert_eq!(after.len(), top.len());
    assert_eq!(after[1].0, top[1].0, "the list element survived");
}

#[test]
fn insert_with_an_unknown_target_is_not_found_with_the_outline() {
    let doc = doc_of(PAGE);
    let p = problem(&doc, &[insert("No such heading", "x")]);
    assert_code(&p, OpProblemCode::NotFound);
    let titles: Vec<&str> = p.outline.iter().map(|o| o.text.as_str()).collect();
    assert_eq!(titles, vec!["Plan", "Open work", "Done", "Notes"]);
}

#[test]
fn insert_with_a_repeated_heading_is_ambiguous() {
    let doc = doc_of("# A\n\nx\n\n# A\n\ny");
    let p = problem(&doc, &[insert("A", "z")]);
    assert_code(&p, OpProblemCode::Ambiguous);
    assert_eq!(p.occurrences.len(), 2);
}

/// Two clients press Enter in one paragraph at the same moment: three blocks share the id.
fn drifted() -> (yrs::Doc, String, wrapt_doc_format::Base) {
    use yrs::{Text, Xml, XmlElementPrelim, XmlTextPrelim};
    let doc = doc_of("Lead.\n\nalpha beta\n\nTail.");
    let id = id_of(&doc, "paragraph", "alpha beta");
    let base = base_of(&doc);
    let (a, b) = (person(&doc, 101), person(&doc, 102));
    for (d, word) in [(&a, "beta"), (&b, "beta")] {
        let frag = d.get_or_insert_xml_fragment(FIELD);
        let mut txn = d.transact_mut();
        let yrs::types::xml::XmlOut::Element(orig) = frag.get(&txn, 1).unwrap() else {
            panic!()
        };
        let yrs::types::xml::XmlOut::Text(text) = orig.get(&txn, 0).unwrap() else {
            panic!()
        };
        text.remove_range(&mut txn, 5, 5); // " beta"
        let new = frag.insert(&mut txn, 2, XmlElementPrelim::empty("paragraph"));
        new.insert_attribute(&mut txn, "id", id.as_str());
        new.push_back(&mut txn, XmlTextPrelim::new(word));
    }
    sync(&a, &b);
    sync(&doc, &a);
    assert_eq!(md_of(&doc), "Lead.\n\nalpha\n\nbeta\n\nbeta\n\nTail.\n");
    (doc, id, base)
}

#[test]
fn insert_after_a_drifted_id_lands_after_the_block_the_base_index_names() {
    let (doc, id, base) = drifted();
    let ctx = OpsContext {
        base: Some(base),
        ..ctx()
    };
    let out =
        apply_ops(&doc, &[insert(&id, "Inserted.")], &ctx).expect("resolves through the base");
    apply_update(&doc, &out.update);
    assert_eq!(
        md_of(&doc),
        "Lead.\n\nalpha\n\nInserted.\n\nbeta\n\nbeta\n\nTail.\n"
    );
}

#[test]
fn a_duplicated_id_without_a_base_is_ambiguous() {
    let (doc, id, _) = drifted();
    let p = problem(&doc, &[insert(&id, "Inserted.")]);
    assert_code(&p, OpProblemCode::Ambiguous);
    assert_eq!(p.occurrences.len(), 3);
}

#[test]
fn insert_falls_back_to_type_and_text_hash_when_the_identity_is_gone() {
    // the base was projected from a document with other Yjs identities
    let doc = doc_of("Lead.\n\nalpha beta\n\nTail.");
    let base = {
        let other = doc_of("Lead.\n\nalpha beta\n\nTail.");
        let id = id_of(&other, "paragraph", "alpha beta");
        // the current block lost its id (e.g. regenerated by a split)
        let _ = id;
        base_of(&other)
    };
    let base_id = id_of(
        &doc_of("Lead.\n\nalpha beta\n\nTail."),
        "paragraph",
        "alpha beta",
    );
    let _ = base_id;
    let ids: Vec<String> = base
        .block_index
        .values()
        .filter_map(|i| i.id.clone())
        .collect();
    // pick the id of the base's second block: it does not exist in the current document
    let stale = ids[1].clone();
    assert!(!ids_md(&doc).contains(&stale));
    let ctx = OpsContext {
        base: Some(base),
        ..ctx()
    };
    let out = apply_ops(&doc, &[insert(&stale, "After alpha beta.")], &ctx).expect("hash match");
    apply_update(&doc, &out.update);
    assert_eq!(
        md_of(&doc),
        "Lead.\n\nalpha beta\n\nAfter alpha beta.\n\nTail.\n"
    );
}

#[test]
fn insert_with_an_id_nobody_has_is_not_found_with_the_outline() {
    let doc = doc_of(PAGE);
    let p = problem(&doc, &[insert("zzzzzzzzzz", "x")]);
    assert_code(&p, OpProblemCode::NotFound);
    assert_eq!(p.outline.len(), 4);
}

// ---------------------------------------------------------------- replace_section

#[test]
fn replace_section_keeps_the_heading_and_replaces_through_the_subsections() {
    let doc = doc_of(PAGE);
    let before = tops(&doc);
    run_ok(&doc, &[replace_section("Plan", "New intro.")]);
    assert_eq!(md_of(&doc), "# Plan\n\nNew intro.\n\n# Notes\n\nTail.\n");
    assert_eq!(tops(&doc)[0], before[0], "the heading was kept");
}

#[test]
fn replace_section_stops_at_the_next_heading_of_the_same_level() {
    let doc = doc_of(PAGE);
    run_ok(&doc, &[replace_section("Open work", "Second item.")]);
    assert_eq!(
        md_of(&doc),
        "# Plan\n\nIntro text here.\n\n## Open work\n\nSecond item.\n\n## Done\n\nShipped.\n\n# Notes\n\nTail.\n"
    );
}

#[test]
fn replace_section_with_a_heading_first_replaces_the_heading_too() {
    let doc = doc_of(PAGE);
    run_ok(
        &doc,
        &[replace_section("Done", "## Finished\n\nAll shipped.")],
    );
    assert!(
        md_of(&doc).contains("First item.\n\n## Finished\n\nAll shipped.\n\n# Notes"),
        "{}",
        md_of(&doc)
    );
}

#[test]
fn replace_section_by_heading_id_and_of_an_empty_section() {
    let doc = doc_of("# A\n\n# B\n\ntext");
    let id = id_of(&doc, "heading", "\"A\"");
    run_ok(&doc, &[replace_section(&id, "now has a body")]);
    assert_eq!(md_of(&doc), "# A\n\nnow has a body\n\n# B\n\ntext\n");
}

#[test]
fn replace_section_of_a_non_heading_id_is_not_found() {
    let doc = doc_of(PAGE);
    let id = id_of(&doc, "paragraph", "Tail.");
    assert_code(
        &problem(&doc, &[replace_section(&id, "x")]),
        OpProblemCode::NotFound,
    );
}

// ---------------------------------------------------------------- append

#[test]
fn append_adds_blocks_after_the_last_one() {
    let doc = doc_of(PAGE);
    let before = tops(&doc);
    let out = run_ok(&doc, &[append("## Appendix\n\n- one\n- two")]);
    assert!(md_of(&doc).ends_with("Tail.\n\n## Appendix\n\n- one\n- two\n"));
    assert_eq!(&tops(&doc)[..before.len()], &before[..]);
    assert_eq!(out.summary.inserted, 2);
    assert!(
        out.records
            .iter()
            .all(|r| r.kind == wrapt_doc_format::RecordKind::Inserted)
    );
}

#[test]
fn append_to_an_empty_document() {
    let doc = wrapt_doc_format::yjs::new_doc(Some(1));
    let _ = doc.get_or_insert_xml_fragment(FIELD);
    run_ok(&doc, &[append("First.")]);
    assert_eq!(md_of(&doc), "First.\n");
}

// ---------------------------------------------------------------- replace_all

#[test]
fn replace_all_merges_the_agents_changes_into_a_changed_page() {
    let doc = doc_of("# T\n\nOne.\n\nTwo.\n\nThree.");
    let base = base_of(&doc);
    let person = person(&doc, 55);
    // a person edits block three while the agent works on block one
    let theirs = run_as(&person, str_replace("Three.", "Three, edited."));
    sync(&doc, &person);
    assert!(theirs);
    let ctx = OpsContext {
        base: Some(base),
        ..ctx()
    };
    let out = apply_ops(
        &doc,
        &[replace_all("# T\n\nOne, revised.\n\nTwo.\n\nThree.")],
        &ctx,
    )
    .expect("merges");
    apply_update(&doc, &out.update);
    assert_eq!(
        md_of(&doc),
        "# T\n\nOne, revised.\n\nTwo.\n\nThree, edited.\n"
    );
}

fn run_as(doc: &yrs::Doc, op: Op) -> bool {
    let out = apply_ops(
        doc,
        &[op],
        &OpsContext {
            client_id: 55,
            ..ctx()
        },
    )
    .expect("person edit");
    apply_update(doc, &out.update);
    true
}

#[test]
fn replace_all_conflicts_when_both_sides_changed_a_block() {
    let doc = doc_of("# T\n\nOne.\n\nTwo.");
    let base = base_of(&doc);
    run_ok(&doc, &[str_replace("Two.", "Two, by a person.")]);
    let ctx = OpsContext {
        base: Some(base),
        ..ctx()
    };
    let Err(p) = apply_ops(
        &doc,
        &[replace_all("# T\n\nOne.\n\nTwo, by the agent.")],
        &ctx,
    ) else {
        panic!("expected a conflict")
    };
    assert_code(&p[0], OpProblemCode::Conflict);
    assert_eq!(p[0].current_markdown.as_deref(), Some("Two, by a person."));
}

#[test]
fn replace_all_is_refused_while_people_are_editing() {
    let doc = doc_of("One.\n\nTwo.");
    let ctx = OpsContext {
        base: Some(base_of(&doc)),
        people_active: true,
        ..ctx()
    };
    let Err(p) = apply_ops(&doc, &[replace_all("One.\n\nTwo!")], &ctx) else {
        panic!("expected a refusal")
    };
    assert_code(&p[0], OpProblemCode::Conflict);
    assert!(p[0].message.contains("str_replace"), "{}", p[0].message);
}

#[test]
fn replace_all_without_a_base_asks_to_re_read() {
    let doc = doc_of("One.");
    let p = problem(&doc, &[replace_all("Two.")]);
    assert_code(&p, OpProblemCode::Conflict);
    assert!(p.message.contains("re-read"), "{}", p.message);
}

#[test]
fn replace_all_with_an_unchanged_page_changes_nothing() {
    let doc = doc_of("One.\n\nTwo.");
    let ctx = OpsContext {
        base: Some(base_of(&doc)),
        ..ctx()
    };
    let out = apply_ops(&doc, &[replace_all("One.\n\nTwo.")], &ctx).expect("ok");
    assert!(out.update.is_empty());
}

#[test]
fn replace_all_deletes_and_adds_blocks_and_edits_changed_ones_in_place() {
    let doc = doc_of("# T\n\nOne.\n\nTwo.\n\nThree.");
    let before = tops(&doc);
    let ctx = OpsContext {
        base: Some(base_of(&doc)),
        ..ctx()
    };
    let out = apply_ops(
        &doc,
        &[replace_all("# T\n\nOne, changed.\n\nThree.\n\nFour.")],
        &ctx,
    )
    .expect("ok");
    apply_update(&doc, &out.update);
    assert_eq!(md_of(&doc), "# T\n\nOne, changed.\n\nThree.\n\nFour.\n");
    let after = tops(&doc);
    assert_eq!(after[1].0, before[1].0, "One. was edited in place");
    assert_eq!(after[2].0, before[3].0, "Three. kept its element");
}

// ---------------------------------------------------------------- limits

#[test]
fn more_than_twenty_operations_are_refused() {
    let doc = doc_of("a");
    let ops: Vec<Op> = (0..21).map(|_| append("x")).collect();
    let p = run(&doc, &ops).unwrap_err();
    assert_code(&p[0], OpProblemCode::TooLarge);
    assert!(run(&doc, &ops[..20]).is_ok());
}

#[test]
fn a_failing_operation_rejects_the_whole_call_and_touches_nothing() {
    let doc = doc_of("alpha\n\nbeta");
    let before = md_of(&doc);
    let state = wrapt_doc_format::yjs::encode_state(&doc);
    let ops = [
        str_replace("alpha", "ALPHA"),
        append("added"),
        str_replace("missing text", "x"),
        append("never"),
    ];
    let p = run(&doc, &ops).unwrap_err();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].index, 2);
    assert_code(&p[0], OpProblemCode::NotFound);
    assert_eq!(md_of(&doc), before);
    assert_eq!(wrapt_doc_format::yjs::encode_state(&doc), state);
}

#[test]
fn operations_apply_in_order_and_each_sees_the_earlier_ones() {
    let doc = doc_of("# alpha");
    run_ok(&doc, &[append("beta"), str_replace("beta", "gamma")]);
    assert_eq!(md_of(&doc), "# alpha\n\ngamma\n");
    run_ok(&doc, &[append("one"), insert("alpha", "after alpha")]);
    assert_eq!(md_of(&doc), "# alpha\n\ngamma\n\none\n\nafter alpha\n");
}

#[test]
fn twenty_operations_are_applied_as_one_change() {
    let doc = doc_of("start");
    let ops: Vec<Op> = (0..20).map(|i| append(&format!("para {i}"))).collect();
    let out = run_ok(&doc, &ops);
    assert_eq!(out.summary.inserted, 20);
    assert!(md_of(&doc).ends_with("para 19\n"));
}

#[test]
fn an_operation_above_200_kb_is_too_large() {
    let doc = doc_of("a");
    let big = "x".repeat(200 * 1024 + 1);
    let p = run(&doc, &[append(&big)]).unwrap_err();
    assert_code(&p[0], OpProblemCode::TooLarge);
    assert_eq!(p[0].index, 0);
    let p = run(&doc, &[append("fine"), str_replace("a", &big)]).unwrap_err();
    assert_eq!(p[0].index, 1);
    assert_code(&p[0], OpProblemCode::TooLarge);
    // exactly 200 KB of Markdown is fine
    let ok = "y".repeat(200 * 1024);
    assert!(run(&doc, &[append(&ok)]).is_ok());
}

#[test]
fn the_document_given_is_never_modified() {
    let doc = doc_of("alpha");
    let state = wrapt_doc_format::yjs::encode_state(&doc);
    let out = run(&doc, &[append("beta")]).expect("ok");
    assert!(!out.update.is_empty());
    assert_eq!(wrapt_doc_format::yjs::encode_state(&doc), state);
    let _ = read_doc(&doc);
}

#[test]
fn ops_deserialize_from_the_tool_json() {
    let ops: Vec<Op> = serde_json::from_str(
        r#"[{"op":"str_replace","old":"a","new":"b"},
            {"op":"insert","after":"Open work","markdown":"- x"},
            {"op":"replace_section","heading":"H","markdown":"m"},
            {"op":"append","markdown":"z"},
            {"op":"replace_all","markdown":"all","base_version":12}]"#,
    )
    .expect("parses");
    assert_eq!(ops.len(), 5);
    assert_eq!(ops[4].name(), "replace_all");
    assert!(serde_json::from_str::<Op>(r#"{"op":"nope"}"#).is_err());
}
