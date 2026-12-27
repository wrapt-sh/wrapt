//! One counterexample per step of `canonicalize` (WK0 plan 4.3; port of `canonicalize.test.ts`).
//! Each case asserts the canonical form, that canonicalizing again changes nothing, and that the
//! result is a valid `harness-doc` v1 document.

use serde_json::json;
use wrapt_doc_format::{Mark, Node, canonicalize, validate};

use crate::build::*;

fn canonical(input: &Node, expected: &Node) {
    let once = canonicalize(input);
    assert!(
        once.json_eq(expected),
        "canonical form differs\n got: {}\nwant: {}",
        once.to_json().unwrap(),
        expected.to_json().unwrap()
    );
    let twice = canonicalize(&once);
    assert_eq!(twice, once, "not idempotent");
    validate(&once).unwrap();
}

fn same(d: &Node) {
    canonical(d, d);
}

fn cell(content: Vec<Node>) -> Node {
    node("tableCell", vec![p(content)])
}
fn header(content: Vec<Node>) -> Node {
    node("tableHeader", vec![p(content)])
}
fn row(cells: Vec<Node>) -> Node {
    node("tableRow", cells)
}
fn embed(body: &str, language: &str) -> Node {
    node_a(
        "codeBlock",
        vec![text(body, &[])],
        &[("language", json!(language))],
    )
}
fn t(s: &str) -> Node {
    text(s, &[])
}
fn b(s: &str) -> Node {
    text(s, &m(&["bold"]))
}
fn item(s: &str) -> Node {
    node("listItem", vec![p(vec![t(s)])])
}

mod step_1_text_edges {
    use super::*;

    #[test]
    fn trims_a_paragraph_and_moves_a_mark_edge_outside_the_mark() {
        canonical(
            &doc(vec![p(vec![b("  hello "), t("world  ")])]),
            &doc(vec![p(vec![b("hello"), t(" world")])]),
        );
    }

    #[test]
    fn a_bold_mark_with_a_trailing_space_gives_the_space_to_the_text_after_it() {
        canonical(
            &doc(vec![p(vec![t("a "), b("b "), t("c")])]),
            &doc(vec![p(vec![t("a "), b("b"), t(" c")])]),
        );
    }

    #[test]
    fn whitespace_inside_a_mark_that_continues_stays() {
        canonical(
            &doc(vec![p(vec![
                b("a"),
                text(" ", &m(&["bold", "italic"])),
                b("b"),
            ])]),
            &doc(vec![p(vec![b("a b")])]),
        );
    }

    #[test]
    fn whitespace_between_hard_breaks_goes_and_edge_hard_breaks_go() {
        canonical(
            &doc(vec![p(vec![
                hard_break(),
                t(" a "),
                hard_break(),
                t(" b"),
                hard_break(),
            ])]),
            &doc(vec![p(vec![t("a"), hard_break(), t("b")])]),
        );
    }

    #[test]
    fn a_tab_outside_code_is_a_space() {
        canonical(
            &doc(vec![p(vec![t("a\tb")])]),
            &doc(vec![p(vec![t("a b")])]),
        );
    }

    #[test]
    fn merges_adjacent_text_with_equal_marks_and_sorts_marks_by_rank() {
        canonical(
            &doc(vec![p(vec![
                text("a", &m(&["italic", "bold"])),
                text("b", &m(&["bold", "italic"])),
            ])]),
            &doc(vec![p(vec![text("ab", &m(&["bold", "italic"]))])]),
        );
    }

    #[test]
    fn a_code_block_keeps_leading_spaces_a_tab_blank_lines_and_a_trailing_newline() {
        let code = node_a(
            "codeBlock",
            vec![t("  a\n\n\tb\n\n  \n")],
            &[("language", json!("js"))],
        );
        same(&doc(vec![code]));
    }

    #[test]
    fn a_code_span_at_a_block_edge_keeps_its_edge_spaces() {
        same(&doc(vec![p(vec![
            text(" a ", &m(&["code"])),
            t("x"),
            text(" b ", &m(&["code"])),
        ])]));
    }

    #[test]
    fn a_code_span_next_to_bold_text_with_a_space_between_them() {
        canonical(
            &doc(vec![p(vec![text("c", &m(&["code"])), b(" b")])]),
            &doc(vec![p(vec![text("c", &m(&["code"])), t(" "), b("b")])]),
        );
    }

    #[test]
    fn a_code_span_with_a_link_and_bold_keeps_edge_spaces_inside_the_span() {
        same(&doc(vec![p(vec![
            t("a "),
            text(
                " x ",
                &[
                    link("https://wrapt.example"),
                    Mark::new("bold"),
                    Mark::new("code"),
                ],
            ),
        ])]));
    }
}

mod step_2_empty_paragraphs {
    use super::*;

    #[test]
    fn between_blocks_they_go() {
        canonical(
            &doc(vec![
                p(vec![t("a")]),
                p(vec![]),
                node("horizontalRule", vec![]),
                p(vec![]),
            ]),
            &doc(vec![p(vec![t("a")]), node("horizontalRule", vec![])]),
        );
    }

    #[test]
    fn an_otherwise_empty_document_or_container_keeps_one() {
        canonical(&doc(vec![p(vec![]), p(vec![])]), &doc(vec![p(vec![])]));
        canonical(
            &doc(vec![node("blockquote", vec![p(vec![]), p(vec![])])]),
            &doc(vec![node("blockquote", vec![p(vec![])])]),
        );
    }

    #[test]
    fn a_list_item_keeps_the_empty_first_paragraph_its_block_needs() {
        let kept = doc(vec![node(
            "bulletList",
            vec![node(
                "listItem",
                vec![p(vec![]), node("codeBlock", vec![t("x")])],
            )],
        )]);
        same(&kept);
        canonical(
            &doc(vec![node(
                "bulletList",
                vec![node("listItem", vec![p(vec![]), p(vec![t("x")])])],
            )]),
            &doc(vec![node(
                "bulletList",
                vec![node("listItem", vec![p(vec![t("x")])])],
            )]),
        );
    }
}

mod step_3_adjacent_lists {
    use super::*;

    #[test]
    fn merge_into_the_first_whatever_separated_them() {
        canonical(
            &doc(vec![
                node("bulletList", vec![item("a")]),
                node("bulletList", vec![item("b")]),
            ]),
            &doc(vec![node("bulletList", vec![item("a"), item("b")])]),
        );
        canonical(
            &doc(vec![
                node("bulletList", vec![item("a")]),
                p(vec![]),
                node("bulletList", vec![item("b")]),
            ]),
            &doc(vec![node("bulletList", vec![item("a"), item("b")])]),
        );
        canonical(
            &doc(vec![
                node_a("orderedList", vec![item("a")], &[("start", json!(3))]),
                node_a("orderedList", vec![item("b")], &[("start", json!(9))]),
            ]),
            &doc(vec![node_a(
                "orderedList",
                vec![item("a"), item("b")],
                &[("start", json!(3))],
            )]),
        );
        let task = |s: &str| node("taskItem", vec![p(vec![t(s)])]);
        canonical(
            &doc(vec![
                node("taskList", vec![task("a")]),
                node("taskList", vec![task("b")]),
            ]),
            &doc(vec![node("taskList", vec![task("a"), task("b")])]),
        );
    }

    #[test]
    fn lists_of_different_kinds_stay_apart() {
        same(&doc(vec![
            node("bulletList", vec![item("a")]),
            node("orderedList", vec![item("b")]),
            node("taskList", vec![node("taskItem", vec![p(vec![t("c")])])]),
        ]));
    }
}

mod step_4_tables {
    use super::*;

    #[test]
    fn a_headerless_table_gets_a_header_row_and_other_rows_are_body_cells() {
        canonical(
            &doc(vec![node(
                "table",
                vec![
                    row(vec![cell(vec![t("a")]), cell(vec![t("b")])]),
                    row(vec![header(vec![t("c")]), cell(vec![t("d")])]),
                ],
            )]),
            &doc(vec![node(
                "table",
                vec![
                    row(vec![header(vec![t("a")]), header(vec![t("b")])]),
                    row(vec![cell(vec![t("c")]), cell(vec![t("d")])]),
                ],
            )]),
        );
    }

    #[test]
    fn merged_cells_split_and_ragged_rows_are_padded() {
        canonical(
            &doc(vec![node(
                "table",
                vec![
                    row(vec![
                        node_a(
                            "tableHeader",
                            vec![p(vec![t("a")])],
                            &[("colspan", json!(2))],
                        ),
                        header(vec![t("b")]),
                    ]),
                    row(vec![cell(vec![t("c")])]),
                ],
            )]),
            &doc(vec![node(
                "table",
                vec![
                    row(vec![
                        header(vec![t("a")]),
                        header(vec![]),
                        header(vec![t("b")]),
                    ]),
                    row(vec![cell(vec![t("c")]), cell(vec![]), cell(vec![])]),
                ],
            )]),
        );
        canonical(
            &doc(vec![node(
                "table",
                vec![
                    row(vec![header(vec![t("a")]), header(vec![t("b")])]),
                    row(vec![
                        node_a("tableCell", vec![p(vec![t("x")])], &[("rowspan", json!(2))]),
                        cell(vec![t("y")]),
                    ]),
                    row(vec![cell(vec![t("z")])]),
                ],
            )]),
            &doc(vec![node(
                "table",
                vec![
                    row(vec![header(vec![t("a")]), header(vec![t("b")])]),
                    row(vec![cell(vec![t("x")]), cell(vec![t("y")])]),
                    row(vec![cell(vec![]), cell(vec![t("z")])]),
                ],
            )]),
        );
    }

    #[test]
    fn a_column_takes_the_align_of_its_first_cell() {
        canonical(
            &doc(vec![node(
                "table",
                vec![
                    row(vec![
                        node_a(
                            "tableHeader",
                            vec![p(vec![t("a")])],
                            &[("align", json!("right"))],
                        ),
                        header(vec![t("b")]),
                    ]),
                    row(vec![
                        node_a(
                            "tableCell",
                            vec![p(vec![t("x")])],
                            &[("align", json!("left"))],
                        ),
                        node_a(
                            "tableCell",
                            vec![p(vec![t("y")])],
                            &[("align", json!("center"))],
                        ),
                    ]),
                ],
            )]),
            &doc(vec![node(
                "table",
                vec![
                    row(vec![
                        node_a(
                            "tableHeader",
                            vec![p(vec![t("a")])],
                            &[("align", json!("right"))],
                        ),
                        header(vec![t("b")]),
                    ]),
                    row(vec![
                        node_a(
                            "tableCell",
                            vec![p(vec![t("x")])],
                            &[("align", json!("right"))],
                        ),
                        cell(vec![t("y")]),
                    ]),
                ],
            )]),
        );
    }

    #[test]
    fn hard_breaks_in_cells_survive() {
        same(&doc(vec![node(
            "table",
            vec![row(vec![header(vec![t("a"), hard_break(), t("b")])])],
        )]));
    }

    #[test]
    fn a_table_without_rows_gets_one_empty_header_cell() {
        canonical(
            &doc(vec![node("table", vec![])]),
            &doc(vec![node("table", vec![row(vec![header(vec![])])])]),
        );
    }
}

mod step_5_headings {
    use super::*;

    #[test]
    fn level_5_becomes_3_and_a_hard_break_becomes_a_space() {
        canonical(
            &doc(vec![node_a(
                "heading",
                vec![t("a"), hard_break(), t("b")],
                &[("level", json!(5))],
            )]),
            &doc(vec![node_a(
                "heading",
                vec![t("a b")],
                &[("level", json!(3))],
            )]),
        );
    }
}

mod step_6_chip_labels {
    use super::*;

    #[test]
    fn a_label_adr_0008_rejects_is_dropped() {
        let long = "a".repeat(201);
        for bad in [
            "",
            "   ",
            "x]]y",
            "two\nlines",
            long.as_str(),
            "ends with ]",
        ] {
            canonical(
                &doc(vec![p(vec![chip("T-205", Some(bad))])]),
                &doc(vec![p(vec![chip("T-205", None)])]),
            );
        }
    }

    #[test]
    fn a_valid_label_is_trimmed_and_may_hold_a_pipe() {
        canonical(
            &doc(vec![p(vec![chip("T-205", Some("  east | west  "))])]),
            &doc(vec![p(vec![chip("T-205", Some("east | west"))])]),
        );
        let ok = "a".repeat(200);
        same(&doc(vec![p(vec![chip("T-205", Some(&ok))])]));
    }

    #[test]
    fn a_ref_the_grammar_rejects_becomes_its_text_and_a_ref_is_canonical() {
        canonical(
            &doc(vec![p(vec![chip("nope", Some("x"))])]),
            &doc(vec![p(vec![t("x")])]),
        );
        canonical(
            &doc(vec![p(vec![chip("t-205", None)])]),
            &doc(vec![p(vec![chip("T-205", None)])]),
        );
    }

    #[test]
    fn a_chip_carries_no_link_or_code_mark() {
        let mut dirty = chip("T-205", None);
        dirty.marks = vec![link("/x"), Mark::new("code"), Mark::new("bold")];
        let mut clean = chip("T-205", None);
        clean.marks = vec![Mark::new("bold")];
        canonical(&doc(vec![p(vec![dirty])]), &doc(vec![p(vec![clean])]));
    }

    #[test]
    fn inside_a_table_cell_a_backslash_before_a_pipe_cannot_be_written_so_the_label_goes() {
        canonical(
            &doc(vec![node(
                "table",
                vec![row(vec![header(vec![chip("T-205", Some("a\\|b"))])])],
            )]),
            &doc(vec![node(
                "table",
                vec![row(vec![header(vec![chip("T-205", None)])])],
            )]),
        );
    }
}

mod step_7_links {
    use super::*;

    #[test]
    fn a_link_whose_href_is_not_allowed_is_removed_and_its_text_stays() {
        canonical(
            &doc(vec![p(vec![
                text("a", &[link("javascript:alert(1)")]),
                text("b", &[link("data:text/html,x")]),
                text("c", &[link("//evil.example")]),
                text("d", &[link("/ok")]),
            ])]),
            &doc(vec![p(vec![t("abc"), text("d", &[link("/ok")])])]),
        );
    }

    #[test]
    fn a_paragraph_that_is_one_wrapt_file_link_is_a_file_block() {
        let id = "0190c5e0-aaaa-7bbb-8ccc-0123456789ab";
        canonical(
            &doc(vec![p(vec![text(
                "report.pdf",
                &[link(&format!("harness-file:{id}"))],
            )])]),
            &doc(vec![node_a(
                "harnessFile",
                vec![],
                &[("file_id", json!(id)), ("name", json!("report.pdf"))],
            )]),
        );
        same(&doc(vec![p(vec![
            t("see "),
            text("report.pdf", &[link(&format!("harness-file:{id}"))]),
        ])]));
    }
}

mod step_8_line_breaks {
    use super::*;

    #[test]
    fn outside_code_they_become_hard_breaks() {
        canonical(
            &doc(vec![p(vec![t("a\nb\r\nc")])]),
            &doc(vec![p(vec![
                t("a"),
                hard_break(),
                t("b"),
                hard_break(),
                t("c"),
            ])]),
        );
    }

    #[test]
    fn inside_a_code_span_they_become_a_single_space() {
        canonical(
            &doc(vec![p(vec![text("a\nb", &m(&["code"]))])]),
            &doc(vec![p(vec![text("a b", &m(&["code"]))])]),
        );
    }
}

mod step_9_reserved_fences {
    use super::*;

    fn card(r: &str) -> Node {
        node_a("entityCard", vec![], &[("ref", json!(r))])
    }

    #[test]
    fn a_wrapt_embed_code_block_with_a_valid_ref_is_a_card() {
        canonical(
            &doc(vec![embed("T-205", "harness-embed")]),
            &doc(vec![card("T-205")]),
        );
        canonical(
            &doc(vec![embed("t-205\n", "harness-embed")]),
            &doc(vec![card("T-205")]),
        );
    }

    #[test]
    fn with_another_body_it_stays_code() {
        same(&doc(vec![embed("not a ref", "harness-embed")]));
    }

    #[test]
    fn a_wrapt_subpage_code_block_with_a_page_key_is_a_child_page() {
        canonical(
            &doc(vec![embed("N-12", "harness-subpage")]),
            &doc(vec![node_a(
                "childPage",
                vec![],
                &[("note_id", json!("N-12"))],
            )]),
        );
        same(&doc(vec![embed("T-12", "harness-subpage")]));
    }

    #[test]
    fn a_card_or_child_page_with_an_invalid_ref_is_written_as_the_code_block_it_reads_as() {
        canonical(
            &doc(vec![node_a(
                "entityCard",
                vec![],
                &[("ref", json!("bad ref"))],
            )]),
            &doc(vec![embed("bad ref", "harness-embed")]),
        );
        canonical(
            &doc(vec![node_a(
                "childPage",
                vec![],
                &[("note_id", json!("T-5"))],
            )]),
            &doc(vec![embed("T-5", "harness-subpage")]),
        );
    }
}

mod mentions {
    use super::*;

    #[test]
    fn a_mention_next_to_a_word_character_becomes_text() {
        canonical(
            &doc(vec![p(vec![t("maya"), mention("jo")])]),
            &doc(vec![p(vec![t("maya@jo")])]),
        );
        canonical(
            &doc(vec![p(vec![mention("jo"), t("x")])]),
            &doc(vec![p(vec![t("@jox")])]),
        );
        canonical(
            &doc(vec![p(vec![mention("a"), mention("b")])]),
            &doc(vec![p(vec![t("@a@b")])]),
        );
    }

    #[test]
    fn a_mention_followed_by_sentence_punctuation_stays() {
        same(&doc(vec![p(vec![t("hi "), mention("jo"), t(".")])]));
    }

    #[test]
    fn an_invalid_handle_becomes_text_and_user_id_is_not_carried() {
        canonical(
            &doc(vec![p(vec![mention("a b")])]),
            &doc(vec![p(vec![t("@a b")])]),
        );
        canonical(
            &doc(vec![p(vec![
                mention("jo").attr("user_id", "0190c5e0-aaaa-7bbb-8ccc-0123456789ab"),
            ])]),
            &doc(vec![p(vec![mention("jo")])]),
        );
    }
}

mod attributes_and_blocks {
    use super::*;

    #[test]
    fn attributes_at_their_default_are_omitted_and_block_ids_are_kept() {
        canonical(
            &doc(vec![
                node_a(
                    "heading",
                    vec![t("a")],
                    &[("level", json!(1)), ("id", json!("abc"))],
                ),
                node_a("orderedList", vec![item("b")], &[("start", json!(1))]),
                node_a(
                    "callout",
                    vec![p(vec![t("c")])],
                    &[("variant", json!("info"))],
                ),
                node_a("codeBlock", vec![t("d")], &[("language", json!(null))]),
            ]),
            &doc(vec![
                node_a("heading", vec![t("a")], &[("id", json!("abc"))]),
                node("orderedList", vec![item("b")]),
                node("callout", vec![p(vec![t("c")])]),
                node("codeBlock", vec![t("d")]),
            ]),
        );
    }

    #[test]
    fn a_task_item_that_is_only_an_empty_paragraph_stays() {
        same(&doc(vec![node(
            "taskList",
            vec![
                node("taskItem", vec![p(vec![])]),
                node_a(
                    "taskItem",
                    vec![p(vec![t("x")])],
                    &[("checked", json!(true))],
                ),
            ],
        )]));
    }

    #[test]
    fn a_code_block_language_that_cannot_be_an_info_string_is_dropped() {
        canonical(
            &doc(vec![node_a(
                "codeBlock",
                vec![t("x")],
                &[("language", json!("a b"))],
            )]),
            &doc(vec![node("codeBlock", vec![t("x")])]),
        );
    }

    #[test]
    fn a_details_summary_is_plain_one_line_text() {
        canonical(
            &doc(vec![node(
                "details",
                vec![
                    node("detailsSummary", vec![text("A\nB", &m(&["bold"]))]),
                    node("detailsContent", vec![p(vec![]), p(vec![t("x")])]),
                ],
            )]),
            &doc(vec![node(
                "details",
                vec![
                    node("detailsSummary", vec![t("A B")]),
                    node("detailsContent", vec![p(vec![t("x")])]),
                ],
            )]),
        );
    }

    #[test]
    fn tabs_in_code_inside_a_list_item_become_four_spaces() {
        canonical(
            &doc(vec![node(
                "bulletList",
                vec![node(
                    "listItem",
                    vec![p(vec![t("a")]), node("codeBlock", vec![t("\tx")])],
                )],
            )]),
            &doc(vec![node(
                "bulletList",
                vec![node(
                    "listItem",
                    vec![p(vec![t("a")]), node("codeBlock", vec![t("    x")])],
                )],
            )]),
        );
        same(&doc(vec![node("codeBlock", vec![t("\tx")])]));
    }

    #[test]
    fn an_image_alt_caption_and_file_name_are_single_lines() {
        let id = "0190c5e0-aaaa-7bbb-8ccc-0123456789ab";
        canonical(
            &doc(vec![
                node_a(
                    "harnessImage",
                    vec![],
                    &[
                        ("file_id", json!(id)),
                        ("alt", json!(" a\nb ")),
                        ("caption", json!("\n")),
                    ],
                ),
                node_a(
                    "harnessFile",
                    vec![],
                    &[("file_id", json!(id)), ("name", json!("x\ny"))],
                ),
            ]),
            &doc(vec![
                node_a(
                    "harnessImage",
                    vec![],
                    &[("file_id", json!(id)), ("alt", json!("a b"))],
                ),
                node_a(
                    "harnessFile",
                    vec![],
                    &[("file_id", json!(id)), ("name", json!("x y"))],
                ),
            ]),
        );
    }

    #[test]
    fn inside_a_table_cell_code_with_a_backslash_before_a_pipe_loses_its_code_mark() {
        canonical(
            &doc(vec![node(
                "table",
                vec![row(vec![header(vec![text("a\\|b", &m(&["code"]))])])],
            )]),
            &doc(vec![node(
                "table",
                vec![row(vec![header(vec![t("a\\|b")])])],
            )]),
        );
    }

    #[test]
    fn unknown_marks_are_dropped_and_unknown_nodes_pass_through_untouched() {
        canonical(
            &doc(vec![p(vec![text("x", &[Mark::new("sparkle")])])]),
            &doc(vec![p(vec![t("x")])]),
        );
        let unknown = node_a(
            "futureBlock",
            vec![p(vec![t("  keep  ")])],
            &[("shiny", json!(true))],
        );
        let out = canonicalize(&doc(vec![unknown.clone()]));
        assert_eq!(out.content, vec![unknown]);
    }

    #[test]
    fn yjs_identities_follow_their_nodes() {
        use wrapt_doc_format::YId;
        let mut first = node("bulletList", vec![item("a")]);
        first.yid = Some(YId {
            client: 1,
            clock: 1,
        });
        let mut second = node("bulletList", vec![item("b")]);
        second.yid = Some(YId {
            client: 1,
            clock: 9,
        });
        let mut para = p(vec![t("  x ")]);
        para.yid = Some(YId {
            client: 2,
            clock: 5,
        });
        let out = canonicalize(&doc(vec![first, second, para]));
        assert_eq!(
            out.content[0].yid,
            Some(YId {
                client: 1,
                clock: 1
            })
        );
        assert_eq!(
            out.content[1].yid,
            Some(YId {
                client: 2,
                clock: 5
            })
        );
    }
}
