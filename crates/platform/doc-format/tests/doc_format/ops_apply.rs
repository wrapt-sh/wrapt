//! The operation engine, Group G2: applying operations as minimal, in-place Yjs changes (plan
//! D12 steps 1 to 4).

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use serde_json::json;
use wrapt_doc_format::yjs::read_doc;
use wrapt_doc_format::{Node, OpProblemCode, canonicalize, parse, serialize, validate};

use super::docgen::{Rng, generate_doc};
use super::opsutil::*;

fn find<'a>(node: &'a Node, ty: &str) -> Option<&'a Node> {
    if node.r#type == ty {
        return Some(node);
    }
    node.content.iter().find_map(|c| find(c, ty))
}

fn texts(doc: &yrs::Doc) -> Vec<(String, Vec<String>)> {
    fn walk(n: &Node, out: &mut Vec<(String, Vec<String>)>) {
        if let Some(t) = &n.text {
            out.push((
                t.clone(),
                n.marks.iter().map(|m| m.r#type.clone()).collect(),
            ));
        }
        for c in &n.content {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    walk(&read_doc(doc), &mut out);
    out
}

// ---------------------------------------------------------------- no-ops

#[test]
fn str_replace_of_a_unique_substring_with_itself_makes_no_update() {
    let mut tried = 0;
    for seed in 0..400u32 {
        let node = canonicalize(&generate_doc(&mut Rng::new(seed)));
        let doc = doc_of_node(&node, 1);
        let md = md_of(&doc);
        let lines: Vec<&str> = md.lines().filter(|l| l.chars().count() >= 4).collect();
        if lines.is_empty() {
            continue;
        }
        let line = lines[seed as usize % lines.len()];
        let chars: Vec<char> = line.chars().collect();
        let start = (seed as usize * 7) % (chars.len() - 2);
        let len = 2 + (seed as usize * 3) % (chars.len() - start - 1).max(1);
        let sub: String = chars[start..(start + len).min(chars.len())]
            .iter()
            .collect();
        if overlapping(&md, &sub) != 1 || sub.contains("<!-- id:") {
            continue;
        }
        tried += 1;
        match run(&doc, &[str_replace(&sub, &sub)]) {
            Ok(out) => assert!(out.update.is_empty(), "seed {seed}: update for {sub:?}"),
            Err(p) => panic!("seed {seed}: {p:?} for {sub:?}\n{md}"),
        }
    }
    assert!(tried > 150, "only {tried} documents were usable");
}

// ---------------------------------------------------------------- in place

#[test]
fn a_changed_paragraph_keeps_its_element_id_marks_and_unknown_attributes() {
    let para = Node::with_content(
        "paragraph",
        vec![
            Node::text("Hello "),
            Node::text("bold word").marked(vec![wrapt_doc_format::Mark::new("bold"), {
                let mut m = wrapt_doc_format::Mark::new("textStyle");
                m.attrs.insert("color".into(), json!("red"));
                m
            }]),
            Node::text(" end"),
        ],
    );
    let other = parse("Other paragraph.").content[0].clone();
    let doc = doc_of_raw(&Node::with_content("doc", vec![para, other]), 1);
    let before = tops(&doc);
    let out = run_ok(&doc, &[str_replace("Hello ", "Howdy ")]);
    assert_eq!(tops(&doc), before, "elements and ids are unchanged");
    assert_eq!(md_of(&doc), "Howdy **bold word** end\n\nOther paragraph.\n");
    let marks = texts(&doc);
    let bold = marks.iter().find(|(t, _)| t == "bold word").expect("run");
    assert!(bold.1.contains(&"bold".to_owned()) && bold.1.contains(&"textStyle".to_owned()));
    assert!(
        read_doc(&doc)
            .to_json()
            .unwrap()
            .contains(r##""color":"red""##)
    );
    assert_eq!(out.summary.changed, 1);
}

#[test]
fn a_persons_concurrent_insertion_into_the_changed_paragraph_stays_visible() {
    let doc = doc_of("alpha beta gamma\n\nOther.");
    let before = tops(&doc);
    let human = person(&doc, 501);
    type_in(&human, 0, 0, "XX");
    type_in(&human, 0, 18, "YY"); // after "XX" + the 16 characters
    let out = run(&doc, &[str_replace("beta", "BETA")]).expect("ok");
    apply_update(&doc, &out.update);
    sync(&doc, &human);
    assert_eq!(md_of(&doc), "XXalpha BETA gammaYY\n\nOther.\n");
    assert_eq!(md_of(&human), md_of(&doc));
    assert_eq!(tops(&doc)[1], before[1], "a different block never changes");
    assert_eq!(tops(&doc)[0], before[0]);
}

#[test]
fn a_persons_insertion_inside_a_replaced_word_survives() {
    let doc = doc_of("alpha beta gamma");
    let human = person(&doc, 501);
    type_in(&human, 0, 8, "Q"); // be|ta
    let out = run(&doc, &[str_replace("beta", "zeta")]).expect("ok");
    apply_update(&doc, &out.update);
    sync(&doc, &human);
    assert!(md_of(&doc).contains('Q'), "{}", md_of(&doc));
}

#[test]
fn a_list_item_text_change_keeps_the_list_and_item_elements() {
    let doc = doc_of("- one\n- two\n- three");
    let list_before = read_doc(&doc);
    let (list, items) = (
        list_before.content[0].yid,
        list_before.content[0]
            .content
            .iter()
            .map(|i| (i.yid, i.content[0].yid))
            .collect::<Vec<_>>(),
    );
    let out = run_ok(&doc, &[str_replace("two", "2 (two)")]);
    assert_eq!(md_of(&doc), "- one\n- 2 (two)\n- three\n");
    let after = read_doc(&doc);
    assert_eq!(after.content[0].yid, list);
    let now: Vec<_> = after.content[0]
        .content
        .iter()
        .map(|i| (i.yid, i.content[0].yid))
        .collect();
    assert_eq!(now, items);
    assert_eq!(out.summary.changed, 1);
    assert_eq!(out.summary.inserted + out.summary.deleted, 0);
}

#[test]
fn unaligned_blocks_are_inserted_with_fresh_ids_and_deleted() {
    let doc = doc_of("One.\n\nTwo.\n\nThree.");
    let before = tops(&doc);
    let out = run_ok(&doc, &[str_replace("Two.", "Two.\n\nTwo and a half.")]);
    let after = tops(&doc);
    assert_eq!(md_of(&doc), "One.\n\nTwo.\n\nTwo and a half.\n\nThree.\n");
    assert_eq!(after.len(), 4);
    assert_eq!(after[0], before[0]);
    assert_eq!(after[1], before[1]);
    assert_eq!(after[3], before[2]);
    let fresh = after[2].1.clone().expect("a fresh id");
    assert!(
        before
            .iter()
            .all(|b| b.1.as_deref() != Some(fresh.as_str()))
    );
    assert_eq!(fresh.len(), 10);
    assert_eq!(out.summary.inserted, 1);

    let out = run_ok(&doc, &[str_replace("Two and a half.\n\n", "")]);
    assert_eq!(md_of(&doc), "One.\n\nTwo.\n\nThree.\n");
    assert_eq!(out.summary.deleted, 1);
}

// ---------------------------------------------------------------- marks

#[test]
fn adding_bold_is_a_format_and_no_text_change() {
    let doc = doc_of("a word b");
    let human = person(&doc, 501);
    type_in(&human, 0, 4, "X"); // "a wo|rd b"
    let out = run(&doc, &[str_replace("word", "**word**")]).expect("ok");
    let (inserted, deleted) = update_stats(&out.update);
    assert_eq!(deleted, 0);
    assert!(inserted <= 2, "only the two format markers, got {inserted}");
    apply_update(&doc, &out.update);
    sync(&doc, &human);
    assert_eq!(md_of(&doc), "a **woXrd** b\n");
}

#[test]
fn removing_bold_is_a_format_and_no_text_change() {
    let doc = doc_of("a **word** b");
    let human = person(&doc, 501);
    type_in(&human, 0, 4, "X"); // "a wo|rd b"
    let out = run(&doc, &[str_replace("**word**", "word")]).expect("ok");
    let (inserted, deleted) = update_stats(&out.update);
    assert!(
        inserted <= 2 && deleted <= 2,
        "{inserted} inserted, {deleted} deleted"
    );
    apply_update(&doc, &out.update);
    sync(&doc, &human);
    assert_eq!(md_of(&doc), "a woXrd b\n");
}

#[test]
fn changing_a_link_href_changes_only_the_href() {
    let doc = doc_of("see [the text](https://a.example) now");
    let human = person(&doc, 501);
    type_in(&human, 0, 8, "Q"); // "see the" + Q + "text"
    let out = run(
        &doc,
        &[str_replace("(https://a.example)", "(https://b.example)")],
    )
    .expect("ok");
    let (inserted, deleted) = update_stats(&out.update);
    assert!(
        inserted <= 2 && deleted <= 2,
        "{inserted} inserted, {deleted} deleted"
    );
    apply_update(&doc, &out.update);
    sync(&doc, &human);
    assert_eq!(md_of(&doc), "see [the Qtext](https://b.example) now\n");
}

#[test]
fn a_mark_attribute_markdown_cannot_express_survives_a_format_change() {
    let mut style = wrapt_doc_format::Mark::new("textStyle");
    style.attrs.insert("color".into(), json!("red"));
    let mut link = wrapt_doc_format::Mark::link("https://a.example");
    link.attrs.insert("target".into(), json!("_blank"));
    let para = Node::with_content(
        "paragraph",
        vec![
            Node::text("a "),
            Node::text("word").marked(vec![style]),
            Node::text(" and "),
            Node::text("site").marked(vec![link]),
        ],
    );
    let doc = doc_of_raw(&Node::with_content("doc", vec![para]), 1);
    run_ok(&doc, &[str_replace("word", "**word**")]);
    run_ok(
        &doc,
        &[str_replace("(https://a.example)", "(https://b.example)")],
    );
    let json = read_doc(&doc).to_json().unwrap();
    assert!(json.contains(r#""color":"red""#), "{json}");
    assert!(json.contains(r#""bold""#), "{json}");
    assert!(json.contains(r#""href":"https://b.example""#), "{json}");
    assert!(json.contains(r#""target":"_blank""#), "{json}");
}

#[test]
fn a_cut_through_bold_reparses_at_block_level_and_stays_valid() {
    let doc = doc_of("plain **bold text** tail");
    run_ok(&doc, &[str_replace("ld text** ta", "il")]);
    validate(&read_doc(&doc)).expect("valid document");
    let md = md_of(&doc);
    let expected = parse("plain **boilil").content[0].clone();
    let got = canonicalize(&read_doc(&doc)).content[0].clone();
    assert!(expected.json_eq(&strip_ids(&got)), "{md}");
}

fn strip_ids(n: &Node) -> Node {
    let mut out = n.clone();
    out.attrs.remove("id");
    out.content = n.content.iter().map(strip_ids).collect();
    out
}

// ---------------------------------------------------------------- inline atoms

#[test]
fn a_chip_change_keeps_the_element_and_sets_the_new_ref() {
    let doc = doc_of("See [[T-205]] now");
    let chip = find(&read_doc(&doc), "entityRef").unwrap().yid;
    run_ok(&doc, &[str_replace("[[T-205]]", "[[T-206]]")]);
    let node = read_doc(&doc);
    let after = find(&node, "entityRef").unwrap();
    assert_eq!(after.yid, chip);
    assert_eq!(after.str_attr("ref"), Some("T-206"));
    assert_eq!(md_of(&doc), "See [[T-206]] now\n");
}

#[test]
fn removing_a_chip_keeps_the_text_around_it() {
    let doc = doc_of("See [[T-205]] now");
    run_ok(&doc, &[str_replace("[[T-205]] ", "")]);
    assert_eq!(md_of(&doc), "See now\n");
    assert!(find(&read_doc(&doc), "entityRef").is_none());
}

#[test]
fn typing_before_and_after_a_chip_survives_a_change_to_the_chip() {
    let doc = doc_of("See [[T-205]] now");
    let human = person(&doc, 501);
    type_in(&human, 0, 0, "<<");
    let end = {
        // the last text child is " now": append at its end (offset 4)
        use yrs::types::xml::XmlOut;
        use yrs::{Text, XmlFragment};
        let fragment = human.get_or_insert_xml_fragment(wrapt_doc_format::yjs::FIELD);
        let mut txn = yrs::Transact::transact_mut(&human);
        let Some(XmlOut::Element(p)) = fragment.get(&txn, 0) else {
            panic!()
        };
        let Some(XmlOut::Text(t)) = p.get(&txn, 2) else {
            panic!()
        };
        let len = t.len(&txn);
        t.insert(&mut txn, len, ">>");
        len
    };
    assert_eq!(end, 4);
    let out = run(&doc, &[str_replace("[[T-205]]", "[[T-206]]")]).expect("ok");
    apply_update(&doc, &out.update);
    sync(&doc, &human);
    assert_eq!(md_of(&doc), "<\\<See [[T-206]] now>>\n");
}

#[test]
fn a_new_chip_mention_or_break_inside_existing_text_is_refused() {
    for (old, new, what) in [
        ("beta", "[[T-9]] beta", "chip"),
        ("beta", "@ann beta", "mention"),
        ("alpha ", "alpha\\\n", "line break"),
    ] {
        let doc = doc_of("alpha beta gamma");
        let state = wrapt_doc_format::yjs::encode_state(&doc);
        let p = problem(&doc, &[str_replace(old, new)]);
        assert_code(&p, OpProblemCode::UnsupportedInline);
        assert!(p.message.contains(what), "{what}: {}", p.message);
        assert_eq!(p.index, 0);
        assert_eq!(wrapt_doc_format::yjs::encode_state(&doc), state);
    }
}

#[test]
fn a_refused_atom_rejects_the_whole_call() {
    let doc = doc_of("alpha beta gamma\n\nOther.");
    let p = run(
        &doc,
        &[
            str_replace("Other.", "Changed."),
            str_replace("beta", "[[T-9]] beta"),
        ],
    )
    .unwrap_err();
    assert_eq!(p[0].index, 1);
    assert_code(&p[0], OpProblemCode::UnsupportedInline);
}

#[test]
fn the_same_atoms_at_a_runs_start_or_end_after_another_atom_or_in_a_new_paragraph_apply() {
    let doc = doc_of("alpha beta");
    run_ok(&doc, &[str_replace("alpha beta", "[[T-9]] alpha beta")]);
    assert_eq!(md_of(&doc), "[[T-9]] alpha beta\n");
    run_ok(&doc, &[str_replace("alpha beta", "alpha beta @ann")]);
    assert_eq!(md_of(&doc), "[[T-9]] alpha beta @ann\n");
    run_ok(&doc, &[str_replace("[[T-9]]", "[[T-9]][[T-10]]")]);
    assert_eq!(md_of(&doc), "[[T-9]][[T-10]] alpha beta @ann\n");
    run_ok(&doc, &[append("New line [[T-11]] with a chip inside")]);
    assert!(md_of(&doc).ends_with("\n\nNew line [[T-11]] with a chip inside\n"));
    validate(&read_doc(&doc)).expect("valid");
}

#[test]
fn an_atom_after_an_existing_atom_in_the_middle_of_a_paragraph_applies() {
    let doc = doc_of("See [[T-205]] now");
    run_ok(
        &doc,
        &[str_replace("[[T-205]]", "[[T-205]] @ann [[T-300]]")],
    );
    assert_eq!(md_of(&doc), "See [[T-205]] @ann [[T-300]] now\n");
}

#[test]
fn text_replacing_a_whole_paragraph_with_a_chip_applies() {
    let doc = doc_of("plain");
    run_ok(&doc, &[str_replace("plain", "[[T-1]]")]);
    assert_eq!(md_of(&doc), "[[T-1]]\n");
}

// ---------------------------------------------------------------- attributes

#[test]
fn block_attributes_change_in_place() {
    let doc = doc_of("- [ ] todo\n\n## Title\n\n```js\nlet x;\n```");
    let before = read_doc(&doc);
    run_ok(&doc, &[str_replace("- [ ] todo", "- [x] todo")]);
    run_ok(&doc, &[str_replace("## Title", "### Title")]);
    run_ok(&doc, &[str_replace("```js", "```ts")]);
    assert_eq!(
        md_of(&doc),
        "- [x] todo\n\n### Title\n\n```ts\nlet x;\n```\n"
    );
    let after = read_doc(&doc);
    for i in 0..3 {
        assert_eq!(after.content[i].yid, before.content[i].yid, "block {i}");
    }
    assert_eq!(
        after.content[0].content[0].yid,
        before.content[0].content[0].yid
    );
    // the language can also be removed
    run_ok(&doc, &[str_replace("```ts", "```")]);
    assert_eq!(read_doc(&doc).content[2].yid, before.content[2].yid);
    assert!(md_of(&doc).ends_with("```\nlet x;\n```\n"));
}

// ---------------------------------------------------------------- placeholders

fn doc_with_unknown() -> yrs::Doc {
    let weird =
        Node::with_content("weirdWidget", vec![Node::text("secret")]).attr("id", "wid0000001");
    let inline_para = Node::with_content(
        "paragraph",
        vec![
            Node::text("before "),
            Node::new("inlineWidget").attr("x", 1),
            Node::text(" after"),
        ],
    );
    let n = Node::with_content(
        "doc",
        vec![
            parse("Intro.").content[0].clone(),
            weird,
            inline_para,
            parse("Outro.").content[0].clone(),
        ],
    );
    doc_of_node(&n, 1)
}

#[test]
fn placeholders_are_kept_and_untouched_text_around_them_can_change() {
    let doc = doc_with_unknown();
    let md = md_of(&doc);
    assert!(
        md.contains("<!-- harness:block id=wid0000001 type=weirdWidget -->"),
        "{md}"
    );
    assert!(
        md.contains("<!-- harness:inline type=inlineWidget -->"),
        "{md}"
    );
    run_ok(&doc, &[str_replace("Intro.", "Introduction.")]);
    run_ok(&doc, &[str_replace("before ", "prior ")]);
    run_ok(&doc, &[str_replace("Outro.", "Epilogue.")]);
    let md = md_of(&doc);
    assert!(md.contains("Introduction.") && md.contains("prior") && md.contains("Epilogue."));
    assert!(find(&read_doc(&doc), "weirdWidget").is_some());
    assert!(find(&read_doc(&doc), "inlineWidget").is_some());
}

#[test]
fn deleting_or_changing_a_placeholder_is_read_only_block() {
    let doc = doc_with_unknown();
    let line = "<!-- harness:block id=wid0000001 type=weirdWidget -->";
    for op in [
        str_replace(&format!("{line}\n\n"), ""),
        str_replace(line, "<!-- harness:block id=other type=weirdWidget -->"),
        str_replace(line, "gone"),
        str_replace(
            "before <!-- harness:inline type=inlineWidget --> after",
            "before after",
        ),
        replace_section("Nothing", "x"),
    ] {
        let res = run(&doc, std::slice::from_ref(&op));
        match op {
            wrapt_doc_format::Op::ReplaceSection { .. } => {
                assert_code(&res.unwrap_err()[0], OpProblemCode::NotFound);
            }
            _ => assert_code(&res.unwrap_err()[0], OpProblemCode::ReadOnlyBlock),
        }
    }
    // an invented placeholder has nothing to stand for
    let p = problem(
        &doc,
        &[append("<!-- harness:block id=nope type=weirdWidget -->")],
    );
    assert_code(&p, OpProblemCode::ReadOnlyBlock);
}

// ---------------------------------------------------------------- duplicate ids

#[test]
fn duplicate_ids_are_both_edited_by_one_call_and_recorded_by_identity() {
    use yrs::{Xml, XmlElementPrelim, XmlFragment, XmlTextPrelim};
    let doc = doc_of("same one\n\nsame two");
    // give both blocks one public id, as concurrent splits do
    {
        let fragment = doc.get_or_insert_xml_fragment(wrapt_doc_format::yjs::FIELD);
        let mut txn = yrs::Transact::transact_mut(&doc);
        for i in 0..2 {
            let yrs::types::xml::XmlOut::Element(el) = fragment.get(&txn, i).unwrap() else {
                panic!()
            };
            el.insert_attribute(&mut txn, "id", "dupdupdup0");
        }
        let _ = (XmlElementPrelim::empty("p"), XmlTextPrelim::new("x"));
    }
    let t = tops(&doc);
    assert_eq!(t[0].1, t[1].1);
    let out = run_ok(
        &doc,
        &[
            str_replace("same one", "first"),
            str_replace("same two", "second"),
        ],
    );
    assert_eq!(md_of(&doc), "first\n\nsecond\n");
    assert_eq!(out.records.len(), 2);
    let yids: Vec<_> = out.records.iter().map(|r| r.yid).collect();
    assert_eq!(yids, vec![t[0].0, t[1].0]);
    assert_ne!(yids[0], yids[1]);
}

// ---------------------------------------------------------------- the round-trip guard

#[test]
fn a_block_whose_markdown_does_not_read_back_keeps_its_formatting() {
    // seed 734: comrak and marked read the emphasis runs of the heading differently
    let node = canonicalize(&generate_doc(&mut Rng::new(734)));
    let doc = doc_of_node(&node, 1);
    let marks_of = |doc: &yrs::Doc, needle: &str| -> Vec<String> {
        texts(doc)
            .into_iter()
            .find(|(t, _)| t.contains(needle))
            .map(|(_, m)| m)
            .unwrap_or_default()
    };
    let bold_italic = marks_of(&doc, "beta");
    assert_eq!(bold_italic, vec!["bold", "italic"]);
    let md = md_of(&doc);
    assert!(md.contains("Zed foo-bar"), "{md}");
    run_ok(&doc, &[str_replace("Zed foo-bar", "Zed foo-baz")]);
    // the retained characters keep exactly the marks they had
    assert_eq!(marks_of(&doc, "naïve"), vec!["bold", "italic"]);
    assert!(
        texts(&doc)
            .iter()
            .any(|(t, m)| t.contains("Zed") && m == &vec!["bold".to_owned()])
    );
    assert!(
        texts(&doc)
            .iter()
            .any(|(t, m)| t.starts_with("7 ") && m == &vec!["italic".to_owned()])
    );
    validate(&read_doc(&doc)).expect("valid");
}

// ---------------------------------------------------------------- the oracle

fn strip_all(n: &Node) -> Node {
    let mut out = n.clone();
    for key in ["id", "width", "size", "colwidth"] {
        out.attrs.remove(key);
    }
    out.yid = None;
    if matches!(n.r#type.as_str(), "entityRef" | "mention") {
        // y-tiptap cannot store the marks of inline atoms
        out.marks.clear();
    }
    out.content = n.content.iter().map(strip_all).collect();
    out
}

pub fn overlapping(md: &str, needle: &str) -> usize {
    (0..md.len())
        .filter(|i| md.is_char_boundary(*i) && md[*i..].starts_with(needle))
        .count()
}

/// A random textual edit of a unique stretch of a random document, as an agent would make.
pub fn random_edit(seed: u32, md: &str) -> Option<(String, String)> {
    let mut rng = Rng::new(seed.wrapping_mul(2_654_435_761) ^ 0x9e37);
    let lines: Vec<&str> = md.lines().filter(|l| l.chars().count() >= 6).collect();
    if lines.is_empty() {
        return None;
    }
    let line = lines[(rng.next() * lines.len() as f64) as usize % lines.len()];
    let chars: Vec<char> = line.chars().collect();
    let start = (rng.next() * (chars.len() - 3) as f64) as usize;
    let len = 3 + (rng.next() * (chars.len() - start - 3).max(1) as f64) as usize;
    let old: String = chars[start..(start + len).min(chars.len())]
        .iter()
        .collect();
    if overlapping(md, &old) != 1
        || old.contains("<!-- id:")
        || old.contains("wrapt:")
        || old.contains(concat!("harn", "ess:"))
    {
        return None;
    }
    let new = match (rng.next() * 5.0) as u32 {
        0 => old.to_uppercase(),
        1 => format!("{old} extra words"),
        2 => String::new(),
        3 => old.chars().rev().collect(),
        _ => format!("**{}**", old.trim()),
    };
    Some((old, new))
}

/// What an edit must produce: the blocks around the edit as they were, and the parse of the new
/// slice for the blocks it touches (the engine's contract; parsing the whole replaced page would
/// let a stray fence or tag swallow the blocks that follow). `None` when the touched blocks do not
/// read back from their own Markdown (a parser quirk such as a trailing empty list item), where
/// no oracle applies.
fn expected_blocks(before: &Node, md: &str, old: &str, new: &str) -> Option<Vec<Node>> {
    let canon = canonicalize(before);
    let rendered = serialize(&canon, &wrapt_doc_format::SerializeOptions::default());
    let tops: Vec<_> = rendered
        .blocks
        .iter()
        .filter(|b| b.path.len() == 1)
        .map(|b| b.range.clone())
        .collect();
    let s = md.find(old).expect("old occurs");
    let e = s + old.len();
    let first = tops.iter().position(|r| r.end > s);
    let last = tops.iter().rposition(|r| r.start < e);
    let (a, b) = match (first, last) {
        (Some(f), Some(l)) if f <= l => (f, l),
        (Some(f), Some(l)) => (l, f),
        (Some(i), None) | (None, Some(i)) => (i, i),
        (None, None) => unreachable!(),
    };
    let (s2, e2) = (s.max(tops[a].start), e.min(tops[b].end));
    let slice = format!("{}{}{}", &md[tops[a].start..s2], new, &md[e2..tops[b].end]);
    let own = Node::with_content("doc", parse(&md[tops[a].start..tops[b].end]).content);
    let orig = Node::with_content("doc", canon.content[a..=b].to_vec());
    if !strip_all(&own).json_eq(&strip_all(&orig)) {
        return None;
    }
    let mut out: Vec<Node> = canon.content[..a].to_vec();
    if !slice.trim().is_empty() {
        out.extend(parse(&slice).content);
    }
    out.extend_from_slice(&canon.content[b + 1..]);
    Some(out)
}

fn has_marked_atom(n: &Node) -> bool {
    (matches!(n.r#type.as_str(), "entityRef" | "mention") && !n.marks.is_empty())
        || n.content.iter().any(has_marked_atom)
}

#[test]
fn random_edits_give_the_blocks_the_new_slice_parses_to() {
    oracle(false);
}

#[test]
fn random_edits_on_pages_with_empty_paragraphs_give_the_same_blocks() {
    oracle(true);
}

/// A document with an empty paragraph after every second block and at the end, as the editor's
/// trailing node and people's habits leave them.
fn with_empties(node: &Node) -> Node {
    let mut out = Vec::new();
    for (i, b) in node.content.iter().enumerate() {
        out.push(b.clone());
        if i % 2 == 0 {
            out.push(Node::new("paragraph"));
        }
    }
    out.push(Node::new("paragraph"));
    Node::with_content("doc", out)
}

fn count_empties(doc: &yrs::Doc) -> usize {
    read_doc(doc)
        .content
        .iter()
        .filter(|n| n.r#type == "paragraph" && n.content.is_empty())
        .count()
}

fn oracle(empties: bool) {
    let (mut checked, mut diverged, mut refused) = (0, Vec::new(), 0);
    let mut report = String::new();
    for seed in 0..800u32 {
        let node = canonicalize(&generate_doc(&mut Rng::new(seed)));
        let doc = if empties {
            doc_of_raw(&with_empties(&node), 1)
        } else {
            doc_of_node(&node, 1)
        };
        let md = md_of(&doc);
        let Some((old, new)) = random_edit(seed, &md) else {
            continue;
        };
        let before = read_doc(&doc);
        let empties_before = count_empties(&doc);
        if old == new {
            continue;
        }
        let out = match run(&doc, &[str_replace(&old, &new)]) {
            Ok(o) => o,
            Err(p) => {
                assert!(
                    matches!(
                        p[0].code,
                        OpProblemCode::UnsupportedInline | OpProblemCode::ReadOnlyBlock
                    ),
                    "seed {seed}: {p:?}\nold {old:?} new {new:?}\n{md}"
                );
                refused += 1;
                continue;
            }
        };
        if !out.update.is_empty() {
            apply_update(&doc, &out.update);
        }
        let after = read_doc(&doc);
        validate(&after)
            .unwrap_or_else(|e| panic!("seed {seed}: invalid {e:?}\n{old:?} -> {new:?}\n{md}"));
        assert!(
            count_empties(&doc) >= empties_before,
            "seed {seed}: an empty paragraph was deleted"
        );
        let Some(want) = expected_blocks(&before, &md, &old, &new) else {
            continue;
        };
        let want = Node::with_content("doc", want);
        if has_marked_atom(&want) {
            // Yjs cannot store the marks of a chip or mention, so the stored page canonicalizes
            // (and so serializes) differently from the parsed one
            continue;
        }
        checked += 1;
        if !strip_all(&canonicalize(&after)).json_eq(&strip_all(&canonicalize(&want))) {
            diverged.push(seed);
            report.push_str(&format!(
                "=== seed {seed}\nold {old:?}\nnew {new:?}\n--- md\n{md}\n--- got\n{}\n--- want\n{}\n",
                md_of(&doc),
                serialize(&want, &wrapt_doc_format::SerializeOptions::default()).markdown
            ));
        }
    }
    assert!(checked > 300);
    assert!(diverged.is_empty(), "diverged: {diverged:?}\n{report}");
    assert!(refused < 20, "{refused} edits refused");
}

// ---------------------------------------------------------------- containers and special text

fn yids_of(doc: &yrs::Doc) -> Vec<wrapt_doc_format::YId> {
    fn walk(n: &Node, out: &mut Vec<wrapt_doc_format::YId>) {
        out.extend(n.yid);
        for c in &n.content {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    walk(&read_doc(doc), &mut out);
    out
}

#[test]
fn edits_inside_containers_keep_every_element() {
    let page = "> quoted text\n\n> [!NOTE]\n> callout text\n\n<details>\n<summary>Summary</summary>\n\nhidden text\n\n</details>\n\n| a | b |\n| --- | --- |\n| cell one | cell two |\n\n```rust\nlet x = 1;\n```";
    for (old, new) in [
        ("quoted text", "quoted words"),
        ("callout text", "callout words"),
        ("hidden text", "hidden words"),
        ("Summary", "Overview"),
        ("cell two", "cell 2"),
        ("let x = 1;", "let x = 2;"),
    ] {
        let doc = doc_of(page);
        let before = yids_of(&doc);
        let out = run_ok(&doc, &[str_replace(old, new)]);
        assert!(md_of(&doc).contains(new), "{old}: {}", md_of(&doc));
        assert_eq!(yids_of(&doc), before, "{old}: an element was replaced");
        assert_eq!(out.summary.inserted + out.summary.deleted, 0, "{old}");
    }
}

#[test]
fn a_line_break_and_emoji_text_edit_in_place_with_utf16_offsets() {
    let doc = doc_of("😀 first line\\\nsecond 日本語 line");
    let before = yids_of(&doc);
    let human = person(&doc, 501);
    type_in(&human, 0, 3, "Z"); // after "😀 " (3 UTF-16 units)
    let out = run(&doc, &[str_replace("日本語", "にほんご")]).expect("ok");
    apply_update(&doc, &out.update);
    sync(&doc, &human);
    assert_eq!(md_of(&doc), "😀 Zfirst line\\\nsecond にほんご line\n");
    assert_eq!(
        yids_of(&doc).len(),
        before.len(),
        "the line break element is kept"
    );
    assert!(before.iter().all(|y| yids_of(&doc).contains(y)));
}

#[test]
fn the_update_is_authored_by_the_agents_client() {
    use yrs::{ReadTxn, Transact};
    let doc = doc_of("alpha\n\nbeta");
    let out = run(&doc, &[str_replace("alpha", "ALPHA"), append("gamma")]).expect("ok");
    let other = person(&doc, 9);
    let before = other.transact().state_vector();
    apply_update(&other, &out.update);
    let after = other.transact().state_vector();
    let agent = yrs::ClientID::new(AGENT);
    assert!(after.get(&agent) > before.get(&agent));
    // nobody else's clock moved
    assert_eq!(
        after.get(&yrs::ClientID::new(1)),
        before.get(&yrs::ClientID::new(1))
    );
}

#[test]
fn replace_all_keeps_placeholders_and_refuses_to_drop_them() {
    let doc = doc_with_unknown();
    let ctx = wrapt_doc_format::OpsContext {
        base: Some(base_of(&doc)),
        ..ctx()
    };
    let base_md = base_of(&doc).markdown;
    let edited = base_md.replace("Intro.", "Introduction.");
    let out = wrapt_doc_format::apply_ops(&doc, &[replace_all(&edited)], &ctx).expect("ok");
    apply_update(&doc, &out.update);
    assert!(md_of(&doc).contains("Introduction."));
    assert!(find(&read_doc(&doc), "weirdWidget").is_some());
    let dropped = base_md.replace(
        "<!-- harness:block id=wid0000001 type=weirdWidget -->\n\n",
        "",
    );
    let ctx = wrapt_doc_format::OpsContext {
        base: Some(base_of(&doc)),
        ..ctx
    };
    let err = wrapt_doc_format::apply_ops(&doc, &[replace_all(&dropped)], &ctx).unwrap_err();
    assert_code(&err[0], OpProblemCode::ReadOnlyBlock);
}

#[test]
fn an_edit_that_adds_marks_to_text_in_a_new_block_and_old_block_alike_is_valid() {
    let doc = doc_of("Some *italic* and **bold** text.\n\n- item with `code`");
    run_ok(
        &doc,
        &[
            str_replace("*italic*", "*italic* ==marked== ~~struck~~ <u>under</u>"),
            str_replace("`code`", "`code` and [link](https://x.example)"),
        ],
    );
    validate(&read_doc(&doc)).expect("valid");
    assert_eq!(
        md_of(&doc),
        "Some *italic* ==marked== ~~struck~~ <u>under</u> and **bold** text.\n\n- item with `code` and [link](https://x.example)\n"
    );
}

#[test]
fn deleting_every_block_and_adding_new_ones_in_one_call_works() {
    let doc = doc_of("One.\n\nTwo.");
    let out = run_ok(
        &doc,
        &[str_replace("One.\n\nTwo.", ""), append("Fresh start.")],
    );
    assert_eq!(md_of(&doc), "Fresh start.\n");
    assert_eq!(out.summary.deleted, 2);
    assert_eq!(out.summary.inserted, 1);
    // an emptied page can still be appended to and reverted
    let doc = doc_of("One.");
    let out = run_ok(&doc, &[str_replace("One.", "")]);
    assert_eq!(md_of(&doc), "");
    let r = wrapt_doc_format::revert(&doc, &out.records, 9, wrapt_doc_format::RevertMode::Partial)
        .expect("revert");
    apply_update(&doc, &r.update);
    assert_eq!(md_of(&doc), "One.\n");
}

#[test]
fn a_persons_concurrent_deletion_next_to_a_changed_chip_survives() {
    let doc = doc_of("See [[T-205]] now");
    let human = person(&doc, 501);
    {
        // the person deletes " now" (the run after the chip)
        use yrs::types::xml::XmlOut;
        use yrs::{Text, XmlFragment};
        let fragment = human.get_or_insert_xml_fragment(wrapt_doc_format::yjs::FIELD);
        let mut txn = yrs::Transact::transact_mut(&human);
        let Some(XmlOut::Element(p)) = fragment.get(&txn, 0) else {
            panic!()
        };
        let Some(XmlOut::Text(t)) = p.get(&txn, 2) else {
            panic!()
        };
        t.remove_range(&mut txn, 0, 4);
    }
    let out = run(&doc, &[str_replace("[[T-205]]", "[[T-206]]")]).expect("ok");
    apply_update(&doc, &out.update);
    sync(&doc, &human);
    assert_eq!(md_of(&doc), "See [[T-206]]\n");
}

// ---------------------------------------------------------------- pages outside the canonical domain

fn par(text: &str) -> Node {
    if text.is_empty() {
        Node::new("paragraph")
    } else {
        Node::with_content("paragraph", vec![Node::text(text)])
    }
}

fn types(doc: &yrs::Doc) -> Vec<String> {
    read_doc(doc)
        .content
        .iter()
        .map(|n| {
            if n.r#type == "paragraph" && n.content.is_empty() {
                "empty".to_owned()
            } else {
                n.r#type.clone()
            }
        })
        .collect()
}

fn empties_page() -> yrs::Doc {
    let n = Node::with_content(
        "doc",
        vec![
            Node::with_content("heading", vec![Node::text("Title")]).attr("level", 1),
            par("p1"),
            par(""),
            par("p2"),
            par(""),
        ],
    );
    doc_of_raw(&n, 1)
}

#[test]
fn every_operation_applies_to_a_page_with_empty_paragraphs_and_keeps_them() {
    let layout = ["heading", "paragraph", "empty", "paragraph", "empty"];
    let cases: Vec<(wrapt_doc_format::Op, &str)> = vec![
        (
            str_replace("p1", "p1 edited"),
            "# Title\n\np1 edited\n\np2\n",
        ),
        (
            str_replace("p2", "p2 edited"),
            "# Title\n\np1\n\np2 edited\n",
        ),
        (insert("-", "after p1"), "# Title\n\np1\n\nafter p1\n\np2\n"),
        (
            replace_section("Title", "new body"),
            "# Title\n\nnew body\n",
        ),
        (append("last"), "# Title\n\np1\n\np2\n\nlast\n"),
    ];
    for (op, want) in cases {
        let doc = empties_page();
        let op = match op {
            wrapt_doc_format::Op::Insert { markdown, .. } => {
                insert(&id_of(&doc, "paragraph", "p1"), &markdown)
            }
            other => other,
        };
        run_ok(&doc, std::slice::from_ref(&op));
        assert_eq!(md_of(&doc), want, "{op:?}");
        assert_eq!(count_empties(&doc), 2, "{op:?}: {:?}", types(&doc));
        if matches!(op, wrapt_doc_format::Op::Append { .. }) {
            // the appended block goes before the trailing empty paragraph
            assert_eq!(
                types(&doc),
                vec![
                    "heading",
                    "paragraph",
                    "empty",
                    "paragraph",
                    "paragraph",
                    "empty"
                ]
            );
        } else if !matches!(op, wrapt_doc_format::Op::ReplaceSection { .. }) {
            assert_eq!(types(&doc).first().map(String::as_str), Some("heading"));
        }
    }
    assert_eq!(types(&empties_page()), layout);
    // replace_all
    let doc = empties_page();
    let ctx = wrapt_doc_format::OpsContext {
        base: Some(base_of(&doc)),
        ..ctx()
    };
    let out = wrapt_doc_format::apply_ops(
        &doc,
        &[replace_all("# Title\n\np1 changed\n\np2\n\np3")],
        &ctx,
    )
    .expect("replace_all applies");
    apply_update(&doc, &out.update);
    assert_eq!(md_of(&doc), "# Title\n\np1 changed\n\np2\n\np3\n");
    assert_eq!(count_empties(&doc), 2);
}

#[test]
fn an_empty_paragraph_inside_a_replaced_range_stays() {
    let doc = empties_page();
    run_ok(&doc, &[str_replace("p1\n\np2", "q1\n\nq2\n\nq3")]);
    assert_eq!(md_of(&doc), "# Title\n\nq1\n\nq2\n\nq3\n");
    assert_eq!(count_empties(&doc), 2);
}

#[test]
fn a_page_of_only_empty_paragraphs_can_be_appended_to() {
    let doc = doc_of_raw(&Node::with_content("doc", vec![par("")]), 1);
    run_ok(&doc, &[append("First.")]);
    assert_eq!(md_of(&doc), "First.\n");
    assert_eq!(types(&doc), vec!["paragraph", "empty"]);
}

#[test]
fn adjacent_lists_of_one_kind_block_only_edits_inside_them() {
    let list = |items: &[&str]| {
        Node::with_content(
            "bulletList",
            items
                .iter()
                .map(|t| Node::with_content("listItem", vec![par(t)]))
                .collect(),
        )
    };
    let n = Node::with_content(
        "doc",
        vec![par("elsewhere"), list(&["a1", "a2"]), list(&["b1"])],
    );
    let doc = doc_of_raw(&n, 1);
    run_ok(&doc, &[str_replace("elsewhere", "somewhere")]);
    assert!(md_of(&doc).starts_with("somewhere\n\n- a1"));
    for old in ["a2", "b1"] {
        let p = problem(&doc, &[str_replace(old, "changed")]);
        assert_code(&p, OpProblemCode::Conflict);
        assert!(p.message.contains("bulletList"), "{}", p.message);
        assert!(p.line.is_some());
    }
    // an append is not inside either list
    run_ok(&doc, &[append("tail")]);
    assert!(md_of(&doc).ends_with("tail\n"));
}

#[test]
fn a_ragged_table_blocks_only_edits_inside_it() {
    let cell = |t: &str| Node::with_content("tableCell", vec![par(t)]);
    let header = |t: &str| Node::with_content("tableHeader", vec![par(t)]);
    let table = Node::with_content(
        "table",
        vec![
            Node::with_content("tableRow", vec![header("h1"), header("h2")]),
            Node::with_content("tableRow", vec![cell("only")]),
        ],
    );
    let n = Node::with_content("doc", vec![par("above"), table, par("below")]);
    let doc = doc_of_raw(&n, 1);
    run_ok(&doc, &[str_replace("above", "over")]);
    run_ok(&doc, &[str_replace("below", "under")]);
    let p = problem(&doc, &[str_replace("only", "changed")]);
    assert_code(&p, OpProblemCode::Conflict);
    assert!(p.message.contains("table"), "{}", p.message);
}
