use wrapt_doc_format::schema::{self, Default as D};

#[test]
fn marks_are_in_rank_order() {
    let names: Vec<_> = schema::MARKS.iter().map(|m| m.name).collect();
    assert_eq!(
        names,
        [
            "link",
            "bold",
            "italic",
            "underline",
            "strike",
            "highlight",
            "code"
        ]
    );
    assert_eq!(schema::mark_rank("link"), 0);
    assert_eq!(schema::mark_rank("code"), 6);
    assert_eq!(schema::mark_rank("sparkle"), 7);
}

#[test]
fn nodes_groups_and_content_follow_the_registry() {
    let expect: &[(&str, &str, &str, bool, bool)] = &[
        ("doc", "", "block+", false, false),
        ("text", "inline", "", true, true),
        ("paragraph", "block", "inline*", false, false),
        ("heading", "block", "inline*", false, false),
        ("blockquote", "block", "block+", false, false),
        ("bulletList", "block list", "listItem+", false, false),
        ("orderedList", "block list", "listItem+", false, false),
        ("listItem", "", "paragraph block*", false, false),
        ("taskList", "block list", "taskItem+", false, false),
        ("taskItem", "", "paragraph block*", false, false),
        ("codeBlock", "block", "text*", false, false),
        ("horizontalRule", "block", "", false, true),
        ("hardBreak", "inline", "", true, true),
        ("table", "block", "tableRow+", false, false),
        ("tableRow", "", "(tableCell | tableHeader)*", false, false),
        ("tableHeader", "", "paragraph", false, false),
        ("tableCell", "", "paragraph", false, false),
        (
            "details",
            "block",
            "detailsSummary detailsContent",
            false,
            false,
        ),
        ("detailsSummary", "", "text*", false, false),
        ("detailsContent", "", "block+", false, false),
        ("callout", "block", "block+", false, false),
        ("entityRef", "inline", "", true, true),
        ("mention", "inline", "", true, true),
        ("entityCard", "block", "", false, true),
        ("childPage", "block", "", false, true),
        ("harnessImage", "block", "", false, true),
        ("harnessFile", "block", "", false, true),
    ];
    let got: Vec<_> = schema::NODES
        .iter()
        .map(|n| (n.name, n.group, n.content, n.inline, n.atom))
        .collect();
    assert_eq!(got, expect);
}

#[test]
fn attributes_and_defaults() {
    let heading = schema::node_spec("heading").unwrap();
    let level = heading.attrs.iter().find(|a| a.name == "level").unwrap();
    assert_eq!(level.default, D::Num(1));
    let callout = schema::node_spec("callout").unwrap();
    let variant = callout.attrs.iter().find(|a| a.name == "variant").unwrap();
    assert_eq!(variant.default, D::Str("info"));
    assert_eq!(variant.values.unwrap().len(), 4);
    let file = schema::node_spec("harnessFile").unwrap();
    let name: Vec<_> = file.attrs.iter().map(|a| (a.name, a.default)).collect();
    assert_eq!(
        name,
        [
            ("id", D::Null),
            ("file_id", D::Required),
            ("name", D::Required),
            ("size", D::Null)
        ]
    );
    let cell = schema::node_spec("tableCell").unwrap();
    let names: Vec<_> = cell.attrs.iter().map(|a| a.name).collect();
    assert_eq!(names, ["colspan", "rowspan", "colwidth", "align"]);
    assert!(!schema::node_spec("codeBlock").unwrap().allows_marks);
    assert!(schema::node_spec("paragraph").unwrap().has_id());
    assert!(!schema::node_spec("tableRow").unwrap().has_id());
    assert!(schema::node_spec("bulletList").unwrap().in_group("list"));
}

#[test]
fn content_expressions_parse() {
    let items = schema::parse_content("paragraph block*");
    assert_eq!(items.len(), 2);
    assert_eq!((items[0].min, items[0].max), (1, 1));
    assert_eq!((items[1].min, items[1].max), (0, usize::MAX));
    let alt = schema::parse_content("(tableCell | tableHeader)*");
    assert_eq!(alt[0].alternatives, ["tableCell", "tableHeader"]);
}
