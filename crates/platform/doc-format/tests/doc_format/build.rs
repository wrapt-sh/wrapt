//! Builders for hand-written documents in tests (the Rust twin of WK0's `test-utils.ts`).
#![allow(dead_code)]

use serde_json::Value;
use wrapt_doc_format::{Mark, Node};

/// A text node; marks are given by name (`"bold"`) or as built marks.
pub fn text(value: &str, marks: &[Mark]) -> Node {
    Node::text(value).marked(marks.to_vec())
}

/// Marks by name.
pub fn m(names: &[&str]) -> Vec<Mark> {
    names.iter().map(|n| Mark::new(n)).collect()
}

pub fn link(href: &str) -> Mark {
    Mark::link(href)
}

pub fn p(content: Vec<Node>) -> Node {
    Node::with_content("paragraph", content)
}

pub fn doc(content: Vec<Node>) -> Node {
    Node::with_content("doc", content)
}

pub fn node(kind: &str, content: Vec<Node>) -> Node {
    Node::with_content(kind, content)
}

pub fn node_a(kind: &str, content: Vec<Node>, attrs: &[(&str, Value)]) -> Node {
    let mut n = Node::with_content(kind, content);
    for (k, v) in attrs {
        n.attrs.insert((*k).to_owned(), v.clone());
    }
    n
}

pub fn hard_break() -> Node {
    Node::new("hardBreak")
}

pub fn chip(reference: &str, label: Option<&str>) -> Node {
    let n = Node::new("entityRef").attr("ref", reference);
    match label {
        Some(l) => n.attr("label", l),
        None => n,
    }
}

pub fn mention(handle: &str) -> Node {
    Node::new("mention").attr("handle", handle)
}

pub fn js(json: &str) -> Node {
    Node::from_json(json).expect("test JSON parses")
}
