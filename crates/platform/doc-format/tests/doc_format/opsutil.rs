//! Helpers of the operation-engine tests: Yjs documents from Markdown, applying updates, and a
//! second "person" document that exchanges updates with the first.
#![allow(dead_code)]

use wrapt_doc_format::yjs::{FIELD, fork, new_doc, read_doc, write};
use wrapt_doc_format::{
    Base, Node, Op, OpProblem, OpProblemCode, OpsContext, OpsOutcome, SerializeOptions, apply_ops,
    canonicalize, ensure_ids, parse, project, serialize,
};
use yrs::updates::decoder::Decode;
use yrs::{Doc, ReadTxn, Transact, Update};

pub const AGENT: u64 = 7001;

/// A document holding `node` (ids are filled in).
pub fn doc_of_node(node: &Node, client: u64) -> Doc {
    let mut node = canonicalize(node);
    ensure_ids(&mut node);
    let ydoc = new_doc(Some(client));
    let fragment = ydoc.get_or_insert_xml_fragment(FIELD);
    {
        let mut txn = ydoc.transact_mut();
        write(&mut txn, &fragment, &node);
    }
    ydoc
}

/// A document holding `node` exactly (unknown marks stay; only ids are filled in).
pub fn doc_of_raw(node: &Node, client: u64) -> Doc {
    let mut node = node.clone();
    ensure_ids(&mut node);
    let ydoc = new_doc(Some(client));
    let fragment = ydoc.get_or_insert_xml_fragment(FIELD);
    {
        let mut txn = ydoc.transact_mut();
        write(&mut txn, &fragment, &node);
    }
    ydoc
}

/// A document holding the Markdown (ids are filled in).
pub fn doc_of(markdown: &str) -> Doc {
    doc_of_node(&parse(markdown), 1)
}

pub fn md_of(doc: &Doc) -> String {
    serialize(&read_doc(doc), &SerializeOptions::default()).markdown
}

pub fn ids_md(doc: &Doc) -> String {
    serialize(&read_doc(doc), &SerializeOptions { block_ids: true }).markdown
}

pub fn apply_update(doc: &Doc, update: &[u8]) {
    let u = Update::decode_v1(update).expect("update decodes");
    doc.transact_mut().apply_update(u).expect("update applies");
}

/// Exchanges all state between two documents.
pub fn sync(a: &Doc, b: &Doc) {
    let ua = a
        .transact()
        .encode_state_as_update_v1(&b.transact().state_vector());
    let ub = b
        .transact()
        .encode_state_as_update_v1(&a.transact().state_vector());
    apply_update(b, &ua);
    apply_update(a, &ub);
}

pub fn person(doc: &Doc, client: u64) -> Doc {
    fork(doc, Some(client)).expect("fork")
}

pub fn ctx() -> OpsContext {
    OpsContext {
        client_id: AGENT,
        base: None,
        people_active: false,
    }
}

pub fn ctx_with_base(doc: &Doc) -> OpsContext {
    OpsContext {
        base: Some(base_of(doc)),
        ..ctx()
    }
}

pub fn base_of(doc: &Doc) -> Base {
    let node = read_doc(doc);
    let p = project(&node);
    Base {
        markdown: p.markdown,
        block_index: p.block_index,
    }
}

pub fn run(doc: &Doc, ops: &[Op]) -> Result<OpsOutcome, Vec<OpProblem>> {
    apply_ops(doc, ops, &ctx())
}

/// Applies the ops and the resulting update to `doc`; panics on a problem.
pub fn run_ok(doc: &Doc, ops: &[Op]) -> OpsOutcome {
    let out = run(doc, ops).unwrap_or_else(|p| panic!("operations failed: {p:?}"));
    if !out.update.is_empty() {
        apply_update(doc, &out.update);
    }
    out
}

pub fn problem(doc: &Doc, ops: &[Op]) -> OpProblem {
    match run(doc, ops) {
        Ok(o) => panic!("expected a problem, got {o:?}"),
        Err(mut p) => {
            assert_eq!(p.len(), 1, "{p:?}");
            p.remove(0)
        }
    }
}

pub fn assert_code(p: &OpProblem, code: OpProblemCode) {
    assert_eq!(p.code, code, "{p:?}");
}

pub fn str_replace(old: &str, new: &str) -> Op {
    Op::StrReplace {
        old: old.to_owned(),
        new: new.to_owned(),
    }
}

pub fn insert(after: &str, markdown: &str) -> Op {
    Op::Insert {
        after: after.to_owned(),
        markdown: markdown.to_owned(),
    }
}

pub fn replace_section(heading: &str, markdown: &str) -> Op {
    Op::ReplaceSection {
        heading: heading.to_owned(),
        markdown: markdown.to_owned(),
    }
}

pub fn append(markdown: &str) -> Op {
    Op::Append {
        markdown: markdown.to_owned(),
    }
}

pub fn replace_all(markdown: &str) -> Op {
    Op::ReplaceAll {
        markdown: markdown.to_owned(),
        base_version: 1,
    }
}

/// The top-level blocks of the document, as (yid, id, type).
pub fn tops(doc: &Doc) -> Vec<(wrapt_doc_format::YId, Option<String>, String)> {
    read_doc(doc)
        .content
        .iter()
        .map(|n| {
            (
                n.yid.expect("yid"),
                n.id().map(str::to_owned),
                n.r#type.clone(),
            )
        })
        .collect()
}

/// The public id of the first block (any depth) of this type whose JSON mentions `needle`.
pub fn id_of(doc: &Doc, node_type: &str, needle: &str) -> String {
    fn walk(n: &Node, ty: &str, needle: &str) -> Option<String> {
        if n.r#type == ty && n.to_json().unwrap().contains(needle) {
            // prefer the deepest match
            if let Some(d) = n.content.iter().find_map(|c| walk(c, ty, needle)) {
                return Some(d);
            }
            return n.id().map(str::to_owned);
        }
        n.content.iter().find_map(|c| walk(c, ty, needle))
    }
    walk(&read_doc(doc), node_type, needle).expect("block with an id")
}

pub fn json_of(doc: &Doc) -> String {
    canonicalize(&read_doc(doc)).to_json().unwrap()
}

/// (items inserted, items deleted) in an update, counted in Yjs clock units (a character is one).
pub fn update_stats(bytes: &[u8]) -> (u32, u32) {
    fn total(set: &yrs::IdSet) -> u32 {
        set.iter()
            .map(|(_, ranges)| ranges.iter().map(|r| r.end - r.start).sum::<u32>())
            .sum()
    }
    let update = Update::decode_v1(bytes).expect("update decodes");
    (total(&update.insertions(true)), total(update.delete_set()))
}

/// Types `s` into the first text child of the top-level block `top` (or of its first descendant
/// with text) at UTF-16 offset `at`, as a person would.
pub fn type_in(doc: &Doc, top: u32, at: u32, s: &str) {
    use yrs::types::xml::XmlOut;
    use yrs::{Text, XmlFragment};
    let fragment = doc.get_or_insert_xml_fragment(FIELD);
    let mut txn = doc.transact_mut();
    let Some(XmlOut::Element(el)) = fragment.get(&txn, top) else {
        panic!("no block {top}")
    };
    let mut cur = el;
    loop {
        match cur.get(&txn, 0) {
            Some(XmlOut::Text(t)) => {
                t.insert(&mut txn, at, s);
                return;
            }
            Some(XmlOut::Element(e)) => cur = e,
            _ => panic!("no text under block {top}"),
        }
    }
}
