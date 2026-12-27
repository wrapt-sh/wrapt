//! Projections of a document (ADR-0033 "Projection job", plan D5 and D19) and block ids.
//!
//! Everything is computed over the **canonicalized** document, the one the Markdown is written
//! from, so paths agree with the source map of [`crate::serialize`]; [`Projection::doc_json`] is
//! the document as given.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::canonicalize::canonicalize;
use crate::grammar::{is_js_space, js_trim};
use crate::model::{Node, YId};
use crate::schema;
use crate::serialize::{SerializeOptions, serialize};

/// The most bytes of text in one search part (SV1's body limit, D19).
pub const PART_LIMIT: usize = 32 * 1024;
/// The most parts a note gets (SV1's normalizer accepts 200 documents per entity, one is the
/// note's main document).
pub const MAX_PARTS: usize = 199;

/// An entry of the outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineEntry {
    /// The public id of the heading block.
    pub id: Option<String>,
    /// The heading level, 1 to 3.
    pub level: u8,
    /// The heading text.
    pub text: String,
}

/// How a block is identified in [`Projection::block_index`]: public ids are hints and may be
/// duplicated, so the Yjs identity is the key when the node has one, else the path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BlockKey {
    /// The Yjs identity of the block's element.
    Yjs(YId),
    /// Child indexes from the root of the canonicalized document.
    Path(Vec<u32>),
}

/// What the block index records about a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockInfo {
    /// The public block id (a hint).
    pub id: Option<String>,
    /// The node type.
    pub node_type: String,
    /// Child indexes from the root of the canonicalized document.
    pub path: Vec<u32>,
    /// The first 16 hex characters of the SHA-256 of the block's normalized text.
    pub text_hash: String,
}

/// The references a document makes (none come from code).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Refs {
    /// Canonical entity refs of chips and cards, once each, in order of appearance.
    pub entity_refs: Vec<String>,
    /// Mention handles (no `@`), once each, in order of appearance.
    pub handles: Vec<String>,
}

/// A search part (D19): a stretch of the plain text anchored at its first block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// The public id of the part's first block, if it has one.
    pub anchor_id: Option<String>,
    /// The heading of the section the part starts in; empty before the first heading (the caller
    /// uses the page title).
    pub heading: String,
    /// The text, at most [`PART_LIMIT`] bytes.
    pub text: String,
}

/// The derived forms of a document.
#[derive(Debug, Clone, PartialEq)]
pub struct Projection {
    /// The canonical Markdown.
    pub markdown: String,
    /// The document as given, as ProseMirror JSON.
    pub doc_json: Value,
    /// The text of all text blocks, one block per line (cells of a table row joined by tabs).
    pub plain_text: String,
    /// The headings.
    pub outline: Vec<OutlineEntry>,
    /// Every block (nodes with an `id` attribute, list items included).
    pub block_index: BTreeMap<BlockKey, BlockInfo>,
    /// Chips, cards and mentions.
    pub refs: Refs,
    /// The search parts. Concatenated, they are exactly `plain_text` (up to [`MAX_PARTS`] parts).
    pub parts: Vec<Part>,
}

// ---------------------------------------------------------------- text

fn inline_text(nodes: &[Node]) -> String {
    let mut out = String::new();
    for node in nodes {
        match node.r#type.as_str() {
            "text" => out.push_str(node.text.as_deref().unwrap_or("")),
            "hardBreak" => out.push('\n'),
            "entityRef" => {
                out.push_str(
                    node.str_attr("label")
                        .or_else(|| node.str_attr("ref"))
                        .unwrap_or(""),
                );
            }
            "mention" => {
                out.push('@');
                out.push_str(node.str_attr("handle").unwrap_or(""));
            }
            _ => {}
        }
    }
    out
}

/// A text-bearing stretch of the document, in order.
struct Leaf {
    /// The public id of the nearest block at or above the leaf.
    anchor: Option<String>,
    text: String,
    /// The level, when the leaf is a heading.
    heading: Option<u8>,
    /// The leaf's own public id (a heading's, for the outline).
    own_id: Option<String>,
}

fn heading_level(node: &Node) -> u8 {
    node.attrs
        .get("level")
        .and_then(Value::as_u64)
        .map_or(1, |l| u8::try_from(l.clamp(1, 3)).unwrap_or(1))
}

fn collect_leaves(node: &Node, anchor: Option<&str>, out: &mut Vec<Leaf>) {
    let own = node.id().or(anchor);
    let mut push = |text: String, heading: Option<u8>| {
        out.push(Leaf {
            anchor: own.map(str::to_owned),
            text,
            heading,
            own_id: node.id().map(str::to_owned),
        });
    };
    match node.r#type.as_str() {
        "paragraph" => push(inline_text(&node.content), None),
        "heading" => push(inline_text(&node.content), Some(heading_level(node))),
        "codeBlock" => push(
            node.content
                .iter()
                .filter_map(|n| n.text.as_deref())
                .collect(),
            None,
        ),
        "table" => {
            for row in &node.content {
                let cells: Vec<String> = row
                    .content
                    .iter()
                    .map(|cell| {
                        cell.content
                            .first()
                            .map(|p| inline_text(&p.content))
                            .unwrap_or_default()
                    })
                    .collect();
                push(cells.join("\t"), None);
            }
        }
        "detailsSummary" => push(
            node.content
                .iter()
                .filter_map(|n| n.text.as_deref())
                .collect(),
            None,
        ),
        "harnessImage" => {
            let parts: Vec<&str> = ["alt", "caption"]
                .iter()
                .filter_map(|k| node.str_attr(k))
                .collect();
            push(parts.join(" "), None);
        }
        "harnessFile" => push(node.str_attr("name").unwrap_or("").to_owned(), None),
        _ => {
            for child in &node.content {
                collect_leaves(child, own, out);
            }
        }
    }
}

/// The text of a block with whitespace runs collapsed to one space: the input of `text_hash`.
fn normalized_text(node: &Node) -> String {
    let mut leaves = Vec::new();
    collect_leaves(node, None, &mut leaves);
    let joined = leaves
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = String::with_capacity(joined.len());
    let mut in_space = false;
    for c in joined.chars() {
        if is_js_space(c) {
            in_space = true;
        } else {
            if in_space && !out.is_empty() {
                out.push(' ');
            }
            in_space = false;
            out.push(c);
        }
    }
    js_trim(&out).to_owned()
}

fn text_hash(node: &Node) -> String {
    let digest = Sha256::digest(normalized_text(node).as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------- index, refs

fn index_blocks(node: &Node, path: &mut Vec<u32>, index: &mut BTreeMap<BlockKey, BlockInfo>) {
    if schema::node_spec(&node.r#type).is_some_and(schema::NodeSpec::has_id) {
        let key = node
            .yid
            .map_or_else(|| BlockKey::Path(path.clone()), BlockKey::Yjs);
        index.insert(
            key,
            BlockInfo {
                id: node.id().map(str::to_owned),
                node_type: node.r#type.clone(),
                path: path.clone(),
                text_hash: text_hash(node),
            },
        );
    }
    for (i, child) in node.content.iter().enumerate() {
        path.push(u32::try_from(i).unwrap_or(u32::MAX));
        index_blocks(child, path, index);
        path.pop();
    }
}

fn collect_refs(node: &Node, refs: &mut Refs, seen: &mut (BTreeSet<String>, BTreeSet<String>)) {
    match node.r#type.as_str() {
        "entityRef" | "entityCard" => {
            if let Some(r) = node.str_attr("ref")
                && seen.0.insert(r.to_owned())
            {
                refs.entity_refs.push(r.to_owned());
            }
        }
        "mention" => {
            if let Some(h) = node.str_attr("handle")
                && seen.1.insert(h.to_owned())
            {
                refs.handles.push(h.to_owned());
            }
        }
        _ => {}
    }
    for child in &node.content {
        collect_refs(child, refs, seen);
    }
}

// ---------------------------------------------------------------- parts (D19)

struct Piece {
    anchor: Option<String>,
    text: String,
    /// The piece is a heading: it starts a section.
    starts_section: bool,
    /// The title of the section the piece is in.
    title: String,
}

fn floor_char_boundary(s: &str, at: usize) -> usize {
    let mut i = at.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn pack(pieces: &[Piece], respect_sections: bool) -> Vec<Part> {
    let mut parts: Vec<Part> = Vec::new();
    let mut cur: Option<Part> = None;
    for piece in pieces {
        if respect_sections && piece.starts_section {
            parts.extend(cur.take());
        }
        let mut rest: &str = &piece.text;
        while !rest.is_empty() {
            let part = cur.get_or_insert_with(|| Part {
                anchor_id: piece.anchor.clone(),
                heading: piece.title.clone(),
                text: String::new(),
            });
            let room = PART_LIMIT - part.text.len();
            if rest.len() <= room {
                part.text.push_str(rest);
                break;
            }
            if part.text.is_empty() {
                // a block longer than a part: cut it at a character boundary
                let cut = floor_char_boundary(rest, PART_LIMIT)
                    .max(rest.chars().next().map_or(1, char::len_utf8));
                part.text.push_str(&rest[..cut]);
                rest = &rest[cut..];
            }
            parts.extend(cur.take());
        }
    }
    parts.extend(cur.take());
    parts
}

fn build_parts(leaves: &[Leaf]) -> Vec<Part> {
    let leaves: Vec<&Leaf> = leaves.iter().filter(|l| !l.text.is_empty()).collect();
    let mut title = String::new();
    let mut pieces = Vec::with_capacity(leaves.len());
    for (i, leaf) in leaves.iter().enumerate() {
        let starts_section = leaf.heading.is_some();
        if starts_section {
            title.clone_from(&leaf.text);
        }
        let mut text = leaf.text.clone();
        if i + 1 < leaves.len() {
            text.push('\n');
        }
        pieces.push(Piece {
            anchor: leaf.anchor.clone(),
            text,
            starts_section,
            title: title.clone(),
        });
    }
    let mut parts = pack(&pieces, true);
    if parts.len() > MAX_PARTS {
        parts = pack(&pieces, false);
        parts.truncate(MAX_PARTS);
    }
    parts
}

/// Projects `doc`: Markdown, JSON, plain text, outline, block index, refs and search parts.
#[must_use]
pub fn project(doc: &Node) -> Projection {
    let canonical = canonicalize(doc);
    let markdown = serialize(&canonical, &SerializeOptions::default()).markdown;
    let mut leaves = Vec::new();
    collect_leaves(&canonical, None, &mut leaves);
    let non_empty: Vec<&Leaf> = leaves.iter().filter(|l| !l.text.is_empty()).collect();
    let plain_text = non_empty
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let outline = leaves
        .iter()
        .filter_map(|l| {
            l.heading.map(|level| OutlineEntry {
                id: l.own_id.clone(),
                level,
                text: l.text.clone(),
            })
        })
        .collect();
    let mut block_index = BTreeMap::new();
    index_blocks(&canonical, &mut Vec::new(), &mut block_index);
    let mut refs = Refs::default();
    collect_refs(
        &canonical,
        &mut refs,
        &mut (BTreeSet::new(), BTreeSet::new()),
    );
    Projection {
        markdown,
        doc_json: serde_json::to_value(doc).unwrap_or(Value::Null),
        plain_text,
        outline,
        block_index,
        refs,
        parts: build_parts(&leaves),
    }
}

// ---------------------------------------------------------------- ids

const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

fn random_bytes(buf: &mut [u8]) {
    if getrandom::fill(buf).is_ok() {
        return;
    }
    // no system entropy: fall back to the randomly seeded hasher of the standard library
    use std::hash::{BuildHasher, Hasher};
    for (i, byte) in buf.iter_mut().enumerate() {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_usize(i);
        *byte = hasher.finish().to_le_bytes()[0];
    }
}

/// A new public block id: 10 characters of `[0-9a-z]`, as WK0's UniqueID makes them.
#[must_use]
pub fn new_block_id() -> String {
    let mut id = String::with_capacity(10);
    let mut buf = [0u8; 16];
    while id.len() < 10 {
        random_bytes(&mut buf);
        for &b in &buf {
            // 252 = 7 * 36: reject the rest so that every character is equally likely
            if b < 252 && id.len() < 10 {
                id.push(char::from(ALPHABET[usize::from(b) % 36]));
            }
        }
    }
    id
}

fn existing_ids(node: &Node, ids: &mut BTreeSet<String>) {
    if let Some(id) = node.id() {
        ids.insert(id.to_owned());
    }
    for child in &node.content {
        existing_ids(child, ids);
    }
}

fn fill(node: &mut Node, taken: &mut BTreeSet<String>, filled: &mut usize) {
    if schema::node_spec(&node.r#type).is_some_and(schema::NodeSpec::has_id) && node.id().is_none()
    {
        let id = loop {
            let candidate = new_block_id();
            if taken.insert(candidate.clone()) {
                break candidate;
            }
        };
        node.attrs.insert("id".to_owned(), Value::from(id));
        *filled += 1;
    }
    for child in &mut node.content {
        fill(child, taken, filled);
    }
}

/// Gives every block node (a node whose schema has an `id` attribute) that has no id a new one;
/// existing ids are never touched. Returns how many ids were filled. Unknown nodes get none.
pub fn ensure_ids(doc: &mut Node) -> usize {
    let mut taken = BTreeSet::new();
    existing_ids(doc, &mut taken);
    let mut filled = 0;
    fill(doc, &mut taken, &mut filled);
    filled
}
