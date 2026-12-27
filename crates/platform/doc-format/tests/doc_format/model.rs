use wrapt_doc_format::{Node, YId};

use crate::build::js;

#[test]
fn round_trips_known_unknown_and_marked_content() {
    let json = r#"{"type":"doc","content":[{"type":"paragraph","attrs":{"id":"abc"},"content":[{"type":"text","text":"hi","marks":[{"type":"link","attrs":{"href":"/x"}},{"type":"sparkle","attrs":{"hue":3}}]}]},{"type":"futureBlock","attrs":{"shiny":true,"n":[1,2]},"content":[{"type":"paragraph"}]}]}"#;
    let node = js(json);
    let back = node.to_json().unwrap();
    let a: serde_json::Value = serde_json::from_str(json).unwrap();
    let b: serde_json::Value = serde_json::from_str(&back).unwrap();
    assert_eq!(a, b);
    assert_eq!(node.content[1].r#type, "futureBlock");
    assert_eq!(node.content[0].content[0].marks[1].r#type, "sparkle");
}

#[test]
fn empty_fields_are_not_serialized() {
    let node = Node::new("paragraph");
    assert_eq!(node.to_json().unwrap(), r#"{"type":"paragraph"}"#);
    let parsed = js(r#"{"type":"paragraph","attrs":{},"content":[],"marks":[]}"#);
    assert_eq!(parsed.to_json().unwrap(), r#"{"type":"paragraph"}"#);
}

#[test]
fn the_yjs_identity_is_never_serialized() {
    let mut node = Node::text("x");
    node.yid = Some(YId {
        client: 7,
        clock: 3,
    });
    assert_eq!(node.to_json().unwrap(), r#"{"type":"text","text":"x"}"#);
    assert!(node.json_eq(&Node::text("x")));
    assert_ne!(node, Node::text("x"));
}
