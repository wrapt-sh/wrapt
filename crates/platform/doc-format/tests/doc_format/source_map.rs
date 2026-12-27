//! The source map of `serialize`: block ranges, paths, Yjs identities and the table between
//! Markdown byte offsets and inline offsets.

use proptest::prelude::*;
use serde_json::json;
use wrapt_doc_format::{
    BlockMap, Mark, Node, Rendered, SegKind, SerializeOptions, TextMap, YId, canonicalize,
    serialize,
};

use crate::build::*;

fn t(s: &str) -> Node {
    text(s, &[])
}

fn render(d: &Node) -> Rendered {
    serialize(d, &SerializeOptions::default())
}

fn p_id(id: &str, content: Vec<Node>) -> Node {
    node_a("paragraph", content, &[("id", json!(id))])
}

#[test]
fn block_ranges_paths_and_types() {
    let mut first = p_id("p1", vec![t("one")]);
    first.yid = Some(YId {
        client: 5,
        clock: 2,
    });
    let d = doc(vec![
        first,
        node(
            "bulletList",
            vec![
                node("listItem", vec![p(vec![t("two")])]),
                node("listItem", vec![p(vec![t("three")])]),
            ],
        ),
        node("blockquote", vec![p(vec![t("q")])]),
    ]);
    let r = render(&d);
    assert_eq!(r.markdown, "one\n\n- two\n- three\n\n> q\n");
    let got: Vec<_> = r
        .blocks
        .iter()
        .map(|b| (b.node_type.as_str(), b.path.clone(), b.range.clone()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("paragraph", vec![0], 0..3),
            ("bulletList", vec![1], 5..18),
            ("listItem", vec![1, 0], 5..10),
            ("paragraph", vec![1, 0, 0], 7..10),
            ("listItem", vec![1, 1], 11..18),
            ("paragraph", vec![1, 1, 0], 13..18),
            ("blockquote", vec![2], 20..23),
            ("paragraph", vec![2, 0], 22..23),
        ]
    );
    assert_eq!(
        r.blocks[0].yid,
        Some(YId {
            client: 5,
            clock: 2
        })
    );
    assert_eq!(r.blocks[0].id.as_deref(), Some("p1"));
    assert_eq!(r.blocks[1].yid, None);
}

#[test]
fn details_content_has_index_one_in_the_path() {
    let d = doc(vec![node(
        "details",
        vec![
            node("detailsSummary", vec![t("s")]),
            node("detailsContent", vec![p(vec![t("x")])]),
        ],
    )]);
    let r = render(&d);
    assert_eq!(r.blocks[1].path, vec![0, 1, 0]);
    assert_eq!(&r.markdown[r.blocks[1].range.clone()], "x");
}

#[test]
fn an_empty_document_has_one_block_with_an_empty_range() {
    let r = render(&doc(vec![p(vec![])]));
    assert_eq!(r.markdown, "");
    assert!(r.blocks.iter().all(|b| b.range == (0..0)));
}

fn only_text_map(r: &Rendered) -> &TextMap {
    r.blocks[0].text.as_ref().expect("text map")
}

#[test]
fn escaping_backslashes_are_syntax_and_mapping_round_trips() {
    let r = render(&doc(vec![p(vec![t("a*b")])]));
    assert_eq!(r.markdown, "a\\*b\n");
    let map = only_text_map(&r);
    assert_eq!(map.len, 3);
    assert_eq!(map.text_to_md(&r.markdown, 0), 0);
    assert_eq!(map.text_to_md(&r.markdown, 1), 2);
    assert_eq!(map.text_to_md(&r.markdown, 2), 3);
    assert_eq!(map.text_to_md(&r.markdown, 3), 4);
    assert_eq!(map.md_to_text(&r.markdown, 1), 1);
    assert_eq!(map.md_to_text(&r.markdown, 2), 1);
    assert_eq!(map.md_to_text(&r.markdown, 3), 2);
}

#[test]
fn mark_syntax_chips_and_breaks_take_the_right_units() {
    let d = doc(vec![p(vec![
        text("b", &m(&["bold"])),
        t(" "),
        chip("T-1", None),
        hard_break(),
        t("é😀"),
    ])]);
    let r = render(&d);
    assert_eq!(r.markdown, "**b** [[T-1]]\\\né😀\n");
    let map = only_text_map(&r);
    // b, space, chip, break, é, 😀 (two UTF-16 units)
    assert_eq!(map.len, 1 + 1 + 1 + 1 + 1 + 2);
    let kinds: Vec<_> = map.segs.iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        [
            SegKind::Syntax,
            SegKind::Text,
            SegKind::Syntax,
            SegKind::Text,
            SegKind::Atom,
            SegKind::Break,
            SegKind::Text
        ]
    );
    assert_eq!(map.text_to_md(&r.markdown, 0), 2);
    assert_eq!(map.text_to_md(&r.markdown, 2), 6);
    // the end of the block maps before the closing syntax of the last run
    assert_eq!(map.text_to_md(&r.markdown, map.len), r.blocks[0].range.end);
}

#[test]
fn headings_account_for_the_marker_and_the_escaped_trailing_hash() {
    let r = render(&doc(vec![node("heading", vec![t("C #")])]));
    assert_eq!(r.markdown, "# C \\#\n");
    let map = only_text_map(&r);
    assert_eq!(map.len, 3);
    assert_eq!(map.text_to_md(&r.markdown, 0), 2);
    assert_eq!(map.text_to_md(&r.markdown, 2), 5);
    assert_eq!(map.md_to_text(&r.markdown, 4), 2);
}

#[test]
fn code_spans_and_links_are_syntax_around_their_text() {
    let d = doc(vec![p(vec![
        text("c|d", &m(&["code"])),
        text("l", &[link("/x")]),
    ])]);
    let r = render(&d);
    assert_eq!(r.markdown, "`c|d`[l](/x)\n");
    let map = only_text_map(&r);
    assert_eq!(map.len, 4);
    assert_eq!(map.text_to_md(&r.markdown, 1), 2);
    assert_eq!(map.text_to_md(&r.markdown, 3), 6);
}

// ------------------------------------------------------------ property: consistency

/// The inline units the canonical paragraph stands for: UTF-16 text, U+FFFC per atom, U+000A per
/// hard break.
fn expected_units(para: &Node) -> Vec<u16> {
    let mut units = Vec::new();
    for n in &para.content {
        match n.r#type.as_str() {
            "text" => units.extend(n.text.as_deref().unwrap_or("").encode_utf16()),
            "hardBreak" => units.push(0x0a),
            _ => units.push(0xfffc),
        }
    }
    units
}

fn check_map(r: &Rendered, block: &BlockMap, want: &[u16]) {
    let map = block.text.as_ref().expect("text map");
    // runs are ordered, disjoint and inside the block
    let mut end = block.range.start;
    let mut units = 0u32;
    let mut got: Vec<u16> = Vec::new();
    for seg in &map.segs {
        assert!(seg.md.start >= end, "overlap: {:?}", map.segs);
        assert!(seg.md.end <= block.range.end, "outside the block");
        end = seg.md.end;
        assert_eq!(seg.text_start, units, "text offsets are contiguous");
        units += seg.text_len;
        match seg.kind {
            SegKind::Text => {
                let s = &r.markdown[seg.md.clone()];
                assert_eq!(seg.text_len as usize, s.encode_utf16().count());
                got.extend(s.encode_utf16());
            }
            SegKind::Syntax => assert_eq!(seg.text_len, 0),
            SegKind::Atom => {
                assert_eq!(seg.text_len, 1);
                got.push(0xfffc);
            }
            SegKind::Break => {
                assert_eq!(seg.text_len, 1);
                got.push(0x0a);
            }
        }
    }
    assert_eq!(units, map.len);
    assert_eq!(
        got, want,
        "the map reconstructs the text of the block\n{}",
        r.markdown
    );
    // mapping a text offset to Markdown and back is the identity at character boundaries
    for t in 0..=map.len {
        let on_pair = t > 0 && (0xd800..0xdc00).contains(&want[t as usize - 1]);
        if on_pair {
            continue;
        }
        let md = map.text_to_md(&r.markdown, t);
        assert!(r.markdown.is_char_boundary(md), "offset {t} -> {md}");
        assert!(block.range.start <= md && md <= block.range.end);
        assert_eq!(
            map.md_to_text(&r.markdown, md),
            t,
            "round trip of {t} via {md}\n{}",
            r.markdown
        );
    }
    // md_to_text is monotone over the whole block
    let mut last = 0;
    for md in block.range.clone() {
        if r.markdown.is_char_boundary(md) {
            let t = map.md_to_text(&r.markdown, md);
            assert!(t >= last, "not monotone at {md}");
            last = t;
        }
    }
}

#[derive(Debug, Clone)]
enum Item {
    Text(String, Vec<usize>, bool),
    Chip,
    Mention,
    Break,
}

fn item() -> impl Strategy<Value = Item> {
    prop_oneof![
        6 => (
            "[a-zA-Z0-9 _*\\[\\]`~<>&@:./=|#!()\\\\+-]{1,10}|é|😀|www|https|a_b",
            proptest::collection::vec(0usize..6, 0..3),
            any::<bool>(),
        )
            .prop_map(|(s, marks, link)| Item::Text(s, marks, link)),
        1 => Just(Item::Chip),
        1 => Just(Item::Mention),
        1 => Just(Item::Break),
    ]
}

fn build(items: &[Item]) -> Vec<Node> {
    const MARKS: [&str; 6] = ["bold", "italic", "strike", "underline", "highlight", "code"];
    items
        .iter()
        .map(|i| match i {
            Item::Text(s, marks, with_link) => {
                let mut ms: Vec<Mark> = Vec::new();
                if *with_link {
                    ms.push(link("/target"));
                }
                for k in marks {
                    ms.push(Mark::new(MARKS[*k]));
                }
                text(s, &ms)
            }
            Item::Chip => chip("T-205", Some("a | b")),
            Item::Mention => mention("maya"),
            Item::Break => hard_break(),
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    #[test]
    fn the_source_map_of_random_marked_text_is_consistent_with_the_rendered_string(
        items in proptest::collection::vec(item(), 1..8),
        heading in any::<bool>(),
        nest in 0usize..3,
    ) {
        let content = build(&items);
        let kind = if heading { "heading" } else { "paragraph" };
        let leaf = node(kind, content);
        let d = match nest {
            0 => doc(vec![leaf]),
            1 => doc(vec![node("blockquote", vec![leaf])]),
            _ => doc(vec![node("bulletList", vec![node("listItem", vec![p(vec![t("x")]), leaf])])]),
        };
        let r = render(&d);
        // the leaf is the last block in document order
        let canon_leaf = {
            fn last(n: &Node) -> &Node { n.content.last().map_or(n, last) }
            last(&canonicalize(&d)).clone()
        };
        if canon_leaf.r#type == kind
            && let Some(block) = r.blocks.last()
            && block.node_type == kind
            && block.text.is_some()
        {
            check_map(&r, block, &expected_units(&canon_leaf));
        }
    }

    #[test]
    fn serialization_is_deterministic_and_ignores_ids(items in proptest::collection::vec(item(), 0..8)) {
        let plain = doc(vec![node("paragraph", build(&items))]);
        let with_id = doc(vec![node_a("paragraph", build(&items), &[("id", json!("abc"))])]);
        prop_assert_eq!(render(&plain).markdown, render(&with_id).markdown);
        prop_assert_eq!(render(&plain), render(&plain));
    }
}
