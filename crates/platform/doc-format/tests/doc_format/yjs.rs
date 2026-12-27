//! The Yjs mapping of `@tiptap/y-tiptap` 3.0.10 on fragment `default` (WK2a B3): structure on
//! hand-checked cases, `read(write(d)) = d`, unknown content, UTF-16 offsets, element identity and
//! the golden files `tests/fixtures/yjs/<case>.bin` (`WRAPT_REGENERATE_YJS=1` rewrites them).
//!
//! y-tiptap writes every attribute of a ProseMirror node, defaults included (`heading.level: 1`),
//! and drops the marks of inline atoms; the Rust writer does the same, and the reader fills
//! defaults, so documents are compared through `canonicalize` (which omits defaults) after the
//! marks of atoms are removed.

use std::collections::HashSet;
use std::path::PathBuf;

use serde_json::{Value, json};
use wrapt_doc_format::yjs::{
    FIELD, diff_update, doc_from_update, encode_state, fork, new_doc, read, read_doc, write,
};
use wrapt_doc_format::{Mark, Node, canonicalize};
use yrs::types::xml::XmlOut;
use yrs::{Any, Out, Text, Transact, Xml, XmlFragment};

use super::docgen::{Rng, generate_doc};
use super::fixtures::{case_name, cases, load_json};

fn node(v: Value) -> Node {
    serde_json::from_value(v).unwrap()
}

fn p(content: Vec<Node>) -> Node {
    Node::with_content("paragraph", content)
}

fn doc(content: Vec<Node>) -> Node {
    Node::with_content("doc", content)
}

fn written(d: &Node) -> yrs::Doc {
    let ydoc = new_doc(Some(1));
    let fragment = ydoc.get_or_insert_xml_fragment(FIELD);
    {
        let mut txn = ydoc.transact_mut();
        write(&mut txn, &fragment, d);
    }
    ydoc
}

/// The document without the marks of inline atoms, which y-tiptap cannot store.
fn without_atom_marks(n: &Node) -> Node {
    let mut out = n.clone();
    if matches!(n.r#type.as_str(), "entityRef" | "mention") {
        out.marks.clear();
    }
    out.content = n.content.iter().map(without_atom_marks).collect();
    out
}

fn same_modulo_defaults(got: &Node, want: &Node) -> bool {
    canonicalize(got).json_eq(&canonicalize(&without_atom_marks(want)))
}

// ---------------------------------------------------------------- structure

#[test]
fn elements_are_named_by_their_type_and_attributes_keep_their_json_types() {
    let d = doc(vec![
        Node::with_content("heading", vec![Node::text("Hi")]).attr("level", 2),
        Node::with_content("orderedList", vec![]).attr("start", 5),
    ]);
    let ydoc = written(&d);
    let fragment = ydoc.get_or_insert_xml_fragment(FIELD);
    let txn = ydoc.transact();
    let kids: Vec<XmlOut> = fragment.children(&txn).collect();
    assert_eq!(kids.len(), 2);
    let XmlOut::Element(h) = &kids[0] else {
        panic!("heading is not an element")
    };
    assert_eq!(&**h.tag(), "heading");
    let level = h.get_attribute(&txn, "level").unwrap();
    assert!(
        matches!(&level, Out::Any(Any::Number(n)) if *n == yrs::Number::Int(2)),
        "{level:?}"
    );
    let XmlOut::Element(o) = &kids[1] else {
        panic!("list is not an element")
    };
    assert_eq!(&**o.tag(), "orderedList");
    assert!(matches!(
        o.get_attribute(&txn, "start"),
        Some(Out::Any(Any::Number(n))) if n == yrs::Number::Int(5)
    ));
}

#[test]
fn null_and_absent_attributes_are_not_written_defaults_are() {
    let d = doc(vec![
        Node::new("codeBlock"),
        p(vec![Node::new("entityRef").attr("ref", "T-1")]),
        Node::with_content("heading", vec![]),
    ]);
    let ydoc = written(&d);
    let fragment = ydoc.get_or_insert_xml_fragment(FIELD);
    let txn = ydoc.transact();
    for child in fragment.children(&txn) {
        let XmlOut::Element(el) = child else { continue };
        for (name, value) in el.attributes(&txn) {
            assert!(
                !matches!(value, Out::Any(Any::Null)),
                "{}.{name} is null",
                el.tag()
            );
        }
        if &**el.tag() == "codeBlock" {
            assert!(el.get_attribute(&txn, "language").is_none());
            assert!(el.get_attribute(&txn, "id").is_none());
        }
        if &**el.tag() == "heading" {
            // the default level is written, as y-tiptap writes every attribute of the node
            assert!(el.get_attribute(&txn, "level").is_some());
        }
    }
}

#[test]
fn integral_numbers_read_back_as_json_integers() {
    let d = doc(vec![
        Node::with_content("heading", vec![Node::text("x")]).attr("level", 2),
        Node::with_content("orderedList", vec![]).attr("start", 7),
    ]);
    let back = read_doc(&written(&d));
    assert_eq!(back.content[0].attrs["level"], json!(2));
    assert!(back.content[0].attrs["level"].is_i64());
    assert!(back.content[1].attrs["start"].is_i64());
    assert_eq!(
        serde_json::to_string(&back.content[0].attrs["level"]).unwrap(),
        "2"
    );
}

#[test]
fn a_run_of_text_nodes_is_one_xml_text_with_mark_attributes() {
    let d = doc(vec![p(vec![
        Node::text("a").marked(vec![Mark::new("bold")]),
        Node::text("b").marked(vec![Mark::link("https://x.example/"), Mark::new("bold")]),
        Node::text("c"),
    ])]);
    let ydoc = written(&d);
    let fragment = ydoc.get_or_insert_xml_fragment(FIELD);
    let txn = ydoc.transact();
    let XmlOut::Element(para) = fragment.children(&txn).next().unwrap() else {
        panic!()
    };
    let kids: Vec<XmlOut> = para.children(&txn).collect();
    assert_eq!(kids.len(), 1, "one XmlText for the whole run");
    let XmlOut::Text(text) = &kids[0] else {
        panic!("not a text")
    };
    let diff = text.diff(&txn, |_| ());
    let plain: String = diff
        .iter()
        .filter_map(|d| match &d.insert {
            Out::Any(Any::String(s)) => Some(s.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(plain, "abc");
    assert_eq!(diff.len(), 3);
    let attrs = |i: usize| diff[i].attributes.clone().unwrap_or_default();
    let bold = attrs(0);
    assert_eq!(bold.len(), 1);
    assert_eq!(
        bold["bold"],
        Any::from(std::collections::HashMap::<String, Any>::new())
    );
    let both = attrs(1);
    assert_eq!(both.len(), 2);
    assert_eq!(
        both["link"],
        Any::from(std::collections::HashMap::from([(
            "href".to_owned(),
            Any::from("https://x.example/")
        )]))
    );
    assert!(attrs(2).is_empty());
}

#[test]
fn inline_atoms_sit_between_text_runs() {
    let d = doc(vec![p(vec![
        Node::text("a"),
        Node::new("hardBreak"),
        Node::text("b"),
        Node::new("mention").attr("handle", "maya"),
        Node::text("c"),
        Node::new("harness:inline_placeholder").attr("type", "x"),
    ])]);
    let ydoc = written(&d);
    let fragment = ydoc.get_or_insert_xml_fragment(FIELD);
    let shape: Vec<String> = {
        let txn = ydoc.transact();
        let XmlOut::Element(para) = fragment.children(&txn).next().unwrap() else {
            panic!()
        };
        para.children(&txn)
            .map(|c| match c {
                XmlOut::Element(e) => e.tag().to_string(),
                XmlOut::Text(_) => "#text".to_owned(),
                XmlOut::Fragment(_) => "#fragment".to_owned(),
            })
            .collect()
    };
    assert_eq!(
        shape,
        [
            "#text",
            "hardBreak",
            "#text",
            "mention",
            "#text",
            "harness:inline_placeholder"
        ]
    );
    assert!(read_doc(&ydoc).json_eq(&d));
}

#[test]
fn an_adjacent_pair_of_xml_texts_reads_as_one_run() {
    use yrs::{XmlElementPrelim, XmlTextPrelim};
    let ydoc = new_doc(Some(1));
    let fragment = ydoc.get_or_insert_xml_fragment(FIELD);
    {
        let mut txn = ydoc.transact_mut();
        let para = fragment.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
        para.push_back(&mut txn, XmlTextPrelim::new("ab"));
        para.push_back(&mut txn, XmlTextPrelim::new("cd"));
    }
    let back = read_doc(&ydoc);
    assert!(
        back.json_eq(&doc(vec![p(vec![Node::text("abcd")])])),
        "{}",
        back.to_json().unwrap()
    );
}

#[test]
fn overlapping_marks_with_a_hash_suffix_read_back_without_it() {
    let ydoc = new_doc(Some(1));
    let fragment = ydoc.get_or_insert_xml_fragment(FIELD);
    {
        use yrs::types::Attrs;
        use yrs::{XmlElementPrelim, XmlTextPrelim};
        let mut txn = ydoc.transact_mut();
        let para = fragment.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
        let text = para.push_back(&mut txn, XmlTextPrelim::new("abc"));
        let attrs = Attrs::from([(
            "link--AbCd12+=".into(),
            Any::from(std::collections::HashMap::from([(
                "href".to_owned(),
                Any::from("/a"),
            )])),
        )]);
        text.format(&mut txn, 0, 3, attrs);
    }
    let back = read_doc(&ydoc);
    let want = doc(vec![p(vec![
        Node::text("abc").marked(vec![Mark::link("/a")]),
    ])]);
    assert!(back.json_eq(&want), "{}", back.to_json().unwrap());
}

#[test]
fn reading_fills_defaults_and_keeps_unknown_elements_attributes_and_marks() {
    use yrs::types::Attrs;
    use yrs::{XmlElementPrelim, XmlTextPrelim};
    let ydoc = new_doc(Some(1));
    let fragment = ydoc.get_or_insert_xml_fragment(FIELD);
    {
        let mut txn = ydoc.transact_mut();
        let h = fragment.push_back(&mut txn, XmlElementPrelim::empty("heading"));
        let t = h.push_back(&mut txn, XmlTextPrelim::new("t"));
        t.format(
            &mut txn,
            0,
            1,
            Attrs::from([(
                "sparkle".into(),
                Any::from(std::collections::HashMap::from([(
                    "n".to_owned(),
                    Any::from(3),
                )])),
            )]),
        );
        let u = fragment.push_back(&mut txn, XmlElementPrelim::empty("liveView"));
        u.insert_attribute(&mut txn, "query", "select 1");
        u.insert_attribute(&mut txn, "limit", Any::from(10));
        let q = fragment.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
        q.insert_attribute(&mut txn, "weird", Any::from(1.5));
    }
    let back = read_doc(&ydoc);
    let want = node(json!({"type": "doc", "content": [
        {"type": "heading", "attrs": {"level": 1}, "content": [
            {"type": "text", "text": "t", "marks": [{"type": "sparkle", "attrs": {"n": 3}}]}]},
        {"type": "liveView", "attrs": {"query": "select 1", "limit": 10}},
        {"type": "paragraph", "attrs": {"weird": 1.5}}
    ]}));
    assert!(back.json_eq(&want), "{}", back.to_json().unwrap());
}

#[test]
fn unknown_content_survives_write_and_read() {
    let d = node(json!({"type": "doc", "content": [
        {"type": "liveView", "attrs": {"id": "q1", "query": "select 1", "limit": 10, "flag": true, "list": [1, "a", null]}},
        {"type": "paragraph", "content": [
            {"type": "text", "text": "x", "marks": [{"type": "sparkle", "attrs": {"n": 3}}, {"type": "bold"}]},
            {"type": "emoji", "attrs": {"name": "tada"}}
        ]}
    ]}));
    let back = read_doc(&written(&d));
    // marks come back in schema rank order, unknown ones last
    let want = node(json!({"type": "doc", "content": [
        {"type": "liveView", "attrs": {"id": "q1", "query": "select 1", "limit": 10, "flag": true, "list": [1, "a", null]}},
        {"type": "paragraph", "content": [
            {"type": "text", "text": "x", "marks": [{"type": "bold"}, {"type": "sparkle", "attrs": {"n": 3}}]},
            {"type": "emoji", "attrs": {"name": "tada"}}
        ]}
    ]}));
    assert!(back.json_eq(&want), "{}", back.to_json().unwrap());
}

// ---------------------------------------------------------------- UTF-16

#[test]
fn offsets_are_utf16_code_units() {
    let d = doc(vec![
        p(vec![Node::text("a😀b")]),
        p(vec![Node::text("日本語")]),
    ]);
    let ydoc = written(&d);
    let fragment = ydoc.get_or_insert_xml_fragment(FIELD);
    {
        let mut txn = ydoc.transact_mut();
        let paras: Vec<_> = fragment.children(&txn).collect();
        for (para, offset, chunk) in [(&paras[0], 3, "X"), (&paras[1], 3, "!")] {
            let XmlOut::Element(el) = para else { panic!() };
            let XmlOut::Text(text) = el.children(&txn).next().unwrap() else {
                panic!()
            };
            assert_eq!(
                text.len(&txn),
                if offset == 3 && chunk == "X" { 4 } else { 3 },
                "length in UTF-16 units"
            );
            text.insert(&mut txn, offset, chunk);
        }
    }
    let back = read_doc(&ydoc);
    assert!(
        back.json_eq(&doc(vec![
            p(vec![Node::text("a😀Xb")]),
            p(vec![Node::text("日本語!")])
        ])),
        "{}",
        back.to_json().unwrap()
    );
}

#[test]
fn marks_on_text_after_an_astral_character_cover_the_right_range() {
    let d = doc(vec![p(vec![
        Node::text("😀😀"),
        Node::text("bold").marked(vec![Mark::new("bold")]),
        Node::text("é"),
    ])]);
    let back = read_doc(&written(&d));
    assert!(back.json_eq(&d), "{}", back.to_json().unwrap());
}

// ---------------------------------------------------------------- identity

fn collect_yids(n: &Node, out: &mut Vec<Option<wrapt_doc_format::YId>>) {
    if n.r#type != "text" && n.r#type != "doc" {
        out.push(n.yid);
    }
    for c in &n.content {
        collect_yids(c, out);
    }
}

#[test]
fn every_element_backed_node_carries_a_unique_yjs_identity_that_survives_a_reload() {
    let d = doc(vec![
        p(vec![
            Node::text("a"),
            Node::new("hardBreak"),
            Node::text("b"),
        ]),
        Node::with_content(
            "bulletList",
            vec![Node::with_content(
                "listItem",
                vec![p(vec![Node::text("x")])],
            )],
        ),
    ]);
    let ydoc = written(&d);
    let first = read_doc(&ydoc);
    let mut ids = Vec::new();
    collect_yids(&first, &mut ids);
    assert_eq!(ids.len(), 5);
    assert!(ids.iter().all(Option::is_some));
    let unique: HashSet<_> = ids.iter().flatten().collect();
    assert_eq!(unique.len(), ids.len());
    assert!(ids.iter().flatten().all(|y| y.client == 1));
    // a reload from the encoded state keeps the identities
    let reloaded = doc_from_update(&encode_state(&ydoc)).unwrap();
    let second = read_doc(&reloaded);
    let mut again = Vec::new();
    collect_yids(&second, &mut again);
    assert_eq!(ids, again);
    // ...and `json_eq` ignores them
    assert!(first.json_eq(&d));
    assert!(first.yid.is_none() && first.content[0].yid.is_some());
}

#[test]
fn fork_and_diff_update_keep_the_identity_of_untouched_elements() {
    let d = doc(vec![p(vec![Node::text("one")])]);
    let ydoc = written(&d);
    let before = read_doc(&ydoc);
    let forked = fork(&ydoc, Some(7)).unwrap();
    assert!(read_doc(&forked).json_eq(&d));
    let update = diff_update(&ydoc, Some(7), |txn, fragment| {
        write(txn, fragment, &doc(vec![p(vec![Node::text("two")])]));
    })
    .unwrap();
    // applying the difference to the original adds the paragraph and leaves the first one alone
    let target = doc_from_update(&encode_state(&ydoc)).unwrap();
    {
        use yrs::updates::decoder::Decode;
        let mut txn = target.transact_mut();
        txn.apply_update(yrs::Update::decode_v1(&update).unwrap())
            .unwrap();
    }
    let after = read_doc(&target);
    assert_eq!(after.content.len(), 2);
    assert_eq!(after.content[0].yid, before.content[0].yid);
    assert_eq!(after.content[1].yid.unwrap().client, 7);
    assert_eq!(
        read_doc(&ydoc).content.len(),
        1,
        "diff_update works on a fork"
    );
}

// ---------------------------------------------------------------- fixtures and golden files

#[test]
fn every_fixture_document_round_trips_through_yjs() {
    let mut failures = Vec::new();
    for case in cases() {
        let expected = load_json(&case.join("expected.json"));
        let back = read_doc(&written(&expected));
        if !same_modulo_defaults(&back, &expected) {
            failures.push(format!(
                "{}: got {}",
                case_name(&case),
                back.to_json().unwrap()
            ));
        }
        // through the encoded state as well
        let reloaded = doc_from_update(&encode_state(&written(&expected))).unwrap();
        if !same_modulo_defaults(&read_doc(&reloaded), &expected) {
            failures.push(format!("{}: reload differs", case_name(&case)));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/yjs")
}

#[test]
fn golden_files_equal_the_writers_output() {
    let regenerate = std::env::var_os("WRAPT_REGENERATE_YJS").is_some();
    let dir = golden_dir();
    let mut stale = Vec::new();
    let mut names = HashSet::new();
    for case in cases() {
        let name = case_name(&case);
        let expected = load_json(&case.join("expected.json"));
        let bytes = encode_state(&written(&expected));
        let file = dir.join(format!("{name}.bin"));
        names.insert(format!("{name}.bin"));
        if regenerate {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&file, &bytes).unwrap();
            continue;
        }
        match std::fs::read(&file) {
            Ok(committed) if committed == bytes => {}
            Ok(_) => stale.push(format!("{name}: differs from the writer's output")),
            Err(_) => stale.push(format!("{name}: {} is missing", file.display())),
        }
    }
    if !regenerate {
        // no orphans
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let f = entry.file_name().to_string_lossy().into_owned();
            if f.ends_with(".bin") && !names.contains(&f) {
                stale.push(format!("{f}: no such fixture case"));
            }
        }
    }
    assert!(
        stale.is_empty(),
        "stale Yjs golden files (WRAPT_REGENERATE_YJS=1 rewrites them):\n{}",
        stale.join("\n")
    );
}

#[test]
fn the_golden_files_decode_to_their_documents() {
    for case in cases() {
        let name = case_name(&case);
        let bytes = std::fs::read(golden_dir().join(format!("{name}.bin")))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected = load_json(&case.join("expected.json"));
        let back = read_doc(&doc_from_update(&bytes).unwrap());
        assert!(same_modulo_defaults(&back, &expected), "{name}");
    }
}

#[test]
fn encoding_is_deterministic() {
    let d = doc(vec![p(vec![
        Node::text("a").marked(vec![
            Mark::link("/x"),
            Mark::new("bold"),
            Mark::new("italic"),
        ]),
        Node::text("b").marked(vec![Mark::new("italic")]),
        Node::text("c"),
    ])]);
    let first = encode_state(&written(&d));
    for _ in 0..20 {
        assert_eq!(encode_state(&written(&d)), first);
    }
}

// ---------------------------------------------------------------- random documents

#[test]
fn random_documents_round_trip_through_yjs() {
    let mut failures = Vec::new();
    for seed in (1..=1000).chain(10_001..=10_500) {
        let raw = generate_doc(&mut Rng::new(seed));
        let d = if seed <= 1000 {
            canonicalize(&raw)
        } else {
            raw
        };
        let back = read_doc(&written(&d));
        // read(write(d)) = d with defaults filled; compared through the canonical form
        if !same_modulo_defaults(&back, &d) {
            failures.push(format!(
                "seed {seed}\n--- document ---\n{}\n--- got ---\n{}",
                d.to_json().unwrap(),
                back.to_json().unwrap()
            ));
            if failures.len() >= 3 {
                break;
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n=====\n"));
}

#[test]
fn read_and_write_work_on_a_fragment_inside_a_transaction() {
    let ydoc = new_doc(None);
    let fragment = ydoc.get_or_insert_xml_fragment(FIELD);
    let d = doc(vec![p(vec![Node::text("x")])]);
    {
        let mut txn = ydoc.transact_mut();
        write(&mut txn, &fragment, &d);
        assert!(read(&txn, &fragment).json_eq(&d));
    }
    assert!(read(&ydoc.transact(), &fragment).json_eq(&d));
}
