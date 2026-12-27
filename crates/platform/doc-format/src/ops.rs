//! The agent operation engine of ADR-0034 (plan D12): targeted Markdown operations applied to a
//! live Yjs document as one minimal CRDT change.
//!
//! [`apply_ops`] never touches the document it is given. It works on a fork that uses the agent's
//! client id, applies up to [`MAX_OPS`] operations in order (each sees the result of the earlier
//! ones), and returns the Yjs update that carries the whole change; the caller applies that update
//! to the live document after its commit. Any problem rejects the whole call and nothing is
//! returned but the problems.
//!
//! Every operation becomes "replace the Markdown of a contiguous range of top-level blocks":
//!
//! * `str_replace` replaces the text of the one occurrence of `old` in the canonical Markdown
//!   (without id markers);
//! * `insert` appends the new Markdown to the slice of the target block (or to the end of a
//!   heading's section), so a list item after a list item joins the list when the slice is parsed;
//! * `replace_section` replaces a heading's section (the heading too, when the new Markdown starts
//!   with a heading; otherwise the heading is kept);
//! * `append` adds blocks after the last block;
//! * `replace_all` is a block-level three-way merge from the caller's base version.
//!
//! The new slice is parsed and **reconciled** with the old blocks (`reconcile`): identical blocks
//! are untouched, changed blocks are edited in place (so a person's concurrent typing in the same
//! paragraph survives), text blocks are diffed character by character with inline atoms as
//! tokens (`inline`), and only unpaired blocks are deleted or inserted.
//!
//! Every changed top-level block is recorded for revert ([`BlockRecord`], see [`crate::revert`]).

// `OpProblem` is a rich, cold-path value that is returned to agents; boxing it in every internal
// signature would only add noise.
#![allow(clippy::result_large_err)]

mod inline;
mod merge;
mod reconcile;
mod resolve;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yrs::{Doc, ReadTxn, Transact, XmlFragmentRef};

use crate::canonicalize::canonicalize;
use crate::model::{Node, YId};
use crate::parse::{parse, resolve_placeholders};
use crate::project::{BlockInfo, BlockKey, project};
use crate::serialize::{SerializeOptions, serialize};
use crate::yjs::{FIELD, fork, read_doc};

pub(crate) use reconcile::{Cx, Level, Recorder, Trio, reconcile_list, reconcile_pair};

/// The most operations in one call.
pub const MAX_OPS: usize = 20;
/// The most bytes of Markdown in one operation (`too_large`).
pub const MAX_MARKDOWN_BYTES: usize = 200 * 1024;

/// One operation of `notes.edit` (ADR-0034 "Operations"), in the tool's JSON shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    /// Replace the one occurrence of `old` in the canonical Markdown.
    StrReplace {
        /// The text to replace (id markers are ignored).
        old: String,
        /// The replacement.
        new: String,
    },
    /// Insert Markdown after a block (its public id) or at the end of a heading's section (the
    /// heading's text).
    Insert {
        /// A block id or the text of a heading.
        after: String,
        /// The Markdown to insert.
        markdown: String,
    },
    /// Replace the section of a heading.
    ReplaceSection {
        /// The heading's text or its block id.
        heading: String,
        /// The new Markdown of the section.
        markdown: String,
    },
    /// Add blocks at the end of the page.
    Append {
        /// The Markdown to add.
        markdown: String,
    },
    /// Replace the page by a three-way merge from the version the agent read.
    ReplaceAll {
        /// The agent's whole page.
        markdown: String,
        /// The version the agent read (the caller uses it to look up [`OpsContext::base`]).
        base_version: u64,
    },
}

impl Op {
    /// The operation's name as in the tool's JSON.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Op::StrReplace { .. } => "str_replace",
            Op::Insert { .. } => "insert",
            Op::ReplaceSection { .. } => "replace_section",
            Op::Append { .. } => "append",
            Op::ReplaceAll { .. } => "replace_all",
        }
    }

    fn sizes(&self) -> Vec<usize> {
        match self {
            Op::StrReplace { old, new } => vec![old.len(), new.len()],
            Op::Insert { markdown, .. }
            | Op::ReplaceSection { markdown, .. }
            | Op::Append { markdown }
            | Op::ReplaceAll { markdown, .. } => vec![markdown.len()],
        }
    }
}

/// What the engine needs to know about the caller's base version (`replace_all`, id hints).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    /// The canonical Markdown of the base version.
    pub markdown: String,
    /// The block index of the base version (from [`project`]), keyed by Yjs identity.
    pub block_index: BTreeMap<BlockKey, BlockInfo>,
}

/// The context of one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpsContext {
    /// The agent's Yjs client id: the fork uses it, so the whole change is attributed to it.
    pub client_id: u64,
    /// The projection history of the caller's base version, when it is still known.
    pub base: Option<Base>,
    /// Whether a person changed the page in the last 60 seconds (`replace_all` is refused).
    pub people_active: bool,
}

/// The error codes of an operation (ADR-0034 "Error codes").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpProblemCode {
    /// `old`, a heading or a block id was not found.
    NotFound,
    /// `old` occurs more than once (or a heading or id is not unique).
    Ambiguous,
    /// `replace_all` met a concurrent change, or is refused, or the base is gone.
    Conflict,
    /// The operation changes content that cannot be shown in Markdown.
    ReadOnlyBlock,
    /// The Markdown of one operation is above 200 KB, or the call has too many operations.
    TooLarge,
    /// The result needs a new inline atom inside an existing text run.
    UnsupportedInline,
}

/// A line of the page with some context, for `ambiguous`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Occurrence {
    /// The 1-based line.
    pub line: u32,
    /// The text of the line.
    pub context: String,
}

/// An entry of the outline returned with `not_found`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineItem {
    /// The heading's block id.
    pub id: Option<String>,
    /// The heading level.
    pub level: u8,
    /// The heading text.
    pub text: String,
}

/// Why one operation failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpProblem {
    /// The index of the operation in the call.
    pub index: usize,
    /// The code.
    pub code: OpProblemCode,
    /// A message an agent can act on.
    pub message: String,
    /// The 1-based line the problem is about, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// For `not_found`: the closest text of the page (it succeeds when used as `old`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closest: Option<String>,
    /// For `ambiguous`: every occurrence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub occurrences: Vec<Occurrence>,
    /// For `conflict`: the current Markdown of the sections concerned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_markdown: Option<String>,
    /// For a `not_found` target: the page's outline.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outline: Vec<OutlineItem>,
}

impl OpProblem {
    pub(crate) fn new(code: OpProblemCode, message: impl Into<String>) -> Self {
        Self {
            index: 0,
            code,
            message: message.into(),
            line: None,
            closest: None,
            occurrences: Vec::new(),
            current_markdown: None,
            outline: Vec::new(),
        }
    }
}

/// How much a call changed, counted in blocks of any depth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Summary {
    /// Blocks edited in place.
    pub changed: usize,
    /// Blocks inserted (a nested block counts with its container once).
    pub inserted: usize,
    /// Blocks deleted (likewise).
    pub deleted: usize,
}

/// The kind of a [`BlockRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    /// The block was edited.
    Changed,
    /// The block was deleted.
    Deleted,
    /// The block was inserted.
    Inserted,
}

/// What a call did to one top-level block, keyed by the block's Yjs identity (public ids are only
/// hints and may be duplicated). Revert ([`crate::revert::revert`]) reads these.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockRecord {
    /// The Yjs identity of the top-level block (for `inserted`: of the new block).
    pub yid: YId,
    /// What happened.
    pub kind: RecordKind,
    /// For `deleted`: the Yjs identity of the former previous top-level sibling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<YId>,
    /// For `changed` and `deleted`: the block before the call, as stored (ProseMirror JSON).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Node>,
    /// For `changed` and `inserted`: the hash of the block after the call ([`block_hash`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_hash: Option<String>,
}

/// The result of [`apply_ops`].
#[derive(Debug, Clone, PartialEq)]
pub struct OpsOutcome {
    /// The Yjs update carrying the change; empty when nothing changed.
    pub update: Vec<u8>,
    /// How much changed.
    pub summary: Summary,
    /// The Markdown, after the call, of the top-level blocks that were changed or inserted.
    pub changed_markdown: String,
    /// One record per changed, deleted or inserted top-level block, in document order.
    pub records: Vec<BlockRecord>,
}

/// The hash of a block's content (ProseMirror JSON, Yjs identities excluded): the first 16 hex
/// characters of its SHA-256. A record's `after_hash` and the revert check use it.
#[must_use]
pub fn block_hash(block: &Node) -> String {
    let json = serde_json::to_string(block).unwrap_or_default();
    Sha256::digest(json.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

// ---------------------------------------------------------------- snapshot

/// The state of the fork between two operations.
pub(crate) struct Snapshot {
    /// The document as read from Yjs (with Yjs identities).
    pub live: Node,
    /// `canonicalize(live)`; same shape as `live`.
    pub canon: Node,
    /// The canonical Markdown without id markers.
    pub markdown: String,
    /// The byte range of each top-level block in `markdown`.
    pub tops: Vec<Range<usize>>,
    /// For each canonical top-level block, the live blocks it stands for.
    pub groups: Vec<Group>,
    /// For each live top-level block, its canonical block (`None` for a skipped empty paragraph).
    pub live_to_canon: Vec<Option<usize>>,
    /// Every block with an id.
    pub index: Vec<(BlockKey, BlockInfo)>,
    /// The headings.
    pub outline: Vec<OutlineItem>,
}

/// The live top-level blocks that make one canonical block.
pub(crate) struct Group {
    /// Indexes among the live top-level blocks.
    pub live: Range<usize>,
    /// Whether the group has the shape of its canonical form (a single block of the same
    /// structure); only such a group can be edited.
    pub ok: bool,
}

fn is_empty_paragraph(n: &Node) -> bool {
    n.r#type == "paragraph" && n.content.is_empty()
}

fn is_list(n: &Node) -> bool {
    matches!(n.r#type.as_str(), "bulletList" | "orderedList" | "taskList")
}

impl Snapshot {
    pub(crate) fn top_nodes(&self) -> &[Node] {
        &self.canon.content
    }

    /// The 1-based line of a byte offset of the Markdown.
    pub(crate) fn line_of(&self, at: usize) -> u32 {
        let at = at.min(self.markdown.len());
        let n = self.markdown.as_bytes()[..at]
            .iter()
            .filter(|b| **b == b'\n')
            .count();
        u32::try_from(n + 1).unwrap_or(u32::MAX)
    }

    /// The Markdown of the top-level blocks `first..last`.
    pub(crate) fn slice(&self, first: usize, last: usize) -> &str {
        if first >= last || last > self.tops.len() {
            return "";
        }
        &self.markdown[self.tops[first].start..self.tops[last - 1].end]
    }
}

/// Whether `canon` has the structure of `live` (the same blocks, children counts and types;
/// inline content of text blocks is not compared).
fn same_shape(live: &Node, canon: &Node) -> bool {
    if live.r#type != canon.r#type {
        return false;
    }
    let text_block = crate::schema::node_spec(&live.r#type)
        .is_some_and(|s| matches!(s.content, "inline*" | "text*"));
    if text_block {
        return true;
    }
    live.content.len() == canon.content.len()
        && live
            .content
            .iter()
            .zip(&canon.content)
            .all(|(a, b)| same_shape(a, b))
}

pub(crate) fn snapshot(doc: &Doc) -> Result<Snapshot, OpProblem> {
    let live = read_doc(doc);
    let not_canonical = || {
        OpProblem::new(
            OpProblemCode::Conflict,
            "the page's structure cannot be matched to its canonical form; open it in the editor first",
        )
    };
    let empty_page = live.content.iter().all(is_empty_paragraph);
    if empty_page {
        return Ok(Snapshot {
            canon: Node::with_content("doc", Vec::new()),
            live_to_canon: vec![None; live.content.len()],
            live,
            markdown: String::new(),
            tops: Vec::new(),
            groups: Vec::new(),
            index: Vec::new(),
            outline: Vec::new(),
        });
    }
    let canon = canonicalize(&live);
    // group the live blocks per canonical block: empty paragraphs are skipped, adjacent lists
    // that canonicalize into one form one group, every other block stands alone
    let mut groups: Vec<Group> = Vec::new();
    let mut live_to_canon = vec![None; live.content.len()];
    let (mut i, mut j) = (0, 0);
    while i < live.content.len() {
        let b = &live.content[i];
        if is_empty_paragraph(b) {
            i += 1;
            continue;
        }
        let c = canon.content.get(j).ok_or_else(not_canonical)?;
        let mut end = i + 1;
        if is_list(b) && c.r#type == b.r#type && c.content.len() > b.content.len() {
            let mut items = b.content.len();
            while end < live.content.len()
                && live.content[end].r#type == b.r#type
                && items < c.content.len()
            {
                items += live.content[end].content.len();
                end += 1;
            }
        }
        let ok = end == i + 1 && same_shape(b, c);
        for slot in &mut live_to_canon[i..end] {
            *slot = Some(j);
        }
        groups.push(Group { live: i..end, ok });
        j += 1;
        i = end;
    }
    if j != canon.content.len() {
        return Err(not_canonical());
    }
    let rendered = serialize(&canon, &SerializeOptions::default());
    let tops: Vec<Range<usize>> = rendered
        .blocks
        .iter()
        .filter(|b| b.path.len() == 1)
        .map(|b| b.range.clone())
        .collect();
    if tops.len() != canon.content.len() {
        return Err(OpProblem::new(
            OpProblemCode::Conflict,
            "the page's Markdown does not map to its blocks; open it in the editor first",
        ));
    }
    let projection = project(&live);
    let outline = projection
        .outline
        .iter()
        .map(|o| OutlineItem {
            id: o.id.clone(),
            level: o.level,
            text: o.text.clone(),
        })
        .collect();
    Ok(Snapshot {
        live,
        canon,
        markdown: rendered.markdown,
        tops,
        groups,
        live_to_canon,
        index: projection.block_index.into_iter().collect(),
        outline,
    })
}

// ---------------------------------------------------------------- edits

/// Where the new blocks of an edit come from.
pub(crate) enum Source {
    /// A slice of Markdown: the new text, and the old slice it was made from (for the reparse
    /// that decides which old blocks the edit did not touch).
    Markdown { old_md: String, new_md: String },
    /// Blocks already built (the three-way merge).
    Blocks(Vec<Node>),
}

/// "Replace the top-level blocks `first..last` by these blocks."
pub(crate) struct Edit {
    pub first: usize,
    pub last: usize,
    pub source: Source,
    /// The 1-based line where the edit starts.
    pub line: u32,
}

pub(crate) fn parse_blocks(markdown: &str) -> Vec<Node> {
    if markdown.trim().is_empty() {
        return Vec::new();
    }
    parse(markdown).content
}

fn collect_ids(node: &Node, ids: &mut BTreeSet<String>) {
    if let Some(id) = node.id() {
        ids.insert(id.to_owned());
    }
    for c in &node.content {
        collect_ids(c, ids);
    }
}

/// Gives every block without an id a fresh one, unique in the page.
pub(crate) fn assign_ids(node: &mut Node, taken: &mut BTreeSet<String>) {
    if crate::schema::node_spec(&node.r#type).is_some_and(crate::schema::NodeSpec::has_id)
        && node.id().is_none()
    {
        let id = loop {
            let candidate = crate::project::new_block_id();
            if taken.insert(candidate.clone()) {
                break candidate;
            }
        };
        node.attrs
            .insert("id".to_owned(), serde_json::Value::from(id));
    }
    for c in &mut node.content {
        assign_ids(c, taken);
    }
}

struct Engine {
    work: Doc,
    fragment: XmlFragmentRef,
    cx: Cx,
}

impl Engine {
    fn run(&mut self, op: &Op, ctx: &OpsContext) -> Result<(), OpProblem> {
        let snap = snapshot(&self.work)?;
        let edit = match op {
            Op::StrReplace { old, new } => resolve::str_replace(&snap, old, new)?,
            Op::Insert { after, markdown } => resolve::insert(&snap, ctx, after, markdown)?,
            Op::ReplaceSection { heading, markdown } => {
                resolve::replace_section(&snap, ctx, heading, markdown)?
            }
            Op::Append { markdown } => resolve::append(&snap, markdown),
            Op::ReplaceAll { markdown, .. } => merge::replace_all(&snap, ctx, markdown)?,
        };
        let Some(edit) = edit else { return Ok(()) };
        self.apply_edit(&snap, edit, op)
    }

    fn apply_edit(&mut self, snap: &Snapshot, edit: Edit, op: &Op) -> Result<(), OpProblem> {
        for g in edit.first..edit.last {
            if !snap.groups[g].ok {
                let node = &snap.canon.content[g];
                let name = node.id().map_or_else(
                    || format!("the {} block", node.r#type),
                    |id| format!("the {} block `{id}`", node.r#type),
                );
                let mut p = OpProblem::new(
                    OpProblemCode::Conflict,
                    format!(
                        "{name} is not in canonical form (for example adjacent lists of one kind \
                         or a ragged table), so it cannot be edited here; edit it in the editor"
                    ),
                );
                p.line = Some(snap.line_of(snap.tops[g].start));
                return Err(p);
            }
        }
        // the live blocks of the range: canonical blocks, and the empty paragraphs between them,
        // which are pinned (never deleted or changed)
        let live_first = if edit.first < edit.last {
            snap.groups[edit.first].live.start
        } else if edit.first == 0 {
            0
        } else {
            snap.groups[edit.first - 1].live.end
        };
        let live_last = if edit.first < edit.last {
            snap.groups[edit.last - 1].live.end
        } else {
            live_first
        };
        let canon_old = &snap.top_nodes()[edit.first..edit.last];
        let mut old: Vec<Node> = Vec::new();
        let mut pinned: Vec<bool> = Vec::new();
        for li in live_first..live_last {
            match snap.live_to_canon[li] {
                Some(c) => {
                    old.push(snap.canon.content[c].clone());
                    pinned.push(false);
                }
                None => {
                    old.push(snap.live.content[li].clone());
                    pinned.push(true);
                }
            }
        }
        let (mut new, ref_canon) = match edit.source {
            Source::Markdown { old_md, new_md } => {
                let mut parsed = Node::with_content("doc", parse_blocks(&new_md));
                let missing = resolve_placeholders(&mut parsed, &snap.canon);
                if !missing.is_empty() {
                    return Err(OpProblem::new(
                        OpProblemCode::ReadOnlyBlock,
                        "the new Markdown drops or changes a placeholder comment \
                         (`<!-- harness:block … -->` or `<!-- harness:inline … -->`) for content \
                         that cannot be shown in Markdown; keep those lines as they are",
                    ));
                }
                let mut reparsed = Node::with_content("doc", parse_blocks(&old_md));
                let _ = resolve_placeholders(&mut reparsed, &snap.canon);
                let reference =
                    if !canon_old.is_empty() && reparsed.content.len() == canon_old.len() {
                        reparsed.content
                    } else {
                        canon_old.to_vec()
                    };
                (parsed.content, reference)
            }
            Source::Blocks(blocks) => (blocks, canon_old.to_vec()),
        };
        let mut refs: Vec<Node> = Vec::new();
        let mut k = 0;
        for (n, p) in old.iter().zip(&pinned) {
            if *p {
                refs.push(n.clone());
            } else {
                refs.push(ref_canon[k].clone());
                k += 1;
            }
        }
        let ref_old = refs;
        let old = &old[..];
        let mut taken = BTreeSet::new();
        collect_ids(&snap.canon, &mut taken);
        for n in &mut new {
            assign_ids(n, &mut taken);
        }
        self.cx.set_top(snap);
        let first = u32::try_from(live_first).unwrap_or(u32::MAX);
        let result = {
            let mut txn = self.work.transact_mut();
            reconcile_list(
                &mut self.cx,
                &mut txn,
                &self.fragment,
                &Level {
                    base: first,
                    old,
                    reference: &ref_old,
                    new: &new,
                    pinned: &pinned,
                    depth: 0,
                },
            )
        };
        result.map_err(|mut p| {
            if p.line.is_none() {
                p.line = Some(edit.line);
            }
            p.message = format!(
                "{} (operation `{}`, near line {})",
                p.message,
                op.name(),
                edit.line
            );
            p
        })
    }
}

fn too_large(index: usize, what: &str, size: usize) -> OpProblem {
    let mut p = OpProblem::new(
        OpProblemCode::TooLarge,
        format!(
            "{what} is {size} bytes; at most {MAX_MARKDOWN_BYTES} bytes of Markdown are accepted \
             per operation"
        ),
    );
    p.index = index;
    p
}

/// Applies `ops` in order to a fork of `doc` made with `ctx.client_id`.
///
/// `doc` is not modified; on success the caller applies [`OpsOutcome::update`] to the live
/// document. At most [`MAX_OPS`] operations are accepted and each may carry at most
/// [`MAX_MARKDOWN_BYTES`] of Markdown.
///
/// # Errors
/// Returns the problem of the first operation that fails (the whole call is rejected and nothing
/// is applied), or the size problems of the call.
pub fn apply_ops(doc: &Doc, ops: &[Op], ctx: &OpsContext) -> Result<OpsOutcome, Vec<OpProblem>> {
    if ops.len() > MAX_OPS {
        return Err(vec![OpProblem::new(
            OpProblemCode::TooLarge,
            format!(
                "a call takes at most {MAX_OPS} operations, got {}",
                ops.len()
            ),
        )]);
    }
    let sizes: Vec<OpProblem> = ops
        .iter()
        .enumerate()
        .flat_map(|(i, op)| {
            op.sizes()
                .into_iter()
                .filter(|s| *s > MAX_MARKDOWN_BYTES)
                .map(move |s| too_large(i, "the Markdown of the operation", s))
        })
        .collect();
    if !sizes.is_empty() {
        return Err(sizes);
    }
    let internal = |e: &dyn std::fmt::Display| {
        vec![OpProblem::new(
            OpProblemCode::Conflict,
            format!("the page cannot be loaded: {e}"),
        )]
    };
    let work = fork(doc, Some(ctx.client_id)).map_err(|e| internal(&e))?;
    let fragment = work.get_or_insert_xml_fragment(FIELD);
    let before = work.transact().state_vector();
    let first = snapshot(&work).map_err(|p| vec![p])?;
    let recorder = Recorder::new(&first);
    let mut engine = Engine {
        work,
        fragment,
        cx: Cx::new(recorder),
    };
    for (i, op) in ops.iter().enumerate() {
        engine.run(op, ctx).map_err(|mut p| {
            p.index = i;
            vec![p]
        })?;
    }
    let changed = engine.cx.muts > 0;
    let update = if changed {
        engine.work.transact().encode_diff_v1(&before)
    } else {
        Vec::new()
    };
    let last = snapshot(&engine.work).map_err(|p| vec![p])?;
    let records = engine.cx.rec.finish(&last);
    let mut seen = HashMap::new();
    for (i, n) in last.live.content.iter().enumerate() {
        if let Some(y) = n.yid {
            seen.insert(y, i);
        }
    }
    let mut parts: Vec<(usize, &str)> = records
        .iter()
        .filter(|r| r.kind != RecordKind::Deleted)
        .filter_map(|r| seen.get(&r.yid).copied())
        .filter_map(|i| last.live_to_canon[i])
        .map(|i| (i, last.slice(i, i + 1)))
        .collect();
    parts.sort_by_key(|(i, _)| *i);
    let mut changed_markdown = parts
        .iter()
        .map(|(_, s)| *s)
        .collect::<Vec<_>>()
        .join("\n\n");
    if !changed_markdown.is_empty() {
        changed_markdown.push('\n');
    }
    Ok(OpsOutcome {
        update,
        summary: engine.cx.stats,
        changed_markdown,
        records,
    })
}
