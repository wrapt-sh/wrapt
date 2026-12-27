//! Projections (plain text, outline, block index, refs, search parts) and block ids.

use serde_json::json;
use wrapt_doc_format::{BlockKey, Node, YId, ensure_ids, new_block_id, project};

use crate::build::*;

fn t(s: &str) -> Node {
    text(s, &[])
}

fn h(level: i64, id: &str, s: &str) -> Node {
    node_a(
        "heading",
        vec![t(s)],
        &[("level", json!(level)), ("id", json!(id))],
    )
}

fn para(id: &str, s: &str) -> Node {
    node_a("paragraph", vec![t(s)], &[("id", json!(id))])
}

fn sample() -> Node {
    doc(vec![
        para("intro1", "Intro line"),
        h(1, "h1", "Plan"),
        para("p1", "First paragraph with a chip and mention."),
        h(2, "h2", "Details"),
        node_a(
            "bulletList",
            vec![node("listItem", vec![para("p2", "item one")])],
            &[("id", json!("l1"))],
        ),
    ])
}

mod basics {
    use super::*;

    #[test]
    fn markdown_json_and_plain_text() {
        let d = doc(vec![para("a", "Hello"), para("b", "World")]);
        let pr = project(&d);
        assert_eq!(pr.markdown, "Hello\n\nWorld\n");
        assert_eq!(pr.plain_text, "Hello\nWorld");
        assert_eq!(pr.doc_json, serde_json::to_value(&d).unwrap());
    }

    #[test]
    fn the_outline_lists_headings_with_id_level_and_text() {
        let pr = project(&sample());
        let got: Vec<_> = pr
            .outline
            .iter()
            .map(|o| (o.id.as_deref(), o.level, o.text.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![(Some("h1"), 1, "Plan"), (Some("h2"), 2, "Details")]
        );
    }

    #[test]
    fn plain_text_shows_chips_by_label_or_ref_and_mentions_with_an_at() {
        let d = doc(vec![p(vec![
            t("see "),
            chip("T-205", Some("the task")),
            t(" and "),
            chip("T-1", None),
            t(" "),
            mention("maya"),
            hard_break(),
            t("next"),
        ])]);
        assert_eq!(project(&d).plain_text, "see the task and T-1 @maya\nnext");
    }

    #[test]
    fn table_rows_and_code_are_part_of_the_plain_text() {
        let d = doc(vec![
            node(
                "table",
                vec![
                    node(
                        "tableRow",
                        vec![
                            node("tableHeader", vec![p(vec![t("a")])]),
                            node("tableHeader", vec![p(vec![t("b")])]),
                        ],
                    ),
                    node(
                        "tableRow",
                        vec![
                            node("tableCell", vec![p(vec![t("c")])]),
                            node("tableCell", vec![p(vec![t("d")])]),
                        ],
                    ),
                ],
            ),
            node("codeBlock", vec![t("let x = 1;")]),
        ]);
        assert_eq!(project(&d).plain_text, "a\tb\nc\td\nlet x = 1;");
    }
}

mod block_index {
    use super::*;

    #[test]
    fn keyed_by_path_without_a_yjs_identity_and_by_identity_with_one() {
        let mut d = sample();
        let pr = project(&d);
        let key = BlockKey::Path(vec![2]);
        let info = &pr.block_index[&key];
        assert_eq!(info.id.as_deref(), Some("p1"));
        assert_eq!(info.node_type, "paragraph");
        assert_eq!(info.path, vec![2]);
        // list, list item and the paragraph inside are blocks too
        assert!(pr.block_index.contains_key(&BlockKey::Path(vec![4])));
        assert!(pr.block_index.contains_key(&BlockKey::Path(vec![4, 0])));
        assert!(pr.block_index.contains_key(&BlockKey::Path(vec![4, 0, 0])));
        assert_eq!(pr.block_index.len(), 7);

        d.content[2].yid = Some(YId {
            client: 9,
            clock: 4,
        });
        let pr = project(&d);
        let key = BlockKey::Yjs(YId {
            client: 9,
            clock: 4,
        });
        assert_eq!(pr.block_index[&key].id.as_deref(), Some("p1"));
        assert!(!pr.block_index.contains_key(&BlockKey::Path(vec![2])));
    }

    #[test]
    fn text_hash_is_16_hex_stable_under_marks_and_changed_by_text() {
        let hash = |content: Vec<Node>| {
            let d = doc(vec![node_a("paragraph", content, &[("id", json!("a"))])]);
            project(&d).block_index[&BlockKey::Path(vec![0])]
                .text_hash
                .clone()
        };
        let plain = hash(vec![t("hello world")]);
        assert_eq!(plain.len(), 16);
        assert!(
            plain
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_eq!(plain, hash(vec![text("hello", &m(&["bold"])), t(" world")]));
        assert_eq!(plain, hash(vec![t("hello"), text(" world", &[link("/x")])]));
        assert_ne!(plain, hash(vec![t("hello there")]));
    }

    #[test]
    fn text_hash_is_the_sha256_prefix_of_the_normalized_text() {
        use sha2::{Digest, Sha256};
        let d = doc(vec![para("a", "hello world")]);
        let want = hex(&Sha256::digest(b"hello world"))[..16].to_owned();
        assert_eq!(
            project(&d).block_index[&BlockKey::Path(vec![0])].text_hash,
            want
        );
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}

mod refs {
    use super::*;

    #[test]
    fn chips_cards_and_mentions_once_each_in_order() {
        let d = doc(vec![
            p(vec![
                chip("t-205", None),
                t(" "),
                mention("maya"),
                t(" "),
                chip("T-205", Some("again")),
            ]),
            node_a("entityCard", vec![], &[("ref", json!("AB-14"))]),
            p(vec![mention("jo"), t(" "), mention("maya")]),
        ]);
        let pr = project(&d);
        assert_eq!(pr.refs.entity_refs, ["T-205", "AB-14"]);
        assert_eq!(pr.refs.handles, ["maya", "jo"]);
    }

    #[test]
    fn nothing_comes_from_code() {
        let d = doc(vec![
            p(vec![text("[[T-205]] @maya", &m(&["code"]))]),
            node("codeBlock", vec![t("[[T-1]] @jo")]),
        ]);
        let pr = project(&d);
        assert!(pr.refs.entity_refs.is_empty());
        assert!(pr.refs.handles.is_empty());
    }
}

mod parts {
    use super::*;

    const LIMIT: usize = 32 * 1024;

    fn concat(pr: &wrapt_doc_format::Projection) -> String {
        pr.parts.iter().map(|p| p.text.as_str()).collect()
    }

    #[test]
    fn a_part_per_heading_and_the_intro_part() {
        let pr = project(&sample());
        let got: Vec<_> = pr
            .parts
            .iter()
            .map(|p| (p.anchor_id.as_deref(), p.heading.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                (Some("intro1"), ""),
                (Some("h1"), "Plan"),
                (Some("h2"), "Details")
            ]
        );
        assert_eq!(
            pr.parts[1].text,
            "Plan\nFirst paragraph with a chip and mention.\n"
        );
        assert_eq!(concat(&pr), pr.plain_text);
    }

    #[test]
    fn a_document_without_headings_has_only_the_intro_part() {
        let pr = project(&doc(vec![para("a", "x"), para("b", "y")]));
        assert_eq!(pr.parts.len(), 1);
        assert_eq!(pr.parts[0].anchor_id.as_deref(), Some("a"));
        assert_eq!(pr.parts[0].text, "x\ny");
    }

    #[test]
    fn an_empty_document_has_no_parts() {
        assert!(project(&doc(vec![p(vec![])])).parts.is_empty());
    }

    #[test]
    fn a_long_section_is_split_at_block_boundaries_in_parts_of_at_most_32_kib() {
        let line = "word ".repeat(1000); // 5000 bytes
        let mut blocks = vec![h(1, "h", "Long")];
        for i in 0..20 {
            blocks.push(para(&format!("b{i}"), &line));
        }
        let pr = project(&doc(blocks));
        assert!(pr.parts.len() >= 3);
        for part in &pr.parts {
            assert!(part.text.len() <= LIMIT);
            assert_eq!(part.heading, "Long");
        }
        assert_eq!(pr.parts[0].anchor_id.as_deref(), Some("h"));
        // later parts are anchored at their first block and never cut a block
        for part in &pr.parts[1..] {
            let id = part.anchor_id.as_deref().unwrap();
            assert!(id.starts_with('b'), "{id}");
            assert!(part.text.starts_with("word "));
        }
        assert_eq!(concat(&pr), pr.plain_text);
    }

    #[test]
    fn a_single_over_long_block_is_cut_at_character_boundaries() {
        // 3-byte characters, 40 KiB in one block: no cut may fall inside a character
        let big = "€".repeat(14_000); // 42,000 bytes
        let pr = project(&doc(vec![
            h(1, "h", "T"),
            para("big", &big),
            para("after", "tail"),
        ]));
        for part in &pr.parts {
            assert!(part.text.len() <= LIMIT);
        }
        assert_eq!(concat(&pr), pr.plain_text);
        assert!(pr.parts.len() >= 2);
        assert_eq!(pr.parts[0].anchor_id.as_deref(), Some("h"));
        // the continuation is anchored at the cut block
        assert_eq!(pr.parts[1].anchor_id.as_deref(), Some("big"));
        // the block after it follows in the last part
        assert!(pr.parts.last().unwrap().text.ends_with("tail"));
    }

    #[test]
    fn a_word_forty_kib_long_into_a_section_is_cut() {
        let word = "x".repeat(40 * 1024);
        let pr = project(&doc(vec![h(1, "h", "T"), para("w", &word)]));
        assert!(pr.parts.iter().all(|p| p.text.len() <= LIMIT));
        assert_eq!(concat(&pr), pr.plain_text);
    }

    #[test]
    fn many_sections_are_packed_when_there_would_be_more_than_199_parts() {
        let mut blocks = Vec::new();
        for i in 0..300 {
            blocks.push(h(2, &format!("h{i}"), &format!("Section {i}")));
            blocks.push(para(&format!("p{i}"), &format!("body of section {i}")));
        }
        let pr = project(&doc(blocks));
        assert!(pr.parts.len() <= 199);
        assert!(!pr.parts.is_empty());
        assert!(pr.parts.iter().all(|p| p.text.len() <= LIMIT));
        assert_eq!(concat(&pr), pr.plain_text);
        // each part is anchored at its first block and titled by the section it starts in
        assert_eq!(pr.parts[0].anchor_id.as_deref(), Some("h0"));
        assert_eq!(pr.parts[0].heading, "Section 0");
    }

    #[test]
    fn exactly_199_headings_stay_one_part_each() {
        let mut blocks = Vec::new();
        for i in 0..199 {
            blocks.push(h(2, &format!("h{i}"), &format!("S{i}")));
        }
        let pr = project(&doc(blocks));
        assert_eq!(pr.parts.len(), 199);
    }

    #[test]
    fn packed_parts_never_split_a_block() {
        let mut blocks = Vec::new();
        for i in 0..250 {
            blocks.push(h(2, &format!("h{i}"), &format!("S{i}")));
            blocks.push(para(&format!("p{i}"), &"y".repeat(20_000)));
        }
        let pr = project(&doc(blocks));
        // 250 × 20 KB cannot fit in 199 × 32 KiB without splitting, but each block fits in a part:
        // packing keeps blocks whole, so the text beyond 199 parts is not indexed
        assert_eq!(pr.parts.len(), 199);
        for part in &pr.parts {
            assert!(part.text.len() <= LIMIT);
        }
    }
}

mod ids {
    use super::*;

    #[test]
    fn new_block_ids_are_ten_lowercase_alphanumerics_and_differ() {
        let ids: Vec<String> = (0..200).map(|_| new_block_id()).collect();
        for id in &ids {
            assert_eq!(id.len(), 10);
            assert!(
                id.chars()
                    .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase()),
                "{id}"
            );
        }
        let unique: std::collections::BTreeSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len());
    }

    #[test]
    fn ensure_ids_fills_only_missing_ids_on_blocks() {
        let mut d = doc(vec![
            para("keep", "a"),
            p(vec![t("b")]),
            node_a("heading", vec![t("c")], &[("id", json!(null))]),
            node("bulletList", vec![node("listItem", vec![p(vec![t("d")])])]),
            node(
                "table",
                vec![node(
                    "tableRow",
                    vec![node("tableHeader", vec![p(vec![t("e")])])],
                )],
            ),
            node("futureBlock", vec![]),
        ]);
        let before = d.clone();
        let filled = ensure_ids(&mut d);
        assert_eq!(d.content[0].id(), Some("keep"));
        for (i, path) in [
            vec![1],
            vec![2],
            vec![3],
            vec![3, 0],
            vec![3, 0, 0],
            vec![4],
        ]
        .iter()
        .enumerate()
        {
            let mut n = &d;
            for k in path {
                n = &n.content[*k];
            }
            assert!(n.id().is_some(), "{i}: {path:?} has an id");
            assert_eq!(n.id().unwrap().len(), 10);
        }
        assert_eq!(filled, 7);
        // table rows, cells, cell paragraphs' parents, text and unknown nodes get none
        let row = &d.content[4].content[0];
        assert!(row.attrs.is_empty());
        assert!(row.content[0].attrs.is_empty());
        assert!(d.content[5].attrs.is_empty());
        assert!(d.content[1].content[0].attrs.is_empty());
        // a second run changes nothing
        let snapshot = d.clone();
        assert_eq!(ensure_ids(&mut d), 0);
        assert_eq!(d, snapshot);
        // the original had no id on those nodes, so the documents differ only in ids
        assert!(!before.json_eq(&d));
    }

    #[test]
    fn ids_are_not_duplicated_within_a_document() {
        let mut d = doc((0..200).map(|_| p(vec![t("x")])).collect());
        ensure_ids(&mut d);
        let ids: std::collections::BTreeSet<_> = d.content.iter().filter_map(Node::id).collect();
        assert_eq!(ids.len(), 200);
    }
}
