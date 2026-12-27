//! The Yjs mapping of `@tiptap/y-tiptap` 3.0.10 on the fragment `default` (WK0's collaboration
//! contract, ADR-0033 "As implemented (WK0)"; plan D5).
//!
//! The mapping, as y-tiptap writes it:
//! - one `XmlElement` per node, named by its type, with every non-null attribute as an element
//!   attribute (JSON types preserved: numbers stay numbers). y-tiptap writes the attributes of a
//!   ProseMirror node, defaults included, so [`write`] fills the schema defaults of known nodes
//!   (`heading.level: 1`) and [`read`] fills them again;
//! - a run of text nodes is ONE `XmlText` whose formatting attributes are `{markName: markAttrs}`
//!   (`bold` is `{}`, `link` is `{href}`); marks of one type that do not exclude themselves are
//!   stored as `name--hash` and read back without the suffix;
//! - inline atoms (`entityRef`, `mention`, `hardBreak`, unknown inline nodes) are `XmlElement`s
//!   between the text runs. y-tiptap does not store the marks of such elements; neither does
//!   this writer.
//!
//! Reading keeps unknown elements, attributes and marks, sets [`Node::yid`] on every element-backed
//! node to the Yjs `ID` of its element, and reads adjacent `XmlText`s as one run.
//!
//! Documents use `OffsetKind::Utf16` (Yjs counts UTF-16 code units), garbage collection and 32-bit
//! client ids (yrs feature `small-client`).

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Number as JsonNumber, Value};
use sha2::{Digest, Sha256};
use yrs::types::Attrs;
use yrs::types::xml::XmlOut;
use yrs::updates::decoder::Decode;
use yrs::{
    Any, BranchID, ClientID, Doc, Number, OffsetKind, Options, Out, ReadTxn, StateVector, Text,
    Transact, TransactionMut, Update, Xml, XmlElementPrelim, XmlElementRef, XmlFragment,
    XmlFragmentRef, XmlTextPrelim, XmlTextRef,
};

use crate::model::{Mark, Node, YId};
use crate::schema::{self, Default as AttrDefault};

/// The name of the fragment that holds the document.
pub const FIELD: &str = "default";

/// Errors of loading Yjs updates.
#[derive(Debug, thiserror::Error)]
pub enum YjsError {
    /// The bytes are not a Yjs v1 update.
    #[error("cannot decode the Yjs update: {0}")]
    Decode(String),
    /// The update does not apply.
    #[error("cannot apply the Yjs update: {0}")]
    Apply(String),
}

/// A new document with the options of the Notes service: UTF-16 offsets, garbage collection on,
/// 32-bit client ids. `client_id` is truncated to 32 bits; `None` picks a random one.
#[must_use]
pub fn new_doc(client_id: Option<u64>) -> Doc {
    let mut options = match client_id {
        Some(id) => Options::with_client_id(ClientID::new(id)),
        None => Options::default(),
    };
    options.offset_kind = OffsetKind::Utf16;
    options.skip_gc = false;
    options.cleanup_formatting = true;
    Doc::with_options(options)
}

/// A document loaded from a Yjs v1 update (a random client id).
///
/// # Errors
/// Returns [`YjsError`] when the bytes do not decode or apply.
pub fn doc_from_update(bytes: &[u8]) -> Result<Doc, YjsError> {
    let doc = new_doc(None);
    apply(&doc, bytes)?;
    Ok(doc)
}

fn apply(doc: &Doc, bytes: &[u8]) -> Result<(), YjsError> {
    let update = Update::decode_v1(bytes).map_err(|e| YjsError::Decode(e.to_string()))?;
    doc.transact_mut()
        .apply_update(update)
        .map_err(|e| YjsError::Apply(e.to_string()))
}

/// The full state of `doc` as a Yjs v1 update.
#[must_use]
pub fn encode_state(doc: &Doc) -> Vec<u8> {
    doc.transact()
        .encode_state_as_update_v1(&StateVector::default())
}

/// A copy of `doc` with another client id (a fork shares all identities with the original).
///
/// # Errors
/// Returns [`YjsError`] when the state cannot be loaded (cannot happen for a valid document).
pub fn fork(doc: &Doc, client_id: Option<u64>) -> Result<Doc, YjsError> {
    let copy = new_doc(client_id);
    apply(&copy, &encode_state(doc))?;
    Ok(copy)
}

/// Applies `change` to a fork of `doc` (client id `client_id`) in one transaction and returns the
/// Yjs update that carries the change; `doc` itself is not touched.
///
/// # Errors
/// Returns [`YjsError`] when the fork cannot be made.
pub fn diff_update<F>(doc: &Doc, client_id: Option<u64>, change: F) -> Result<Vec<u8>, YjsError>
where
    F: FnOnce(&mut TransactionMut, &XmlFragmentRef),
{
    let copy = fork(doc, client_id)?;
    let before = copy.transact().state_vector();
    let fragment = copy.get_or_insert_xml_fragment(FIELD);
    {
        let mut txn = copy.transact_mut();
        change(&mut txn, &fragment);
    }
    Ok(copy.transact().encode_diff_v1(&before))
}

/// The document held by the fragment `default` of `doc`.
#[must_use]
pub fn read_doc(doc: &Doc) -> Node {
    let fragment = doc.get_or_insert_xml_fragment(FIELD);
    read(&doc.transact(), &fragment)
}

// ---------------------------------------------------------------- JSON <-> Any

pub(crate) fn value_to_any(value: &Value) -> Any {
    match value {
        Value::Null => Any::Null,
        Value::Bool(b) => Any::Bool(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Any::Number(Number::Int(i))
            } else if let Some(f) = n.as_f64() {
                Any::Number(Number::Float(f))
            } else {
                Any::Null
            }
        }
        Value::String(s) => Any::String(Arc::from(s.as_str())),
        Value::Array(items) => Any::Array(items.iter().map(value_to_any).collect()),
        Value::Object(map) => Any::Map(Arc::new(
            map.iter()
                .map(|(k, v)| (k.clone(), value_to_any(v)))
                .collect(),
        )),
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
pub(crate) fn any_to_value(any: &Any) -> Value {
    match any {
        Any::Null | Any::Undefined => Value::Null,
        Any::Bool(b) => Value::Bool(*b),
        Any::Number(Number::Int(i)) => Value::from(*i),
        Any::Number(Number::Float(f)) => {
            // JavaScript has one number type: an integral float is an integer
            if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 {
                Value::from(*f as i64)
            } else {
                JsonNumber::from_f64(*f).map_or(Value::Null, Value::Number)
            }
        }
        Any::String(s) => Value::String(s.to_string()),
        Any::Buffer(_) => Value::Null,
        Any::Array(items) => Value::Array(items.iter().map(any_to_value).collect()),
        Any::Map(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), any_to_value(v)))
                .collect::<Map<String, Value>>(),
        ),
    }
}

// ---------------------------------------------------------------- defaults

fn fill_defaults(node: &mut Node) {
    if let Some(spec) = schema::node_spec(&node.r#type) {
        for a in spec.attrs {
            if node.attrs.contains_key(a.name) {
                continue;
            }
            let value = match a.default {
                AttrDefault::Num(n) => Value::from(n),
                AttrDefault::Bool(b) => Value::Bool(b),
                AttrDefault::Str(s) => Value::from(s),
                AttrDefault::Required | AttrDefault::Null => continue,
            };
            node.attrs.insert(a.name.to_owned(), value);
        }
    }
    for child in &mut node.content {
        fill_defaults(child);
    }
}

// ---------------------------------------------------------------- write

/// Writes the children of `doc` (a node of type `doc`) at the end of `fragment`.
///
/// Known node types get their schema defaults as attributes, as y-tiptap writes ProseMirror
/// attributes; `null` attributes are not written; marks of inline atoms are not stored.
pub fn write(txn: &mut TransactionMut, fragment: &XmlFragmentRef, doc: &Node) {
    write_children(txn, fragment, &doc.content);
}

/// Inserts `block` as the child number `index` of `fragment`, leaving the other children (and
/// their CRDT identity) alone.
pub fn insert_block(txn: &mut TransactionMut, fragment: &XmlFragmentRef, index: u32, block: &Node) {
    insert_element(txn, fragment, index, block);
}

fn write_children<F: XmlFragment>(txn: &mut TransactionMut, parent: &F, content: &[Node]) {
    let mut i = 0;
    while i < content.len() {
        if content[i].r#type == "text" {
            let start = i;
            while i < content.len() && content[i].r#type == "text" {
                i += 1;
            }
            write_text_run(txn, parent, &content[start..i]);
        } else {
            write_element(txn, parent, &content[i]);
            i += 1;
        }
    }
}

fn write_element<F: XmlFragment>(txn: &mut TransactionMut, parent: &F, node: &Node) {
    let len = parent.len(txn);
    insert_element(txn, parent, len, node);
}

/// Inserts `node` (a block or an inline atom, with its descendants) as the child number `index`
/// of `parent` and returns the new element.
pub(crate) fn insert_element<F: XmlFragment>(
    txn: &mut TransactionMut,
    parent: &F,
    index: u32,
    node: &Node,
) -> XmlElementRef {
    let node = with_defaults_shallow(node);
    let element = parent.insert(txn, index, XmlElementPrelim::empty(node.r#type.as_str()));
    for (key, value) in &node.attrs {
        if value.is_null() || key == "ychange" {
            continue;
        }
        element.insert_attribute(txn, key.as_str(), value_to_any(value));
    }
    write_children(txn, &element, &node.content);
    element
}

/// The Yjs identity of an element.
pub(crate) fn element_yid(el: &XmlElementRef) -> Option<YId> {
    let branch: &yrs::branch::Branch = el.as_ref();
    if let BranchID::Nested(id) = branch.id() {
        Some(YId {
            client: id.client.get(),
            clock: id.clock,
        })
    } else {
        None
    }
}

/// `node` with the defaults of its own type filled in (children are handled when written).
pub(crate) fn with_defaults_shallow(node: &Node) -> Node {
    let mut out = Node {
        content: Vec::new(),
        ..node.clone()
    };
    fill_defaults(&mut out);
    out.content.clone_from(&node.content);
    out
}

/// The key of a mark in the formatting attributes: its name, or `name--hash` for a second mark
/// of the same type on one node.
pub(crate) fn mark_keys(marks: &[Mark]) -> Vec<String> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    marks
        .iter()
        .map(|m| {
            let count = seen.entry(m.r#type.as_str()).or_insert(0);
            *count += 1;
            if *count == 1 {
                m.r#type.clone()
            } else {
                let json = serde_json::to_string(m).unwrap_or_default();
                format!("{}--{}", m.r#type, hash_of_json(&json))
            }
        })
        .collect()
}

/// Six bytes of the SHA-256 of the JSON, as eight base64 characters (y-tiptap's `hashOfJSON`
/// shape; the suffix only has to be recognizable and stable).
fn hash_of_json(json: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let digest = Sha256::digest(json.as_bytes());
    let mut out = String::with_capacity(8);
    for chunk in digest[..6].chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        for shift in [18, 12, 6, 0] {
            out.push(char::from(ALPHABET[((n >> shift) & 63) as usize]));
        }
    }
    out
}

pub(crate) fn utf16_len(s: &str) -> u32 {
    u32::try_from(s.encode_utf16().count()).unwrap_or(u32::MAX)
}

struct Range {
    rank: usize,
    key: String,
    attrs: Value,
    start: u32,
    len: u32,
}

fn write_text_run<F: XmlFragment>(txn: &mut TransactionMut, parent: &F, run: &[Node]) {
    let joined: String = run.iter().filter_map(|n| n.text.as_deref()).collect();
    if joined.is_empty() {
        return;
    }
    let text: XmlTextRef = parent.push_back(txn, XmlTextPrelim::new(joined));
    // maximal ranges of equal formatting, applied one attribute at a time in a fixed order so
    // that the encoding is deterministic
    let mut ranges: Vec<Range> = Vec::new();
    let mut open: HashMap<String, usize> = HashMap::new();
    let mut at = 0u32;
    for node in run {
        let value = node.text.as_deref().unwrap_or("");
        let len = utf16_len(value);
        if len == 0 {
            continue;
        }
        let keys = mark_keys(&node.marks);
        let mut present: Vec<&String> = Vec::new();
        for (key, mark) in keys.iter().zip(&node.marks) {
            let attrs = Value::Object(mark.attrs.clone());
            present.push(key);
            match open.get(key).copied() {
                Some(idx)
                    if ranges[idx].attrs == attrs && ranges[idx].start + ranges[idx].len == at =>
                {
                    ranges[idx].len += len;
                }
                _ => {
                    ranges.push(Range {
                        rank: schema::mark_rank(&mark.r#type),
                        key: key.clone(),
                        attrs,
                        start: at,
                        len,
                    });
                    open.insert(key.clone(), ranges.len() - 1);
                }
            }
        }
        at += len;
    }
    ranges.sort_by(|a, b| (a.rank, &a.key, a.start).cmp(&(b.rank, &b.key, b.start)));
    for r in ranges {
        let attrs = Attrs::from([(Arc::from(r.key.as_str()), value_to_any(&r.attrs))]);
        text.format(txn, r.start, r.len, attrs);
    }
}

// ---------------------------------------------------------------- read

/// Reads the document held by `fragment`: a node of type `doc`.
#[must_use]
pub fn read<T: ReadTxn>(txn: &T, fragment: &XmlFragmentRef) -> Node {
    Node::with_content("doc", read_children(txn, fragment))
}

fn read_children<T: ReadTxn, F: XmlFragment>(txn: &T, parent: &F) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::new();
    for child in parent.children(txn) {
        match child {
            XmlOut::Element(el) => out.push(read_element(txn, &el)),
            XmlOut::Text(text) => {
                for node in read_text(txn, &text) {
                    push_text(&mut out, node);
                }
            }
            XmlOut::Fragment(_) => {}
        }
    }
    out
}

/// Adds a text node, joining it to the previous one when both are text with the same marks (what
/// ProseMirror's `Fragment.fromArray` does).
fn push_text(out: &mut Vec<Node>, node: Node) {
    if let Some(last) = out.last_mut()
        && last.r#type == "text"
        && last.marks == node.marks
    {
        if let (Some(a), Some(b)) = (last.text.as_mut(), node.text.as_deref()) {
            a.push_str(b);
        }
        return;
    }
    out.push(node);
}

fn read_element<T: ReadTxn>(txn: &T, el: &XmlElementRef) -> Node {
    let mut node = Node::new(el.tag());
    for (name, value) in el.attributes(txn) {
        if let Out::Any(any) = value {
            let v = any_to_value(&any);
            if !v.is_null() {
                node.attrs.insert(name.to_owned(), v);
            }
        }
    }
    node.content = read_children(txn, el);
    let branch: &yrs::branch::Branch = el.as_ref();
    if let BranchID::Nested(id) = branch.id() {
        node.yid = Some(YId {
            client: id.client.get(),
            clock: id.clock,
        });
    }
    with_defaults_shallow(&node)
}

/// `yattr2markname`: strips a `--` plus eight base64 characters suffix.
pub(crate) fn mark_name(key: &str) -> &str {
    let n = key.len();
    if n >= 10 && key.is_char_boundary(n - 10) {
        let (head, tail) = key.split_at(n - 10);
        if let Some(hash) = tail.strip_prefix("--")
            && hash
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        {
            return head;
        }
    }
    key
}

fn read_text<T: ReadTxn>(txn: &T, text: &XmlTextRef) -> Vec<Node> {
    let mut out = Vec::new();
    for diff in text.diff(txn, |_| ()) {
        let Out::Any(Any::String(value)) = &diff.insert else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let mut keyed: Vec<(usize, String, Mark)> = diff
            .attributes
            .iter()
            .flat_map(|attrs| attrs.iter())
            .map(|(key, attrs)| {
                let name = mark_name(key);
                let attrs = match any_to_value(attrs) {
                    Value::Object(m) => m,
                    _ => Map::new(),
                };
                (
                    schema::mark_rank(name),
                    key.to_string(),
                    Mark {
                        r#type: name.to_owned(),
                        attrs,
                    },
                )
            })
            .collect();
        keyed.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        let mut node = Node::text(value);
        node.marks = keyed.into_iter().map(|(_, _, m)| m).collect();
        push_text(&mut out, node);
    }
    out
}
