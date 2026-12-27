//! `parse` (WK2a B1): the port of WK0's `parse.test.ts` (dialect constructs, non-matches, literal
//! fallbacks, raw HTML literal, the mention grammar), the placeholders and the canonical domain.

use serde_json::{Value, json};
use wrapt_doc_format::{Node, canonicalize, parse, resolve_placeholders, validate};

fn t(s: &str) -> Value {
    json!({"type": "text", "text": s})
}

fn tm(s: &str, marks: &[Value]) -> Value {
    json!({"type": "text", "text": s, "marks": marks})
}

fn mk(name: &str) -> Value {
    json!({"type": name})
}

fn lk(href: &str) -> Value {
    json!({"type": "link", "attrs": {"href": href}})
}

fn p(content: Vec<Value>) -> Value {
    if content.is_empty() {
        json!({"type": "paragraph"})
    } else {
        json!({"type": "paragraph", "content": Value::Array(content)})
    }
}

fn doc(content: Vec<Value>) -> Value {
    json!({"type": "doc", "content": Value::Array(content)})
}

fn nd(kind: &str, content: Vec<Value>, attrs: Value) -> Value {
    let mut v = json!({"type": kind});
    if !content.is_empty() {
        v["content"] = Value::Array(content);
    }
    if attrs.as_object().is_some_and(|a| !a.is_empty()) {
        v["attrs"] = attrs;
    }
    v
}

fn chip(r: &str, label: Option<&str>) -> Value {
    match label {
        Some(l) => json!({"type": "entityRef", "attrs": {"ref": r, "label": l}}),
        None => json!({"type": "entityRef", "attrs": {"ref": r}}),
    }
}

fn mention(h: &str) -> Value {
    json!({"type": "mention", "attrs": {"handle": h}})
}

fn br() -> Value {
    mk("hardBreak")
}

fn node(v: Value) -> Node {
    serde_json::from_value(v).unwrap()
}

fn check(md: &str, expected: Value) {
    let got = parse(md);
    let want = node(expected);
    assert!(
        got.json_eq(&want),
        "parse({md:?})\n--- got\n{}\n--- want\n{}",
        got.to_json().unwrap(),
        want.to_json().unwrap()
    );
    assert!(
        canonicalize(&got).json_eq(&got),
        "parse({md:?}) is not canonical"
    );
    assert!(validate(&got).is_ok(), "parse({md:?}) is not valid");
}

fn has_mention(md: &str) -> bool {
    parse(md).to_json().unwrap().contains("\"mention\"")
}

#[test]
fn empty_and_blank_documents() {
    check("", doc(vec![p(vec![])]));
    check("\n\n  \n", doc(vec![p(vec![])]));
    check(
        "a\n\n\n\nb\n\n\n",
        doc(vec![p(vec![t("a")]), p(vec![t("b")])]),
    );
}

#[test]
fn soft_and_hard_breaks() {
    check("a\n   b", doc(vec![p(vec![t("a b")])]));
    check(
        "a  \nb\\\nc",
        doc(vec![p(vec![t("a"), br(), t("b"), br(), t("c")])]),
    );
}

#[test]
fn headings() {
    check(
        "# a #\n\n## b\n\n### c\n\n#### d\n\n###### e\n\nf\n===\n\ng\n---",
        doc(vec![
            nd("heading", vec![t("a")], json!({})),
            nd("heading", vec![t("b")], json!({"level": 2})),
            nd("heading", vec![t("c")], json!({"level": 3})),
            nd("heading", vec![t("d")], json!({"level": 3})),
            nd("heading", vec![t("e")], json!({"level": 3})),
            nd("heading", vec![t("f")], json!({})),
            nd("heading", vec![t("g")], json!({"level": 2})),
        ]),
    );
}

#[test]
fn thematic_breaks() {
    check(
        "***\n\n___\n\n* * *\n\n---",
        doc(vec![
            mk("horizontalRule"),
            mk("horizontalRule"),
            mk("horizontalRule"),
            mk("horizontalRule"),
        ]),
    );
}

#[test]
fn lists() {
    let li = |s: &str| nd("listItem", vec![p(vec![t(s)])], json!({}));
    check(
        "* a\n- b\n+ c",
        doc(vec![nd(
            "bulletList",
            vec![li("a"), li("b"), li("c")],
            json!({}),
        )]),
    );
    check(
        "3) a\n9) b",
        doc(vec![nd(
            "orderedList",
            vec![li("a"), li("b")],
            json!({"start": 3}),
        )]),
    );
}

#[test]
fn task_lists() {
    check(
        "- [ ] a\n- [x] b\n- [ ]\n- c",
        doc(vec![
            nd(
                "taskList",
                vec![
                    nd("taskItem", vec![p(vec![t("a")])], json!({})),
                    nd("taskItem", vec![p(vec![t("b")])], json!({"checked": true})),
                    nd("taskItem", vec![p(vec![])], json!({})),
                ],
                json!({}),
            ),
            nd(
                "bulletList",
                vec![nd("listItem", vec![p(vec![t("c")])], json!({}))],
                json!({}),
            ),
        ]),
    );
}

#[test]
fn nested_and_loose_lists() {
    check(
        "- a\n  - b\n\n  c\n-\n  ```\n  x\n  ```",
        doc(vec![nd(
            "bulletList",
            vec![
                nd(
                    "listItem",
                    vec![
                        p(vec![t("a")]),
                        nd(
                            "bulletList",
                            vec![nd("listItem", vec![p(vec![t("b")])], json!({}))],
                            json!({}),
                        ),
                        p(vec![t("c")]),
                    ],
                    json!({}),
                ),
                nd(
                    "listItem",
                    vec![p(vec![]), nd("codeBlock", vec![t("x")], json!({}))],
                    json!({}),
                ),
            ],
            json!({}),
        )]),
    );
}

#[test]
fn code_blocks() {
    check(
        "```js\n\n  a\t\n\n```",
        doc(vec![nd(
            "codeBlock",
            vec![t("\n  a\t\n")],
            json!({"language": "js"}),
        )]),
    );
    check(
        "~~~\nx\n~~~",
        doc(vec![nd("codeBlock", vec![t("x")], json!({}))]),
    );
    check(
        "    indented\n    code",
        doc(vec![nd("codeBlock", vec![t("indented\ncode")], json!({}))]),
    );
    check("```\n```", doc(vec![nd("codeBlock", vec![], json!({}))]));
    check(
        "````\n```\nx\n```\n````",
        doc(vec![nd("codeBlock", vec![t("```\nx\n```")], json!({}))]),
    );
}

#[test]
fn blockquotes_nest() {
    check(
        "> a\n>\n> > b",
        doc(vec![nd(
            "blockquote",
            vec![
                p(vec![t("a")]),
                nd("blockquote", vec![p(vec![t("b")])], json!({})),
            ],
            json!({}),
        )]),
    );
}

#[test]
fn emphasis_marks() {
    check(
        "_a_ __b__ ~c~ ~~d~~ *e* **f**",
        doc(vec![p(vec![
            tm("a", &[mk("italic")]),
            t(" "),
            tm("b", &[mk("bold")]),
            t(" "),
            tm("c", &[mk("strike")]),
            t(" "),
            tm("d", &[mk("strike")]),
            t(" "),
            tm("e", &[mk("italic")]),
            t(" "),
            tm("f", &[mk("bold")]),
        ])]),
    );
    check(
        "*[**a**](https://wrapt.example)*",
        doc(vec![p(vec![tm(
            "a",
            &[lk("https://wrapt.example"), mk("bold"), mk("italic")],
        )])]),
    );
}

#[test]
fn code_spans() {
    check(
        "`a` `` ` `` ` a ` `  `",
        doc(vec![p(vec![
            tm("a", &[mk("code")]),
            t(" "),
            tm("`", &[mk("code")]),
            t(" "),
            tm("a", &[mk("code")]),
            t(" "),
            tm("  ", &[mk("code")]),
        ])]),
    );
    check(
        "**`x`**",
        doc(vec![p(vec![tm("x", &[mk("bold"), mk("code")])])]),
    );
    check(
        "[`api`](https://wrapt.example/api)",
        doc(vec![p(vec![tm(
            "api",
            &[lk("https://wrapt.example/api"), mk("code")],
        )])]),
    );
}

#[test]
fn entities_are_not_decoded() {
    check("a &amp; b &lt;", doc(vec![p(vec![t("a &amp; b &lt;")])]));
    check("\\&amp;", doc(vec![p(vec![t("&amp;")])]));
}

#[test]
fn highlight() {
    check(
        "a ==b *c*== d",
        doc(vec![p(vec![
            t("a "),
            tm("b ", &[mk("highlight")]),
            tm("c", &[mk("italic"), mk("highlight")]),
            t(" d"),
        ])]),
    );
    check(
        "a == b == c ===x=== ==",
        doc(vec![p(vec![t("a == b == c ===x=== ==")])]),
    );
}

#[test]
fn underline() {
    check(
        "a <u>b **c**</u> d",
        doc(vec![p(vec![
            t("a "),
            tm("b ", &[mk("underline")]),
            tm("c", &[mk("bold"), mk("underline")]),
            t(" d"),
        ])]),
    );
    check("<u>open", doc(vec![p(vec![t("<u>open")])]));
    check("<u></u>", doc(vec![p(vec![t("<u></u>")])]));
}

#[test]
fn links() {
    check(
        "[a](https://wrapt.example \"title\") [b][r]\n\n[r]: /notes/N-12",
        doc(vec![p(vec![
            tm("a", &[lk("https://wrapt.example")]),
            t(" "),
            tm("b", &[lk("/notes/N-12")]),
        ])]),
    );
    check(
        "https://wrapt.example/a, www.wrapt.example maya@wrapt.example",
        doc(vec![p(vec![
            tm("https://wrapt.example/a", &[lk("https://wrapt.example/a")]),
            t(", "),
            tm(
                "http://www.wrapt.example",
                &[lk("http://www.wrapt.example")],
            ),
            t(" "),
            tm("maya@wrapt.example", &[lk("mailto:maya@wrapt.example")]),
        ])]),
    );
    check(
        "<https://wrapt.example> <maya@wrapt.example>",
        doc(vec![p(vec![
            tm("https://wrapt.example", &[lk("https://wrapt.example")]),
            t(" "),
            tm("maya@wrapt.example", &[lk("mailto:maya@wrapt.example")]),
        ])]),
    );
    check(
        "[x](javascript:alert(1)) [y](data:text/html,x) [z](//evil.example)",
        doc(vec![p(vec![t("x y z")])]),
    );
    check(
        "[/notes/N-12](/notes/N-12)",
        doc(vec![p(vec![tm("/notes/N-12", &[lk("/notes/N-12")])])]),
    );
    check(
        "[a](<https://wrapt.example/a b>) [c](/x_(y))",
        doc(vec![p(vec![
            tm("a", &[lk("https://wrapt.example/a b")]),
            t(" "),
            tm("c", &[lk("/x_(y)")]),
        ])]),
    );
    check(
        "![alt](https://wrapt.example/x.png) ![](https://wrapt.example/y.png)",
        doc(vec![p(vec![
            tm("alt", &[lk("https://wrapt.example/x.png")]),
            t(" "),
            tm(
                "https://wrapt.example/y.png",
                &[lk("https://wrapt.example/y.png")],
            ),
        ])]),
    );
    check("![alt](javascript:x)", doc(vec![p(vec![t("alt")])]));
}

const FILE_ID: &str = "0190c5e0-aaaa-7bbb-8ccc-0123456789ab";

#[test]
fn wrapt_file_blocks() {
    check(
        &format!("![A \\*cat\\*](harness-file:{FILE_ID} \"The \\\"cat\\\"\")"),
        doc(vec![nd(
            "harnessImage",
            vec![],
            json!({"file_id": FILE_ID, "alt": "A *cat*", "caption": "The \"cat\""}),
        )]),
    );
    check(
        &format!("![](harness-file:{FILE_ID})"),
        doc(vec![nd(
            "harnessImage",
            vec![],
            json!({"file_id": FILE_ID}),
        )]),
    );
    check(
        &format!("[report.pdf](harness-file:{FILE_ID})"),
        doc(vec![nd(
            "harnessFile",
            vec![],
            json!({"file_id": FILE_ID, "name": "report.pdf"}),
        )]),
    );
}

#[test]
fn wrapt_file_inline() {
    let href = format!("harness-file:{FILE_ID}");
    check(
        &format!("see [report.pdf](harness-file:{FILE_ID}) now"),
        doc(vec![p(vec![
            t("see "),
            tm("report.pdf", &[lk(&href)]),
            t(" now"),
        ])]),
    );
    check(
        &format!("a ![cat](harness-file:{FILE_ID})"),
        doc(vec![p(vec![t("a "), tm("cat", &[lk(&href)])])]),
    );
    check(
        "[x](harness-file:abc)",
        doc(vec![p(vec![tm("x", &[lk("harness-file:abc")])])]),
    );
}

#[test]
fn chips() {
    check(
        "[[T-205]] [[t-205|the task]] [[M-41@01:40]] [[gh:org/x]]",
        doc(vec![p(vec![
            chip("T-205", None),
            t(" "),
            chip("T-205", Some("the task")),
            t(" "),
            chip("M-41@01:40", None),
            t(" [[gh:org/x]]"),
        ])]),
    );
    check(
        "[[T-205|east | west]]",
        doc(vec![p(vec![chip("T-205", Some("east | west"))])]),
    );
    check(
        "| a |\n| --- |\n| [[T-205\\|east \\| west]] |",
        doc(vec![nd(
            "table",
            vec![
                nd(
                    "tableRow",
                    vec![nd("tableHeader", vec![p(vec![t("a")])], json!({}))],
                    json!({}),
                ),
                nd(
                    "tableRow",
                    vec![nd(
                        "tableCell",
                        vec![p(vec![chip("T-205", Some("east | west"))])],
                        json!({}),
                    )],
                    json!({}),
                ),
            ],
            json!({}),
        )]),
    );
    for bad in ["[[]]", "[[T-0]]", "[[nope]]", "[[T-205|]]", "[[T-205"] {
        check(bad, doc(vec![p(vec![t(bad)])]));
    }
    check("[[T-205|a\nb]]", doc(vec![p(vec![t("[[T-205|a b]]")])]));
    check(
        "[[T-205|a]]b]]",
        doc(vec![p(vec![chip("T-205", Some("a")), t("b]]")])]),
    );
    check(
        "**a [[T-1|x*y]] b**",
        doc(vec![p(vec![
            tm("a ", &[mk("bold")]),
            json!({"type": "entityRef", "attrs": {"ref": "T-1", "label": "x*y"}, "marks": [mk("bold")]}),
            tm(" b", &[mk("bold")]),
        ])]),
    );
    check("\\[[T-205]]", doc(vec![p(vec![t("[[T-205]]")])]));
}

#[test]
fn mentions() {
    check(
        "@maya hi (@jo) \"@a1\"",
        doc(vec![p(vec![
            mention("maya"),
            t(" hi ("),
            mention("jo"),
            t(") \""),
            mention("a1"),
            t("\""),
        ])]),
    );
    check(
        "thanks @maya.",
        doc(vec![p(vec![t("thanks "), mention("maya"), t(".")])]),
    );
    check(
        "@a.b_c-d, @jo!",
        doc(vec![p(vec![
            mention("a.b_c-d"),
            t(", "),
            mention("jo"),
            t("!"),
        ])]),
    );
    check(
        "thanks @maya-",
        doc(vec![p(vec![t("thanks "), mention("maya"), t("-")])]),
    );
    check(
        "maya@wrapt.example",
        doc(vec![p(vec![tm(
            "maya@wrapt.example",
            &[lk("mailto:maya@wrapt.example")],
        )])]),
    );
    for s in [
        "a@b",
        "@@maya",
        "@",
        "@-bad",
        "@.bad",
        "@_bad",
        "@maya@wrapt.example",
        "é@maya",
        "日本@maya",
    ] {
        assert!(!has_mention(s), "{s}");
    }
    check("\\@maya", doc(vec![p(vec![t("@maya")])]));
    check(
        "\\@maya @jo",
        doc(vec![p(vec![t("@maya "), mention("jo")])]),
    );
    for s in [
        "use `@maya` here",
        "see https://example.com/@maya now",
        "<https://example.com/@maya>",
        "[link](https://example.com/@maya)",
        "```\n@maya\n```",
    ] {
        assert!(!has_mention(s), "{s}");
    }
    check(
        "[@maya](https://wrapt.example) @jo",
        doc(vec![p(vec![
            json!({"type": "mention", "attrs": {"handle": "maya"}, "marks": [lk("https://wrapt.example")]}),
            t(" "),
            mention("jo"),
        ])]),
    );
    assert!(!has_mention(&format!("@{}", "a".repeat(40))));
    assert!(has_mention(&format!("@{}", "a".repeat(39))));
}

#[test]
fn details() {
    check(
        "<details>\n<summary>A &amp; B</summary>\n\nbody\n\n<details>\n<summary>in</summary>\n\nx\n\n</details>\n\n</details>\n\nafter",
        doc(vec![
            nd(
                "details",
                vec![
                    nd("detailsSummary", vec![t("A & B")], json!({})),
                    nd(
                        "detailsContent",
                        vec![
                            p(vec![t("body")]),
                            nd(
                                "details",
                                vec![
                                    nd("detailsSummary", vec![t("in")], json!({})),
                                    nd("detailsContent", vec![p(vec![t("x")])], json!({})),
                                ],
                                json!({}),
                            ),
                        ],
                        json!({}),
                    ),
                ],
                json!({}),
            ),
            p(vec![t("after")]),
        ]),
    );
    check(
        "<details open>\nbody\n</details>",
        doc(vec![nd(
            "details",
            vec![
                nd("detailsSummary", vec![], json!({})),
                nd("detailsContent", vec![p(vec![t("body")])], json!({})),
            ],
            json!({}),
        )]),
    );
    check("<details>\nx", doc(vec![p(vec![t("<details> x")])]));
    check(
        "<details>\n\n```\n</details>\n```\n\n</details>",
        doc(vec![nd(
            "details",
            vec![
                nd("detailsSummary", vec![], json!({})),
                nd(
                    "detailsContent",
                    vec![nd("codeBlock", vec![t("</details>")], json!({}))],
                    json!({}),
                ),
            ],
            json!({}),
        )]),
    );
    let parsed = parse("- <details>\n  <summary>s</summary>\n\n  b\n\n  </details>");
    assert!(parsed.to_json().unwrap().contains("\"details\""));
}

#[test]
fn alerts() {
    for (kind, variant) in [
        ("NOTE", "info"),
        ("TIP", "success"),
        ("WARNING", "warning"),
        ("CAUTION", "danger"),
    ] {
        let attrs = if variant == "info" {
            json!({})
        } else {
            json!({"variant": variant})
        };
        check(
            &format!("> [!{kind}]\n> body"),
            doc(vec![nd("callout", vec![p(vec![t("body")])], attrs)]),
        );
    }
    check(
        "> [!WARNING]\n>\n> - a\n>\n> b",
        doc(vec![nd(
            "callout",
            vec![
                nd(
                    "bulletList",
                    vec![nd("listItem", vec![p(vec![t("a")])], json!({}))],
                    json!({}),
                ),
                p(vec![t("b")]),
            ],
            json!({"variant": "warning"}),
        )]),
    );
    check(
        "> [!NOTE]",
        doc(vec![nd("callout", vec![p(vec![])], json!({}))]),
    );
    check(
        "> [!IMPORTANT]\n> x",
        doc(vec![nd(
            "blockquote",
            vec![p(vec![t("[!IMPORTANT] x")])],
            json!({}),
        )]),
    );
}

#[test]
fn reserved_fences() {
    check(
        "```harness-embed\nT-205\n```\n\n```harness-subpage\nN-12\n```",
        doc(vec![
            nd("entityCard", vec![], json!({"ref": "T-205"})),
            nd("childPage", vec![], json!({"note_id": "N-12"})),
        ]),
    );
    check(
        "```harness-embed\nm-41@01:40\n```",
        doc(vec![nd("entityCard", vec![], json!({"ref": "M-41@01:40"}))]),
    );
    check(
        "```harness-embed\nnot a ref\n```",
        doc(vec![nd(
            "codeBlock",
            vec![t("not a ref")],
            json!({"language": "harness-embed"}),
        )]),
    );
    check(
        "```harness-subpage\nT-12\n```",
        doc(vec![nd(
            "codeBlock",
            vec![t("T-12")],
            json!({"language": "harness-subpage"}),
        )]),
    );
    check(
        "```harness-view\nselect 1\n```",
        doc(vec![nd(
            "codeBlock",
            vec![t("select 1")],
            json!({"language": "harness-view"}),
        )]),
    );
}

#[test]
fn tables() {
    let cell = |kind: &str, content: Vec<Value>, align: &str| {
        nd(kind, vec![p(content)], json!({"align": align}))
    };
    check(
        "| a | **b** | c |\n|:--|:-:|--:|\n| x<br>y | `p\\|q` | |",
        doc(vec![nd(
            "table",
            vec![
                nd(
                    "tableRow",
                    vec![
                        cell("tableHeader", vec![t("a")], "left"),
                        cell("tableHeader", vec![tm("b", &[mk("bold")])], "center"),
                        cell("tableHeader", vec![t("c")], "right"),
                    ],
                    json!({}),
                ),
                nd(
                    "tableRow",
                    vec![
                        cell("tableCell", vec![t("x"), br(), t("y")], "left"),
                        cell("tableCell", vec![tm("p|q", &[mk("code")])], "center"),
                        cell("tableCell", vec![], "right"),
                    ],
                    json!({}),
                ),
            ],
            json!({}),
        )]),
    );
    check(
        "a<br>b<br/>c<br />d",
        doc(vec![p(vec![t("a<br>b<br/>c<br />d")])]),
    );
}

#[test]
fn raw_html_is_literal() {
    check("<p>hello</p>", doc(vec![p(vec![t("<p>hello</p>")])]));
    check("<div>a</div>", doc(vec![p(vec![t("<div>a</div>")])]));
    check(
        "x <em>y</em> <span style=\"color:red\">z</span>",
        doc(vec![p(vec![t(
            "x <em>y</em> <span style=\"color:red\">z</span>",
        )])]),
    );
    check(
        "a <!-- note --> b",
        doc(vec![p(vec![t("a <!-- note --> b")])]),
    );
    check(
        "<!-- note -->\n\nb",
        doc(vec![p(vec![t("<!-- note -->")]), p(vec![t("b")])]),
    );
    check(
        "<script>alert(1)</script>",
        doc(vec![p(vec![t("<script>alert(1)</script>")])]),
    );
    check(
        "a[^1]\n\n[^1]: note",
        doc(vec![p(vec![t("a[^1]")]), p(vec![t("[^1]: note")])]),
    );
    check("$x^2$", doc(vec![p(vec![t("$x^2$")])]));
    check(
        "Term\n: definition",
        doc(vec![p(vec![t("Term : definition")])]),
    );
}

#[test]
fn html_bearing_inputs() {
    let raw = include_str!("../fixtures/html-cases.json");
    let cases: Vec<Value> = serde_json::from_str(raw).unwrap();
    assert_eq!(cases.len(), 18);
    for case in cases {
        let input = case["input"].as_str().unwrap();
        check(input, case["expected"].clone());
    }
}

#[test]
fn id_markers_are_ignored() {
    check(
        "<!-- id:abc123 -->\nfirst\n\n<!-- id:def456 -->\n- item",
        doc(vec![
            p(vec![t("first")]),
            nd(
                "bulletList",
                vec![nd("listItem", vec![p(vec![t("item")])], json!({}))],
                json!({}),
            ),
        ]),
    );
    check("a <!-- id:abc --> b", doc(vec![p(vec![t("a  b")])]));
}

#[test]
fn placeholders_parse_to_placeholder_nodes() {
    let parsed = parse(
        "<!-- harness:block id=abc123 type=callout2 -->\n\na <!-- harness:inline type=mathInline --> b",
    );
    let want = node(doc(vec![
        nd(
            "harness:placeholder",
            vec![],
            json!({"id": "abc123", "type": "callout2"}),
        ),
        p(vec![
            t("a "),
            nd(
                "harness:inline_placeholder",
                vec![],
                json!({"type": "mathInline"}),
            ),
            t(" b"),
        ]),
    ]));
    assert!(parsed.json_eq(&want), "{}", parsed.to_json().unwrap());
}

#[test]
fn placeholders_in_the_new_spelling_parse_like_the_old_one() {
    // ADR-0113: stored documents keep the old spelling; the readers accept the new one too, so a later
    // data migration (RN3) is safe. The node types the parser makes stay the stored ones.
    let old = parse(
        "<!-- harness:block id=abc123 type=callout2 -->\n\na <!-- harness:inline type=mathInline --> b",
    );
    let new = parse(
        "<!-- workplace:block id=abc123 type=callout2 -->\n\na <!-- workplace:inline type=mathInline --> b",
    );
    assert!(new.json_eq(&old), "{}", new.to_json().unwrap());
}

#[test]
fn placeholder_nodes_of_either_spelling_are_resolved_and_recognised() {
    for ty in ["harness:placeholder", "workplace:placeholder"] {
        let original = node(doc(vec![nd("callout2", vec![], json!({"id": "abc123"}))]));
        let mut edited = node(doc(vec![nd(
            ty,
            vec![],
            json!({"id": "abc123", "type": "callout2"}),
        )]));
        let missing = resolve_placeholders(&mut edited, &original);
        assert!(missing.is_empty(), "{ty}: {missing:?}");
        assert!(edited.json_eq(&original), "{ty}");
    }
}

#[test]
fn resolve_placeholders_restores_the_original_by_id() {
    let original = node(doc(vec![
        p(vec![t("keep")]),
        json!({"type": "mathBlock", "attrs": {"id": "abc123", "tex": "x^2"}}),
    ]));
    let mut edited = node(doc(vec![
        p(vec![t("new")]),
        nd(
            "harness:placeholder",
            vec![],
            json!({"id": "abc123", "type": "mathBlock"}),
        ),
        nd(
            "harness:placeholder",
            vec![],
            json!({"id": "zzz", "type": "mathBlock"}),
        ),
    ]));
    let missing = resolve_placeholders(&mut edited, &original);
    assert_eq!(edited.content[1], original.content[1]);
    assert_eq!(edited.content[2].r#type, "harness:placeholder");
    assert_eq!(missing, vec!["zzz".to_owned()]);
}

#[test]
fn everything_parsed_is_canonical_and_valid() {
    for src in [
        "a\n\n\n",
        "- a\n\n  b\n- c",
        "| a | b |\n|---|\n| 1 |",
        "# t\n\n> [!TIP]\n> x\n\n```js\nlet a = 1;\n```",
        "<div>\n\ntext</div>",
        "*a **b** c*",
        "x  \n  y",
    ] {
        let parsed = parse(src);
        assert!(canonicalize(&parsed).json_eq(&parsed), "{src:?}");
        assert!(validate(&parsed).is_ok(), "{src:?}");
    }
}
