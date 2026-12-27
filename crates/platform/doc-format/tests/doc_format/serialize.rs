//! Each canonical rule and each escaping rule of WK0 plan 4.3, on hand-built documents (port of
//! `serialize.test.ts`; the parse half of those cases is Group B's), plus block-id markers,
//! placeholders and the source map.

use serde_json::json;
use wrapt_doc_format::{Mark, Node, SerializeOptions, serialize};

use crate::build::*;

fn md(d: &Node) -> String {
    serialize(d, &SerializeOptions::default()).markdown
}

/// The Markdown of one paragraph's content, without the final newline.
fn line(content: Vec<Node>) -> String {
    md(&doc(vec![p(content)])).trim_end_matches('\n').to_owned()
}

/// Unmarked text through the serializer.
fn esc(value: &str) -> String {
    md(&doc(vec![p(vec![text(value, &[])])]))
}

fn t(s: &str) -> Node {
    text(s, &[])
}
fn li(content: Vec<Node>) -> Node {
    node("listItem", content)
}
fn cell(content: Vec<Node>) -> Node {
    node("tableCell", vec![p(content)])
}
fn header(align: Option<&str>, content: Vec<Node>) -> Node {
    match align {
        Some(a) => node_a("tableHeader", vec![p(content)], &[("align", json!(a))]),
        None => node("tableHeader", vec![p(content)]),
    }
}
fn code(s: &str) -> Node {
    node("codeBlock", vec![t(s)])
}

mod blocks {
    use super::*;

    #[test]
    fn an_empty_document_or_one_empty_paragraph_is_the_empty_string() {
        assert_eq!(md(&doc(vec![p(vec![])])), "");
    }

    #[test]
    fn blocks_are_separated_by_one_blank_line_and_the_output_ends_with_one_newline() {
        assert_eq!(
            md(&doc(vec![
                p(vec![t("a")]),
                p(vec![t("b")]),
                node("horizontalRule", vec![])
            ])),
            "a\n\nb\n\n---\n"
        );
    }

    #[test]
    fn headings_are_atx_empty_is_the_bare_marker_and_a_trailing_hash_run_is_escaped() {
        assert_eq!(
            md(&doc(vec![
                node("heading", vec![t("a")]),
                node_a("heading", vec![t("b")], &[("level", json!(2))])
            ])),
            "# a\n\n## b\n"
        );
        assert_eq!(
            md(&doc(vec![node_a(
                "heading",
                vec![],
                &[("level", json!(3))]
            )])),
            "###\n"
        );
        assert_eq!(md(&doc(vec![node("heading", vec![t("C #")])])), "# C \\#\n");
        assert_eq!(md(&doc(vec![node("heading", vec![t("#")])])), "# \\#\n");
    }

    #[test]
    fn bullet_ordered_and_task_lists_nested_to_the_content_column() {
        let d = doc(vec![
            node(
                "bulletList",
                vec![li(vec![
                    p(vec![t("a")]),
                    node("bulletList", vec![li(vec![p(vec![t("b")])])]),
                ])],
            ),
            node_a(
                "orderedList",
                vec![li(vec![p(vec![t("c")])]), li(vec![p(vec![t("d")])])],
                &[("start", json!(9))],
            ),
            node(
                "taskList",
                vec![
                    node_a(
                        "taskItem",
                        vec![p(vec![t("e")])],
                        &[("checked", json!(true))],
                    ),
                    node("taskItem", vec![p(vec![])]),
                ],
            ),
        ]);
        assert_eq!(md(&d), "- a\n\n  - b\n\n9. c\n10. d\n\n- [x] e\n- [ ]\n");
        let ten = doc(vec![node_a(
            "orderedList",
            vec![li(vec![
                p(vec![t("a")]),
                node("bulletList", vec![li(vec![p(vec![t("b")])])]),
            ])],
            &[("start", json!(10))],
        )]);
        assert_eq!(md(&ten), "10. a\n\n    - b\n");
    }

    #[test]
    fn a_list_with_an_item_of_several_blocks_is_loose() {
        let d = doc(vec![node(
            "bulletList",
            vec![
                li(vec![p(vec![t("a")]), p(vec![t("b")])]),
                li(vec![p(vec![t("c")])]),
            ],
        )]);
        assert_eq!(md(&d), "- a\n\n  b\n\n- c\n");
    }

    #[test]
    fn an_empty_item_is_its_bare_marker_and_one_that_starts_with_a_block_follows() {
        assert_eq!(
            md(&doc(vec![node(
                "bulletList",
                vec![li(vec![p(vec![])]), li(vec![p(vec![t("a")])])]
            )])),
            "-\n- a\n"
        );
        assert_eq!(
            md(&doc(vec![node(
                "bulletList",
                vec![li(vec![p(vec![]), code("x")])]
            )])),
            "-\n  ```\n  x\n  ```\n"
        );
        assert_eq!(
            md(&doc(vec![node(
                "taskList",
                vec![node("taskItem", vec![p(vec![]), code("x")])]
            )])),
            "- [ ]\n\n  ```\n  x\n  ```\n"
        );
    }

    #[test]
    fn code_blocks_use_backtick_fences_longer_than_any_run_inside() {
        assert_eq!(
            md(&doc(vec![node_a(
                "codeBlock",
                vec![t("a")],
                &[("language", json!("js"))]
            )])),
            "```js\na\n```\n"
        );
        assert_eq!(md(&doc(vec![code("```\nx")])), "````\n```\nx\n````\n");
        assert_eq!(md(&doc(vec![node("codeBlock", vec![])])), "```\n```\n");
    }

    #[test]
    fn a_code_block_keeps_leading_spaces_tabs_blank_lines_and_a_trailing_newline() {
        let d = doc(vec![node_a(
            "codeBlock",
            vec![t("  a\n\n\tb\n")],
            &[("language", json!("x"))],
        )]);
        assert_eq!(md(&d), "```x\n  a\n\n\tb\n\n```\n");
    }

    #[test]
    fn code_inside_a_list_or_a_quote_gets_the_container_prefix_on_every_line() {
        assert_eq!(
            md(&doc(vec![node(
                "bulletList",
                vec![li(vec![p(vec![t("a")]), code("x\n\ny")])]
            )])),
            "- a\n\n  ```\n  x\n\n  y\n  ```\n"
        );
        assert_eq!(
            md(&doc(vec![node("blockquote", vec![code("x\n\ny")])])),
            "> ```\n> x\n>\n> y\n> ```\n"
        );
    }

    #[test]
    fn blockquotes_and_callouts_prefix_every_line() {
        assert_eq!(
            md(&doc(vec![node(
                "blockquote",
                vec![p(vec![t("a")]), p(vec![t("b")])]
            )])),
            "> a\n>\n> b\n"
        );
        assert_eq!(
            md(&doc(vec![node(
                "blockquote",
                vec![node("blockquote", vec![p(vec![t("a")])])]
            )])),
            "> > a\n"
        );
        assert_eq!(
            md(&doc(vec![node("callout", vec![p(vec![t("a")])])])),
            "> [!NOTE]\n> a\n"
        );
        for (variant, tag) in [
            ("success", "TIP"),
            ("warning", "WARNING"),
            ("danger", "CAUTION"),
        ] {
            assert_eq!(
                md(&doc(vec![node_a(
                    "callout",
                    vec![p(vec![t("a")])],
                    &[("variant", json!(variant))]
                )])),
                format!("> [!{tag}]\n> a\n")
            );
        }
        assert_eq!(
            md(&doc(vec![node(
                "callout",
                vec![node("bulletList", vec![li(vec![p(vec![t("a")])])])]
            )])),
            "> [!NOTE]\n>\n> - a\n"
        );
    }

    #[test]
    fn details_summary_is_html_escaped_with_a_blank_line_around_the_body() {
        let d = doc(vec![node(
            "details",
            vec![
                node("detailsSummary", vec![t("A & B <c>")]),
                node("detailsContent", vec![p(vec![t("x")])]),
            ],
        )]);
        assert_eq!(
            md(&d),
            "<details>\n<summary>A &amp; B &lt;c&gt;</summary>\n\nx\n\n</details>\n"
        );
    }

    #[test]
    fn cards_child_pages_and_files() {
        let id = "0190c5e0-aaaa-7bbb-8ccc-0123456789ab";
        let d = doc(vec![
            node_a("entityCard", vec![], &[("ref", json!("T-205"))]),
            node_a("childPage", vec![], &[("note_id", json!("N-12"))]),
            node_a(
                "harnessImage",
                vec![],
                &[
                    ("file_id", json!(id)),
                    ("alt", json!("A *cat*")),
                    ("caption", json!("The \"cat\"")),
                ],
            ),
            node_a("harnessImage", vec![], &[("file_id", json!(id))]),
            node_a(
                "harnessFile",
                vec![],
                &[("file_id", json!(id)), ("name", json!("a [b].pdf"))],
            ),
        ]);
        assert_eq!(
            md(&d),
            format!(
                "```harness-embed\nT-205\n```\n\n```harness-subpage\nN-12\n```\n\n\
                 ![A \\*cat\\*](harness-file:{id} \"The \\\"cat\\\"\")\n\n![](harness-file:{id})\n\n\
                 [a \\[b\\].pdf](harness-file:{id})\n"
            )
        );
    }
}

mod tables {
    use super::*;

    #[test]
    fn gfm_with_pipes_the_delimiter_row_from_the_header_align_and_escapes_in_cells() {
        let table = node(
            "table",
            vec![
                node(
                    "tableRow",
                    vec![
                        header(Some("left"), vec![t("a")]),
                        header(Some("center"), vec![t("b")]),
                        header(Some("right"), vec![t("c")]),
                        header(None, vec![t("d")]),
                    ],
                ),
                node(
                    "tableRow",
                    vec![
                        cell(vec![t("x | y")]),
                        cell(vec![t("p"), hard_break(), t("q")]),
                        cell(vec![]),
                        cell(vec![text("c|d", &m(&["code"]))]),
                    ],
                ),
            ],
        );
        assert_eq!(
            md(&doc(vec![table])),
            "| a | b | c | d |\n| :--- | :---: | ---: | --- |\n| x \\| y | p<br>q | | `c\\|d` |\n"
        );
    }

    #[test]
    fn chip_labels_with_a_pipe_are_escaped_in_a_cell_raw_outside() {
        assert_eq!(
            line(vec![chip("T-205", Some("east | west"))]),
            "[[T-205|east | west]]"
        );
        let table = node(
            "table",
            vec![node(
                "tableRow",
                vec![header(None, vec![chip("T-205", Some("east | west"))])],
            )],
        );
        assert_eq!(
            md(&doc(vec![table])),
            "| [[T-205\\|east \\| west]] |\n| --- |\n"
        );
    }

    #[test]
    fn a_pipe_inside_a_cell_is_escaped() {
        let table = node(
            "table",
            vec![node("tableRow", vec![header(None, vec![t("a | b")])])],
        );
        assert_eq!(md(&doc(vec![table])), "| a \\| b |\n| --- |\n");
    }
}

mod marks {
    use super::*;

    #[test]
    fn delimiters() {
        assert_eq!(
            line(vec![
                text("a", &m(&["bold"])),
                t(" "),
                text("b", &m(&["italic"])),
                t(" "),
                text("c", &m(&["strike"]))
            ]),
            "**a** *b* ~~c~~"
        );
        assert_eq!(
            line(vec![
                text("a", &m(&["underline"])),
                t(" "),
                text("b", &m(&["highlight"]))
            ]),
            "<u>a</u> ==b=="
        );
    }

    #[test]
    fn nesting_link_underline_highlight_outside_code_innermost() {
        assert_eq!(
            line(vec![text(
                "a",
                &[
                    link("/x"),
                    Mark::new("bold"),
                    Mark::new("italic"),
                    Mark::new("code")
                ]
            )]),
            "[***`a`***](/x)"
        );
        assert_eq!(
            line(vec![text("a", &m(&["underline", "bold"]))]),
            "<u>**a**</u>"
        );
        assert_eq!(
            line(vec![text("a", &m(&["bold", "highlight"]))]),
            "==**a**=="
        );
    }

    #[test]
    fn a_mark_that_continues_over_another_keeps_the_longer_one_outside() {
        let overlap = doc(vec![p(vec![
            text("a", &m(&["bold"])),
            text("b", &m(&["bold", "italic"])),
            text("c", &m(&["italic"])),
        ])]);
        assert_eq!(md(&overlap), "**a*****b**c*\n");
        assert_eq!(
            line(vec![
                text("a", &m(&["bold"])),
                text("b", &m(&["bold", "italic"])),
                text("c", &m(&["bold"]))
            ]),
            "**a*b*c**"
        );
    }

    #[test]
    fn inline_code_a_run_longer_than_any_inside_padded_by_the_commonmark_rule() {
        let code = |s: &str| line(vec![text(s, &m(&["code"]))]);
        assert_eq!(code("a"), "`a`");
        assert_eq!(code("a`b"), "``a`b``");
        assert_eq!(code("`a"), "`` `a ``");
        assert_eq!(code("a`"), "`` a` ``");
        assert_eq!(code(" a "), "`  a  `");
        assert_eq!(code(" a"), "` a`");
        assert_eq!(code("a\\"), "` a\\ `");
        assert_eq!(code("   "), "`   `");
        assert_eq!(code(" \u{a0} "), "`  \u{a0}  `");
    }

    #[test]
    fn hard_breaks_are_a_backslash_and_a_newline() {
        assert_eq!(line(vec![t("a"), hard_break(), t("b")]), "a\\\nb");
    }

    #[test]
    fn chips_and_mentions() {
        assert_eq!(
            line(vec![
                chip("T-205", None),
                t(" "),
                chip("t-205", Some("the task")),
                t(" "),
                mention("maya")
            ]),
            "[[T-205]] [[T-205|the task]] @maya"
        );
    }
}

mod links {
    use super::*;

    fn l(text_: &str, href: &str) -> String {
        line(vec![text(text_, &[link(href)])])
    }

    #[test]
    fn angle_href_for_a_valid_absolute_link_whose_text_equals_the_href() {
        assert_eq!(
            l("https://wrapt.example/a", "https://wrapt.example/a"),
            "<https://wrapt.example/a>"
        );
        assert_eq!(
            l("http://x.example", "http://x.example"),
            "<http://x.example>"
        );
    }

    #[test]
    fn mailto_autolinks_compare_without_the_scheme() {
        assert_eq!(
            l("maya@wrapt.example", "mailto:maya@wrapt.example"),
            "<maya@wrapt.example>"
        );
        assert_eq!(
            l("mailto:maya@wrapt.example", "mailto:maya@wrapt.example"),
            "<mailto:maya@wrapt.example>"
        );
    }

    #[test]
    fn a_relative_link_whose_text_equals_its_href_keeps_the_bracket_form() {
        assert_eq!(
            l("/notes/N-12", "/notes/N-12"),
            "[/notes/N-12](/notes/N-12)"
        );
    }

    #[test]
    fn text_that_differs_or_other_marks_use_the_bracket_form() {
        assert_eq!(
            l("docs", "https://wrapt.example/a"),
            "[docs](https://wrapt.example/a)"
        );
        assert_eq!(
            line(vec![text(
                "https://wrapt.example/a",
                &[link("https://wrapt.example/a"), Mark::new("bold")]
            )]),
            "[**https\\://wrapt.example/a**](https://wrapt.example/a)"
        );
    }

    #[test]
    fn a_destination_in_angle_form_when_it_has_spaces_unbalanced_parens_or_a_backslash() {
        assert_eq!(
            l("a", "https://wrapt.example/a b"),
            "[a](<https://wrapt.example/a b>)"
        );
        assert_eq!(l("a", "/a(b"), "[a](</a(b>)");
        assert_eq!(l("a", "/a(b)c"), "[a](/a(b)c)");
        assert_eq!(l("a", "/a\\b"), "[a](</a\\\\b>)");
    }

    #[test]
    fn a_link_whose_href_is_not_allowed_is_written_as_plain_text() {
        assert_eq!(l("a", "javascript:alert(1)"), "a");
        assert_eq!(
            line(vec![text("a", &[link("data:text/html,x")]), t(" b")]),
            "a b"
        );
    }
}

mod escaping {
    use super::*;

    #[test]
    fn always_backslash_backtick_star_brackets_and_tilde() {
        assert_eq!(
            esc("\\ ` * [ ] ~ ~~x~~ ~literal~"),
            "\\\\ \\` \\* \\[ \\] \\~ \\~\\~x\\~\\~ \\~literal\\~\n"
        );
    }

    #[test]
    fn underscore_unless_both_neighbours_are_letters_or_digits() {
        assert_eq!(
            esc("snake_case _x_ a_ _b __c__ 1_2"),
            "snake_case \\_x\\_ a\\_ \\_b \\_\\_c\\_\\_ 1_2\n"
        );
    }

    #[test]
    fn equals_in_a_run_of_two_or_more_and_at_the_edges_of_the_text() {
        assert_eq!(
            esc("a = b ==x== === a==b"),
            "a = b \\=\\=x\\=\\= \\=\\=\\= a\\=\\=b\n"
        );
        assert_eq!(esc("="), "\\=\n");
    }

    #[test]
    fn gfm_autolink_triggers() {
        assert_eq!(
            esc("https://wrapt.example http://x.example ftp://x.example HTTPS://X.EXAMPLE"),
            "https\\://wrapt.example http\\://x.example ftp\\://x.example HTTPS\\://X.EXAMPLE\n"
        );
        assert_eq!(esc("www.wrapt.example"), "www\\.wrapt.example\n");
        assert_eq!(esc("maya@wrapt.example"), "maya\\@wrapt.example\n");
        assert_eq!(esc("a@b x.y+z@w.example"), "a\\@b x.y+z\\@w.example\n");
    }

    #[test]
    fn less_than_before_a_tag_like_character_and_ampersand_before_an_entity() {
        assert_eq!(
            esc("<p>x</p> </a> <!-- c --> <?x <3 a < b"),
            "\\<p>x\\</p> \\</a> \\<!-- c --> \\<?x <3 a < b\n"
        );
        assert_eq!(
            esc("&amp; &#35; &#x23; &lt; & &x a&b"),
            "\\&amp; \\&#35; \\&#x23; \\&lt; & &x a&b\n"
        );
    }

    #[test]
    fn at_where_a_mention_would_match_and_after_a_word() {
        assert_eq!(esc("@maya"), "\\@maya\n");
        assert_eq!(esc("hi @maya. (@jo) @"), "hi \\@maya. (\\@jo) @\n");
        assert_eq!(esc("@@x a@b"), "@\\@x a\\@b\n");
        assert_eq!(
            esc("see https://wrapt.example/@maya"),
            "see https\\://wrapt.example/\\@maya\n"
        );
    }

    #[test]
    fn bang_before_bracket() {
        assert_eq!(esc("![x]"), "\\!\\[x\\]\n");
        assert_eq!(line(vec![t("a!"), chip("T-1", None)]), "a\\![[T-1]]");
    }

    #[test]
    fn line_start_markers() {
        for (input, want) in [
            ("# x", "\\# x\n"),
            ("## x", "\\## x\n"),
            ("> x", "\\> x\n"),
            ("- x", "\\- x\n"),
            ("+ x", "\\+ x\n"),
            ("-", "\\-\n"),
            ("1. x", "1\\. x\n"),
            ("12) x", "12\\) x\n"),
            ("1.", "1\\.\n"),
            ("---", "\\---\n"),
            ("===", "\\=\\=\\=\n"),
            ("***", "\\*\\*\\*\n"),
            ("___", "\\_\\_\\_\n"),
            ("```x", "\\`\\`\\`x\n"),
            ("~~~", "\\~\\~\\~\n"),
            ("| x |", "\\| x |\n"),
            ("-:", "\\-:\n"),
            (":---", "\\:---\n"),
            ("--- | ---", "\\--- | ---\n"),
            ("a - b 1. c # d > e", "a - b 1. c # d > e\n"),
            ("1.5 and 2024", "1.5 and 2024\n"),
        ] {
            assert_eq!(esc(input), want, "{input:?}");
        }
    }

    #[test]
    fn line_start_markers_after_a_hard_break() {
        let d = doc(vec![p(vec![
            t("a"),
            hard_break(),
            t("# b"),
            hard_break(),
            t("- c"),
        ])]);
        assert_eq!(md(&d), "a\\\n\\# b\\\n\\- c\n");
    }

    #[test]
    fn syntax_like_text_stays_text() {
        assert_eq!(esc("[[T-205]]"), "\\[\\[T-205\\]\\]\n");
        assert_eq!(esc("<u>x</u>"), "\\<u>x\\</u>\n");
        assert_eq!(esc("[x](y)"), "\\[x\\](y)\n");
        assert_eq!(esc("<!-- id:abc -->"), "\\<!-- id:abc -->\n");
    }
}

mod determinism {
    use super::*;

    #[test]
    fn the_same_document_twice_gives_the_same_text() {
        let d = doc(vec![
            p(vec![text("a", &m(&["bold"]))]),
            node("bulletList", vec![li(vec![p(vec![t("b")])])]),
        ]);
        assert_eq!(md(&d), md(&d));
        assert_eq!(
            serialize(&d, &SerializeOptions::default()),
            serialize(&d, &SerializeOptions::default())
        );
    }

    #[test]
    fn documents_that_differ_only_in_block_ids_give_identical_output() {
        let plain = doc(vec![
            node("heading", vec![t("a")]),
            node("bulletList", vec![li(vec![p(vec![t("b")])])]),
            node(
                "table",
                vec![node("tableRow", vec![header(None, vec![t("c")])])],
            ),
        ]);
        let with_ids = doc(vec![
            node_a("heading", vec![t("a")], &[("id", json!("h1"))]),
            node_a(
                "bulletList",
                vec![node_a(
                    "listItem",
                    vec![p(vec![t("b")])],
                    &[("id", json!("i1"))],
                )],
                &[("id", json!("l1"))],
            ),
            node_a(
                "table",
                vec![node("tableRow", vec![header(None, vec![t("c")])])],
                &[("id", json!("t1"))],
            ),
        ]);
        assert_eq!(md(&with_ids), md(&plain));
    }

    #[test]
    fn serialize_of_a_document_equals_serialize_of_its_canonical_form() {
        let messy = doc(vec![
            p(vec![]),
            p(vec![text("  a ", &m(&["bold"]))]),
            p(vec![]),
        ]);
        assert_eq!(md(&messy), "**a**\n");
    }
}

mod block_ids {
    use super::*;

    fn with_ids() -> Node {
        doc(vec![
            node_a("heading", vec![t("Title")], &[("id", json!("h1"))]),
            node_a("paragraph", vec![t("text")], &[("id", json!("p1"))]),
            p(vec![t("no id")]),
            node_a(
                "blockquote",
                vec![node_a(
                    "paragraph",
                    vec![t("quoted")],
                    &[("id", json!("q1"))],
                )],
                &[("id", json!("bq"))],
            ),
            node_a(
                "bulletList",
                vec![node(
                    "listItem",
                    vec![node_a("paragraph", vec![t("item")], &[("id", json!("i1"))])],
                )],
                &[("id", json!("l1"))],
            ),
        ])
    }

    #[test]
    fn a_marker_line_precedes_each_block_with_an_id_at_its_indentation() {
        let out = serialize(&with_ids(), &SerializeOptions { block_ids: true });
        assert_eq!(
            out.markdown,
            "<!-- id:h1 -->\n# Title\n\n<!-- id:p1 -->\ntext\n\nno id\n\n<!-- id:bq -->\n> <!-- id:q1 -->\n> quoted\n\n\
             <!-- id:l1 -->\n- <!-- id:i1 -->\n  item\n"
        );
    }

    #[test]
    fn markers_are_off_by_default_and_ranges_exclude_them() {
        let plain = serialize(&with_ids(), &SerializeOptions::default());
        assert!(!plain.markdown.contains("<!--"));
        let marked = serialize(&with_ids(), &SerializeOptions { block_ids: true });
        let h = marked
            .blocks
            .iter()
            .find(|b| b.id.as_deref() == Some("h1"))
            .unwrap();
        assert_eq!(&marked.markdown[h.range.clone()], "# Title");
        let q = marked
            .blocks
            .iter()
            .find(|b| b.id.as_deref() == Some("q1"))
            .unwrap();
        assert_eq!(&marked.markdown[q.range.clone()], "quoted");
    }
}

mod placeholders {
    use super::*;

    #[test]
    fn unknown_block_nodes_become_block_placeholders() {
        let d = doc(vec![
            p(vec![t("a")]),
            node_a(
                "liveView",
                vec![],
                &[("id", json!("v1")), ("kind", json!("tasks"))],
            ),
            node("futureBlock", vec![]),
        ]);
        assert_eq!(
            md(&d),
            "a\n\n<!-- harness:block id=v1 type=liveView -->\n\n<!-- harness:block type=futureBlock -->\n"
        );
    }

    #[test]
    fn unknown_inline_nodes_become_inline_placeholders() {
        assert_eq!(
            line(vec![t("a "), Node::new("emoji").attr("name", "x"), t(" b")]),
            "a <!-- harness:inline type=emoji --> b"
        );
    }

    #[test]
    fn unsafe_characters_in_placeholder_fields_cannot_end_the_comment() {
        let d = doc(vec![node_a("odd-->type", vec![], &[("id", json!("a b>"))])]);
        let out = md(&d);
        assert!(
            out.starts_with("<!-- harness:block id=a_b_ type=odd--_type -->"),
            "{out}"
        );
    }
}
