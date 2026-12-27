//! Reconciling old blocks with new ones (plan D12 steps 1, 2 and 4, recursively): identical blocks
//! are untouched, the others are paired in order by type and edited in place, and only unpaired
//! blocks are deleted or inserted.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use serde_json::Value;
use sha2::{Digest, Sha256};
use similar::{Algorithm, DiffTag, TextDiff, capture_diff_slices};
use yrs::types::xml::XmlOut;
use yrs::{TransactionMut, Xml, XmlElementRef, XmlFragment};

use super::inline;
use super::{BlockRecord, OpProblem, OpProblemCode, RecordKind, Snapshot, Summary, block_hash};
use crate::model::{Mark, Node, YId};
use crate::parse::parse;
use crate::schema;
use crate::serialize::{SerializeOptions, serialize};
use crate::yjs::{element_yid, insert_element, value_to_any};

/// The marks Markdown can express.
pub(crate) const EXPRESSIBLE_MARKS: &[&str] = &[
    "link",
    "bold",
    "italic",
    "underline",
    "strike",
    "highlight",
    "code",
];

/// The attributes of a node type that Markdown carries; the others (colors, sizes, spans) are
/// never touched by an operation.
pub(crate) fn expressible_attrs(node_type: &str) -> &'static [&'static str] {
    match node_type {
        "heading" => &["level"],
        "orderedList" => &["start"],
        "taskItem" => &["checked"],
        "codeBlock" => &["language"],
        "callout" => &["variant"],
        "tableHeader" | "tableCell" => &["align"],
        "entityCard" => &["ref"],
        "childPage" => &["note_id"],
        "harnessImage" => &["file_id", "alt", "caption"],
        "harnessFile" => &["file_id", "name"],
        "entityRef" => &["ref", "label"],
        "mention" => &["handle"],
        _ => &[],
    }
}

/// `node` reduced to what Markdown can say: no ids, no Yjs identities, only expressible
/// attributes and marks.
pub(crate) fn expressible(node: &Node) -> Node {
    let names = expressible_attrs(&node.r#type);
    let attrs = node
        .attrs
        .iter()
        .filter(|(k, v)| names.contains(&k.as_str()) && !v.is_null())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let marks = node
        .marks
        .iter()
        .filter(|m| EXPRESSIBLE_MARKS.contains(&m.r#type.as_str()))
        .map(|m| {
            let mut out = Mark::new(&m.r#type);
            if m.r#type == "link"
                && let Some(href) = m.attrs.get("href")
            {
                out.attrs.insert("href".to_owned(), href.clone());
            }
            out
        })
        .collect();
    Node {
        r#type: node.r#type.clone(),
        attrs,
        content: node.content.iter().map(expressible).collect(),
        marks,
        text: node.text.clone(),
        yid: None,
    }
}

/// The identity of a block for "identical": its type and deep content, without ids.
pub(crate) fn key(node: &Node, all: bool) -> String {
    let json = if all {
        serde_json::to_string(node)
    } else {
        serde_json::to_string(&expressible(node))
    }
    .unwrap_or_default();
    Sha256::digest(json.as_bytes())
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Inline content: paragraph, heading, code block, details summary.
    Text,
    /// Block children.
    Container,
    /// A block atom (rule, card, image, file).
    Leaf,
    /// Not in the schema.
    Unknown,
}

pub(crate) fn kind_of(node: &Node) -> Kind {
    match schema::node_spec(&node.r#type) {
        None => Kind::Unknown,
        Some(s) if matches!(s.content, "inline*" | "text*") => Kind::Text,
        Some(s) if !s.content.is_empty() => Kind::Container,
        Some(_) => Kind::Leaf,
    }
}

fn plain(node: &Node, out: &mut String) {
    if let Some(t) = &node.text {
        out.push_str(t);
    } else if node.content.is_empty() && schema::node_spec(&node.r#type).is_some_and(|s| s.inline) {
        out.push('\u{fffc}');
    }
    for c in &node.content {
        plain(c, out);
    }
}

fn similarity(a: &Node, b: &Node) -> f32 {
    let (mut x, mut y) = (String::new(), String::new());
    plain(a, &mut x);
    plain(b, &mut y);
    if x.is_empty() && y.is_empty() {
        return 1.0;
    }
    TextDiff::from_chars(x.as_str(), y.as_str()).ratio()
}

fn has_unknown(node: &Node) -> bool {
    (node.r#type != "text" && schema::node_spec(&node.r#type).is_none())
        || node.content.iter().any(has_unknown)
}

fn has_placeholder(node: &Node) -> bool {
    matches!(
        node.r#type.as_str(),
        "harness:placeholder"
            | "harness:inline_placeholder"
            | "workplace:placeholder"
            | "workplace:inline_placeholder"
    ) || node.content.iter().any(has_placeholder)
}

pub(crate) fn read_only(message: &str) -> OpProblem {
    OpProblem::new(OpProblemCode::ReadOnlyBlock, message)
}

fn structure() -> OpProblem {
    OpProblem::new(
        OpProblemCode::Conflict,
        "the page changed under the operation (unexpected structure); re-read the page",
    )
}

/// Whether the block's own Markdown reads back as the block (modulo ids and what Markdown cannot
/// say). When it does not (a parser divergence), formatting of its retained characters is not
/// touched.
pub(crate) fn round_trips(block: &Node) -> bool {
    let doc = Node::with_content("doc", vec![block.clone()]);
    let markdown = serialize(&doc, &SerializeOptions::default()).markdown;
    let parsed = parse(&markdown);
    parsed.content.len() == 1 && expressible(&parsed.content[0]).json_eq(&expressible(block))
}

// ---------------------------------------------------------------- records

struct Entry {
    kind: RecordKind,
    prev: Option<YId>,
    before: Option<Node>,
    seq: usize,
}

/// `node` without Yjs identities: a record holds plain ProseMirror JSON.
fn plain_json(node: &Node) -> Node {
    Node {
        content: node.content.iter().map(plain_json).collect(),
        yid: None,
        ..node.clone()
    }
}

/// Collects what a call did to top-level blocks.
pub(crate) struct Recorder {
    orig: Vec<YId>,
    orig_idx: HashMap<YId, usize>,
    entries: BTreeMap<YId, Entry>,
    seq: usize,
}

impl Recorder {
    pub(crate) fn new(first: &Snapshot) -> Self {
        let orig: Vec<YId> = first.live.content.iter().filter_map(|n| n.yid).collect();
        let orig_idx = orig.iter().enumerate().map(|(i, y)| (*y, i)).collect();
        Self {
            orig,
            orig_idx,
            entries: BTreeMap::new(),
            seq: 0,
        }
    }

    fn next_seq(&mut self) -> usize {
        self.seq += 1;
        self.seq
    }

    fn changed(&mut self, yid: YId, before: &Node) {
        let before = &plain_json(before);
        if self.entries.contains_key(&yid) {
            return;
        }
        let seq = self.next_seq();
        self.entries.insert(
            yid,
            Entry {
                kind: RecordKind::Changed,
                prev: None,
                before: Some(before.clone()),
                seq,
            },
        );
    }

    fn deleted(&mut self, yid: YId, before: &Node) {
        let before = &plain_json(before);
        let prev = self
            .orig_idx
            .get(&yid)
            .and_then(|i| i.checked_sub(1))
            .and_then(|j| self.orig.get(j).copied());
        match self.entries.get_mut(&yid) {
            Some(e) if e.kind == RecordKind::Inserted => {
                self.entries.remove(&yid);
            }
            Some(e) => {
                e.kind = RecordKind::Deleted;
                e.prev = prev;
            }
            None => {
                let seq = self.next_seq();
                self.entries.insert(
                    yid,
                    Entry {
                        kind: RecordKind::Deleted,
                        prev,
                        before: Some(before.clone()),
                        seq,
                    },
                );
            }
        }
    }

    fn inserted(&mut self, yid: YId) {
        let seq = self.next_seq();
        self.entries.insert(
            yid,
            Entry {
                kind: RecordKind::Inserted,
                prev: None,
                before: None,
                seq,
            },
        );
    }

    /// The records, existing blocks in their original order, then the inserted ones.
    pub(crate) fn finish(self, last: &Snapshot) -> Vec<BlockRecord> {
        let hashes: HashMap<YId, String> = last
            .live
            .content
            .iter()
            .filter_map(|n| n.yid.map(|y| (y, block_hash(n))))
            .collect();
        let mut rows: Vec<(usize, usize, YId, Entry)> = self
            .entries
            .into_iter()
            .map(|(y, e)| {
                let pos = self.orig_idx.get(&y).copied().unwrap_or(usize::MAX);
                (pos, e.seq, y, e)
            })
            .collect();
        rows.sort_by_key(|(pos, seq, _, _)| (*pos, *seq));
        rows.into_iter()
            .map(|(_, _, yid, e)| BlockRecord {
                yid,
                kind: e.kind,
                prev: e.prev,
                before: e.before,
                after_hash: match e.kind {
                    RecordKind::Deleted => None,
                    _ => hashes.get(&yid).cloned(),
                },
            })
            .collect()
    }
}

/// The state of one call while it reconciles.
pub(crate) struct Cx {
    /// Yjs mutations made so far.
    pub muts: usize,
    /// Exact mode (revert): every mark and attribute is compared and restored.
    pub all: bool,
    /// Block counts.
    pub stats: Summary,
    pub rec: Recorder,
    top_yids: Vec<Option<YId>>,
    /// The top-level blocks as stored (what a record's `before` holds).
    top_nodes: Vec<Node>,
}

impl Cx {
    pub(crate) fn new(rec: Recorder) -> Self {
        Self {
            muts: 0,
            all: false,
            stats: Summary::default(),
            rec,
            top_yids: Vec::new(),
            top_nodes: Vec::new(),
        }
    }

    /// Takes the top-level blocks of the snapshot an edit is made against.
    pub(crate) fn set_top(&mut self, snap: &Snapshot) {
        self.top_yids = snap.live.content.iter().map(|n| n.yid).collect();
        self.top_nodes.clone_from(&snap.live.content);
    }
}

// ---------------------------------------------------------------- attributes

fn effective(node: &Node, name: &str) -> Value {
    node.attrs
        .get(name)
        .cloned()
        .or_else(|| {
            schema::node_spec(&node.r#type)
                .and_then(|s| s.attrs.iter().find(|a| a.name == name))
                .and_then(|a| a.default.value())
        })
        .unwrap_or(Value::Null)
}

fn set_attrs(cx: &mut Cx, txn: &mut TransactionMut, el: &XmlElementRef, old: &Node, new: &Node) {
    let names: Vec<String> = if cx.all {
        let mut names: Vec<String> = old.attrs.keys().chain(new.attrs.keys()).cloned().collect();
        if let Some(spec) = schema::node_spec(&old.r#type) {
            names.extend(spec.attrs.iter().map(|a| a.name.to_owned()));
        }
        names.sort();
        names.dedup();
        names
    } else {
        expressible_attrs(&old.r#type)
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    };
    for name in names {
        if name == "ychange" {
            continue;
        }
        let (o, n) = (effective(old, &name), effective(new, &name));
        if o == n {
            continue;
        }
        if n.is_null() {
            el.remove_attribute(txn, &name);
        } else {
            el.insert_attribute(txn, name.as_str(), value_to_any(&n));
        }
        cx.muts += 1;
    }
}

// ---------------------------------------------------------------- reconcile

/// One level of siblings to reconcile.
pub(crate) struct Level<'a> {
    /// The index of `old[0]` among the parent's children.
    pub base: u32,
    /// The old blocks (canonical, as they are in the document).
    pub old: &'a [Node],
    /// The old blocks as the parser reads their Markdown: the basis of "identical". Same length
    /// as `old`.
    pub reference: &'a [Node],
    /// The new blocks.
    pub new: &'a [Node],
    /// Old blocks that are never deleted or changed (empty paragraphs between a page's blocks);
    /// empty, or as long as `old`.
    pub pinned: &'a [bool],
    /// 0 for the page's top-level blocks.
    pub depth: usize,
}

/// A block to edit in place.
pub(crate) struct Trio<'a> {
    pub old: &'a Node,
    pub reference: &'a Node,
    pub new: &'a Node,
}

enum Step {
    Pair(usize, usize),
    Replace(Range<usize>, Range<usize>),
}

fn pair_gap(old: &[Node], new: &[Node], pinned: &[bool]) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    let mut next_new = 0;
    for (oi, o) in old.iter().enumerate() {
        let kind = kind_of(o);
        if kind == Kind::Unknown || pinned.get(oi).copied().unwrap_or(false) {
            continue;
        }
        let found = (next_new..new.len()).find(|&nj| {
            let n = &new[nj];
            n.r#type == o.r#type && (kind != Kind::Text || nj == oi || similarity(o, n) >= 0.3)
        });
        if let Some(nj) = found {
            pairs.push((oi, nj));
            next_new = nj + 1;
        }
    }
    pairs
}

fn plan(old: &[Node], reference: &[Node], new: &[Node], pinned: &[bool], all: bool) -> Vec<Step> {
    let ko: Vec<String> = reference.iter().map(|n| key(n, all)).collect();
    let kn: Vec<String> = new.iter().map(|n| key(n, all)).collect();
    let ops = capture_diff_slices(Algorithm::Myers, &ko, &kn);
    let mut steps = Vec::new();
    let mut gap: Option<(Range<usize>, Range<usize>)> = None;
    let flush = |gap: &mut Option<(Range<usize>, Range<usize>)>, steps: &mut Vec<Step>| {
        let Some((o, n)) = gap.take() else { return };
        let pairs = pair_gap(
            &old[o.clone()],
            &new[n.clone()],
            pinned.get(o.clone()).unwrap_or(&[]),
        );
        let (mut co, mut cn) = (o.start, n.start);
        for (po, pn) in pairs {
            let (po, pn) = (o.start + po, n.start + pn);
            if po > co || pn > cn {
                steps.push(Step::Replace(co..po, cn..pn));
            }
            steps.push(Step::Pair(po, pn));
            co = po + 1;
            cn = pn + 1;
        }
        if co < o.end || cn < n.end {
            steps.push(Step::Replace(co..o.end, cn..n.end));
        }
    };
    for op in &ops {
        let (tag, o, n) = op.as_tag_tuple();
        if tag == DiffTag::Equal {
            flush(&mut gap, &mut steps);
        } else {
            gap = Some(match gap.take() {
                Some((go, gn)) => (go.start..o.end, gn.start..n.end),
                None => (o, n),
            });
        }
    }
    flush(&mut gap, &mut steps);
    steps
}

/// Reconciles `lv.old` (children of `parent` from index `lv.base`) with `lv.new`.
pub(crate) fn reconcile_list<F: XmlFragment>(
    cx: &mut Cx,
    txn: &mut TransactionMut,
    parent: &F,
    lv: &Level<'_>,
) -> Result<(), OpProblem> {
    let steps = plan(lv.old, lv.reference, lv.new, lv.pinned, cx.all);
    // Validate first so that a refusal never leaves a half-applied fork behind.
    for step in &steps {
        if let Step::Replace(or, nr) = step {
            if lv.old[or.clone()].iter().any(has_unknown) {
                return Err(read_only(
                    "the operation would delete or change content that cannot be shown in \
                     Markdown (a `<!-- harness:block … -->` or `<!-- harness:inline … -->` \
                     placeholder); leave it as it is",
                ));
            }
            if lv.new[nr.clone()].iter().any(has_placeholder) {
                return Err(read_only(
                    "a placeholder comment in the new Markdown has nothing to stand for",
                ));
            }
        }
    }
    for step in steps.into_iter().rev() {
        match step {
            Step::Pair(oi, ni) => {
                let trio = Trio {
                    old: &lv.old[oi],
                    reference: &lv.reference[oi],
                    new: &lv.new[ni],
                };
                reconcile_pair(
                    cx,
                    txn,
                    parent,
                    lv.base + u32::try_from(oi).unwrap_or(0),
                    lv.depth,
                    &trio,
                )?;
            }
            Step::Replace(or, nr) => {
                // pinned old blocks stay; the others are deleted run by run
                let mut runs: Vec<Range<usize>> = Vec::new();
                for i in or.clone() {
                    if lv.pinned.get(i).copied().unwrap_or(false) {
                        continue;
                    }
                    match runs.last_mut() {
                        Some(last) if last.end == i => last.end = i + 1,
                        _ => runs.push(i..i + 1),
                    }
                }
                let at = lv.base
                    + u32::try_from(runs.first().map_or(or.start, |r| r.start)).unwrap_or(0);
                for run in runs.iter().rev() {
                    if lv.depth == 0 {
                        for i in run.clone() {
                            let abs = lv.base as usize + i;
                            if let (Some(Some(y)), Some(node)) = (
                                cx.top_yids.get(abs).copied(),
                                cx.top_nodes.get(abs).cloned(),
                            ) {
                                cx.rec.deleted(y, &node);
                            }
                        }
                    }
                    let start = lv.base + u32::try_from(run.start).unwrap_or(0);
                    parent.remove_range(txn, start, u32::try_from(run.len()).unwrap_or(0));
                    cx.muts += 1;
                    cx.stats.deleted += run.len();
                }
                for (k, node) in lv.new[nr].iter().enumerate() {
                    let el = insert_element(txn, parent, at + u32::try_from(k).unwrap_or(0), node);
                    cx.muts += 1;
                    cx.stats.inserted += 1;
                    if lv.depth == 0
                        && let Some(y) = element_yid(&el)
                    {
                        cx.rec.inserted(y);
                    }
                }
            }
        }
    }
    Ok(())
}

/// Edits the child `idx` of `parent` (a block that is paired with `t.new`) in place.
pub(crate) fn reconcile_pair<F: XmlFragment>(
    cx: &mut Cx,
    txn: &mut TransactionMut,
    parent: &F,
    idx: u32,
    depth: usize,
    t: &Trio<'_>,
) -> Result<(), OpProblem> {
    let Some(XmlOut::Element(el)) = parent.get(&*txn, idx) else {
        return Err(structure());
    };
    let start = cx.muts;
    set_attrs(cx, txn, &el, t.old, t.new);
    let own = cx.muts != start;
    match kind_of(t.old) {
        Kind::Text => {
            inline::diff_text_block(cx, txn, &el, t.old, t.new)?;
            if cx.muts != start {
                cx.stats.changed += 1;
            }
        }
        Kind::Container => {
            if own {
                cx.stats.changed += 1;
            }
            let reference = if t.reference.content.len() == t.old.content.len() {
                &t.reference.content
            } else {
                &t.old.content
            };
            reconcile_list(
                cx,
                txn,
                &el,
                &Level {
                    base: 0,
                    old: &t.old.content,
                    reference,
                    new: &t.new.content,
                    pinned: &[],
                    depth: depth + 1,
                },
            )?;
        }
        Kind::Leaf | Kind::Unknown => {
            if own {
                cx.stats.changed += 1;
            }
        }
    }
    if depth == 0 && cx.muts != start {
        let abs = idx as usize;
        if let (Some(Some(y)), Some(node)) = (
            cx.top_yids.get(abs).copied(),
            cx.top_nodes.get(abs).cloned(),
        ) {
            cx.rec.changed(y, &node);
        }
    }
    Ok(())
}
