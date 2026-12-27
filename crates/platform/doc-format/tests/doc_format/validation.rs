use serde_json::json;
use wrapt_doc_format::validate;

use crate::build::*;

fn rejected(d: &wrapt_doc_format::Node, mention: &str) {
    let err = validate(d).expect_err("should be rejected").to_string();
    assert!(err.contains(mention), "{err:?} should mention {mention:?}");
}

const UUID: &str = "0190f0c2-1c2e-7a3b-8d4e-5f6a7b8c9d0e";

#[test]
fn accepts_every_kind() {
    let d = doc(vec![
        node_a(
            "heading",
            vec![text("T", &[])],
            &[("level", json!(2)), ("id", json!("abc123def4"))],
        ),
        p(vec![text(
            "bold",
            &[Mark::new("bold"), link("https://wrapt.example")],
        )]),
        p(vec![chip("T-205", None), text(" ", &[]), mention("maya")]),
        node("bulletList", vec![node("listItem", vec![p(vec![])])]),
        node(
            "table",
            vec![node("tableRow", vec![node("tableHeader", vec![p(vec![])])])],
        ),
        node(
            "details",
            vec![
                node("detailsSummary", vec![text("More", &[])]),
                node("detailsContent", vec![p(vec![])]),
            ],
        ),
        node_a("callout", vec![p(vec![])], &[("variant", json!("warning"))]),
        node_a("entityCard", vec![], &[("ref", json!("T-205"))]),
        node_a("childPage", vec![], &[("note_id", json!("N-12"))]),
        node_a(
            "harnessImage",
            vec![],
            &[("file_id", json!(UUID)), ("alt", json!("a"))],
        ),
        node_a(
            "harnessFile",
            vec![],
            &[
                ("file_id", json!(UUID)),
                ("name", json!("a.pdf")),
                ("size", json!(12)),
            ],
        ),
        node("horizontalRule", vec![]),
    ]);
    validate(&d).unwrap();
    validate(&doc(vec![p(vec![])])).unwrap();
}

use wrapt_doc_format::Mark;

#[test]
fn rejects_unknown_node_mark_and_attributes_naming_them() {
    rejected(&doc(vec![node("bogusNode", vec![])]), "bogusNode");
    rejected(
        &doc(vec![p(vec![text("x", &[Mark::new("sparkle")])])]),
        "sparkle",
    );
    rejected(
        &doc(vec![node_a("paragraph", vec![], &[("shiny", json!(true))])]),
        "shiny",
    );
    let mut mark = link("https://wrapt.example");
    mark.attrs.insert("title".into(), json!("t"));
    rejected(&doc(vec![p(vec![text("x", &[mark])])]), "title");
}

#[test]
fn rejects_nodes_in_the_wrong_place() {
    rejected(&doc(vec![node("listItem", vec![p(vec![])])]), "listItem");
    rejected(&doc(vec![node("bulletList", vec![p(vec![])])]), "paragraph");
    rejected(
        &doc(vec![node(
            "table",
            vec![node(
                "tableRow",
                vec![node("tableCell", vec![node("heading", vec![])])],
            )],
        )]),
        "heading",
    );
    rejected(&doc(vec![node("bulletList", vec![])]), "bulletList");
    // marks inside a code block
    rejected(
        &doc(vec![node(
            "codeBlock",
            vec![text("x", &[Mark::new("bold")])],
        )]),
        "codeBlock",
    );
}

#[test]
fn rejects_a_non_uuid_file_id() {
    rejected(
        &doc(vec![node_a(
            "harnessImage",
            vec![],
            &[("file_id", json!("not-a-uuid"))],
        )]),
        "file_id",
    );
    rejected(
        &doc(vec![node_a(
            "harnessFile",
            vec![],
            &[("file_id", json!("../../etc/passwd")), ("name", json!("x"))],
        )]),
        "file_id",
    );
}

#[test]
fn rejects_missing_and_mistyped_attributes() {
    rejected(&doc(vec![node("entityCard", vec![])]), "ref");
    rejected(
        &doc(vec![node_a("heading", vec![], &[("level", json!("two"))])]),
        "level",
    );
    rejected(
        &doc(vec![node_a(
            "callout",
            vec![p(vec![])],
            &[("variant", json!("sparkly"))],
        )]),
        "variant",
    );
}

#[test]
fn the_root_must_be_a_doc() {
    rejected(&p(vec![]), "doc");
}
