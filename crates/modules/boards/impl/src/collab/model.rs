//! The Yjs document of a board (ADR-0101 section 2, format v1) as the leader reads and writes
//! it: `meta` (a map) and `items` (a map of item maps). Everything here is pure document code with
//! no database: reading items into the flat form, applying [`ItemOp`]s in one transaction, the
//! limits and the normalizer.
//!
//! Item keys: `t`, `g` (the atomic `[x, y, w, h, r, p]`), `z`, `lock`, `pr`, `by`, `ts`, `up`,
//! `was` (plain values), `s`, `d`, `c` (nested maps of plain values) and `tx` (the text fragment).
//! Unknown keys are plain values and survive every operation.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};
use wrapt_boards_api::{
    BoardItem, Endpoint, Geometry, ITEM_TYPES, MAX_DOC_BYTES, MAX_FRAMES, MAX_ITEMS, MAX_TEXT_CHARS,
};
use wrapt_doc_format::yjs;
use yrs::{
    Any, Doc, Map as _, MapPrelim, MapRef, Out, ReadTxn, Transact, TransactionMut,
    XmlFragmentPrelim, XmlFragmentRef,
};

use crate::docs::{DocsError, ItemOp};

use super::text;

/// The root map of the items.
pub(crate) const ITEMS: &str = "items";
/// The root map of the document settings.
pub(crate) const META: &str = "meta";
/// The format version written to `meta.v`.
pub(crate) const FORMAT_V: i64 = 1;

/// The key of a connector's label inside its `c` map: a text fragment in the document.
const LABEL: &str = "lb";

/// Item types that carry a `tx` fragment from creation.
const TEXT_TYPES: &[&str] = &["sticky", "text", "shape", "card"];

// ---------------------------------------------------------------- JSON <-> Any

pub(crate) fn json_to_any(value: &Value) -> Any {
    Any::from_json(&value.to_string()).unwrap_or(Any::Null)
}

pub(crate) fn any_to_json(any: &Any) -> Value {
    let mut buf = String::new();
    any.to_json(&mut buf);
    serde_json::from_str(&buf).unwrap_or(Value::Null)
}

// ---------------------------------------------------------------- creating and reading

/// A new, empty board document: `meta {v: 1, bg: 'dots'}` and an empty `items` map.
#[cfg(test)]
#[must_use]
pub(crate) fn new_board_doc(client: Option<u64>) -> Doc {
    let doc = yjs::new_doc(client);
    {
        let meta = doc.get_or_insert_map(META);
        let items = doc.get_or_insert_map(ITEMS);
        let _ = items;
        let mut txn = doc.transact_mut();
        meta.insert(&mut txn, "v", Any::from(FORMAT_V));
        meta.insert(&mut txn, "bg", Any::from("dots"));
    }
    doc
}

/// A nested map as plain JSON. The connector label `lb` is a text fragment in the browser's
/// document; here it reads as its Markdown, the portable form of the label.
fn map_json<T: ReadTxn>(txn: &T, map: &MapRef) -> Value {
    let mut out = Map::new();
    for (key, value) in map.iter(txn) {
        match value {
            Out::Any(any) => {
                out.insert(key.to_owned(), any_to_json(&any));
            }
            Out::YXmlFragment(fragment) if key == LABEL => {
                out.insert(
                    key.to_owned(),
                    Value::String(text::fragment_markdown(txn, &fragment)),
                );
            }
            _ => {}
        }
    }
    Value::Object(out)
}

/// The atomic form of one item map, as `BoardItem::from_atomic` reads it.
fn atomic<T: ReadTxn>(txn: &T, item: &MapRef) -> Map<String, Value> {
    let mut out = Map::new();
    for (key, value) in item.iter(txn) {
        match value {
            Out::Any(any) => {
                out.insert(key.to_owned(), any_to_json(&any));
            }
            Out::YMap(sub) => {
                out.insert(key.to_owned(), map_json(txn, &sub));
            }
            Out::YXmlFragment(fragment) if key == "tx" => {
                out.insert(
                    "tx".to_owned(),
                    Value::String(text::fragment_markdown(txn, &fragment)),
                );
            }
            _ => {}
        }
    }
    out
}

/// Every well-formed item of the document, in id order. A malformed entry is skipped and
/// logged (never its contents).
#[must_use]
pub(crate) fn read_items(doc: &Doc) -> Vec<BoardItem> {
    let items = doc.get_or_insert_map(ITEMS);
    let txn = doc.transact();
    let mut out = Vec::new();
    for (id, value) in items.iter(&txn) {
        let Out::YMap(item) = value else { continue };
        match BoardItem::from_atomic(id, &atomic(&txn, &item)) {
            Ok(item) => out.push(item),
            Err(error) => tracing::warn!(item = %id, %error, "a malformed board item was skipped"),
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// How many items and frames the document holds.
#[must_use]
pub(crate) fn counts(doc: &Doc) -> (usize, usize) {
    let items = doc.get_or_insert_map(ITEMS);
    let txn = doc.transact();
    let mut frames = 0;
    let mut total = 0;
    for (_, value) in items.iter(&txn) {
        total += 1;
        if let Out::YMap(item) = value
            && matches!(item.get(&txn, "t"), Some(Out::Any(Any::String(t))) if &*t == "frame")
        {
            frames += 1;
        }
    }
    (total, frames)
}

/// The size of the whole state.
#[must_use]
pub(crate) fn state_len(doc: &Doc) -> usize {
    yjs::encode_state(doc).len()
}

// ---------------------------------------------------------------- limits

/// Checks the limits of ADR-0101 section 2 for `ops` against a document with `items` items and
/// `frames` frames (before the ops); `removed` and `removed_frames` count what the ops delete.
///
/// # Errors
/// [`DocsError::Limit`] naming the limit.
pub(crate) fn check_limits(doc: &Doc, ops: &[ItemOp]) -> Result<(), DocsError> {
    let (items, frames) = counts(doc);
    let (mut add, mut add_frames, mut gone) = (0_usize, 0_usize, 0_usize);
    let existing = doc.get_or_insert_map(ITEMS);
    let txn = doc.transact();
    let mut removed_frames = 0;
    for op in ops {
        match op {
            ItemOp::Add(item) => {
                add += 1;
                if item.t == "frame" {
                    add_frames += 1;
                }
                text_limit(&item.id, item.text.as_deref())?;
                text_limit(&item.id, item.c.as_ref().and_then(|c| c.lb.as_deref()))?;
            }
            ItemOp::Set { id, set, .. } => {
                if let Some(Value::String(t)) = set.get("text") {
                    text_limit(id, Some(t))?;
                }
            }
            ItemOp::Remove(id) => {
                if let Some(Out::YMap(item)) = existing.get(&txn, id) {
                    gone += 1;
                    if matches!(item.get(&txn, "t"), Some(Out::Any(Any::String(t))) if &*t == "frame")
                    {
                        removed_frames += 1;
                    }
                }
            }
        }
    }
    if items + add - gone.min(items + add) > MAX_ITEMS {
        return Err(DocsError::Limit(format!(
            "A board holds at most {MAX_ITEMS} items."
        )));
    }
    if frames + add_frames - removed_frames.min(frames + add_frames) > MAX_FRAMES {
        return Err(DocsError::Limit(format!(
            "A board holds at most {MAX_FRAMES} frames."
        )));
    }
    Ok(())
}

fn text_limit(id: &str, text: Option<&str>) -> Result<(), DocsError> {
    if let Some(text) = text {
        let doc = text::markdown_to_doc(text);
        if text::plain_len(&doc) > MAX_TEXT_CHARS {
            return Err(DocsError::Limit(format!(
                "The text of item {id} is longer than {MAX_TEXT_CHARS} characters."
            )));
        }
    }
    Ok(())
}

/// The plain length of every text of the document that the limit covers: the text of an item
/// (`tx`) and the label of a connector (`c.lb`), by item id and key.
fn text_lengths(doc: &Doc) -> BTreeMap<(String, &'static str), usize> {
    let map = doc.get_or_insert_map(ITEMS);
    let txn = doc.transact();
    let mut out = BTreeMap::new();
    for (id, value) in map.iter(&txn) {
        let Out::YMap(item) = value else { continue };
        if let Some(Out::YXmlFragment(fragment)) = item.get(&txn, "tx") {
            out.insert(
                (id.to_owned(), "tx"),
                text::plain_len(&yjs::read(&txn, &fragment)),
            );
        }
        if let Some(Out::YMap(c)) = item.get(&txn, "c")
            && let Some(Out::YXmlFragment(fragment)) = c.get(&txn, LABEL)
        {
            out.insert(
                (id.to_owned(), LABEL),
                text::plain_len(&yjs::read(&txn, &fragment)),
            );
        }
    }
    out
}

/// Checks a client update, as the merged `candidate` of the `live` document, against the limits
/// of ADR-0101 section 2 (items, frames, the text of one item or connector label). It refuses
/// only what the update makes worse: a document that is already over a limit still accepts the
/// changes that shrink it.
///
/// # Errors
/// The name of the limit (never content).
pub(crate) fn check_candidate(live: &Doc, candidate: &Doc) -> Result<(), String> {
    let ((items, frames), (live_items, live_frames)) = (counts(candidate), counts(live));
    if items > MAX_ITEMS && items > live_items {
        return Err(format!("more than {MAX_ITEMS} items"));
    }
    if frames > MAX_FRAMES && frames > live_frames {
        return Err(format!("more than {MAX_FRAMES} frames"));
    }
    let live_lengths = text_lengths(live);
    for (key, len) in text_lengths(candidate) {
        if len > MAX_TEXT_CHARS && len > live_lengths.get(&key).copied().unwrap_or(0) {
            return Err(format!(
                "an item's text is longer than {MAX_TEXT_CHARS} characters"
            ));
        }
    }
    Ok(())
}

/// Whether the document is over the hard size limit (read-only).
pub(crate) fn too_large(doc: &Doc) -> bool {
    state_len(doc) >= MAX_DOC_BYTES
}

// ---------------------------------------------------------------- writing

fn set_any(txn: &mut TransactionMut, map: &MapRef, key: &str, value: &Value) {
    map.insert(txn, key, json_to_any(value));
}

fn fresh_map(txn: &mut TransactionMut, parent: &MapRef, key: &str) -> MapRef {
    parent.insert(
        txn,
        key,
        MapPrelim::from_iter(std::iter::empty::<(String, Any)>()),
    )
}

fn ensure_map(txn: &mut TransactionMut, parent: &MapRef, key: &str) -> MapRef {
    match parent.get(txn, key) {
        Some(Out::YMap(map)) => map,
        _ => fresh_map(txn, parent, key),
    }
}

fn ensure_fragment(txn: &mut TransactionMut, parent: &MapRef, key: &str) -> XmlFragmentRef {
    match parent.get(txn, key) {
        Some(Out::YXmlFragment(fragment)) => fragment,
        _ => parent.insert(txn, key, XmlFragmentPrelim::default()),
    }
}

/// Makes the nested map equal to `wanted`, writing only the keys that differ so that a concurrent
/// edit of another key survives.
fn sync_map(txn: &mut TransactionMut, map: &MapRef, wanted: &Map<String, Value>) {
    let current: BTreeMap<String, Value> = map
        .iter(txn)
        .filter_map(|(k, v)| match v {
            Out::Any(any) => Some((k.to_owned(), any_to_json(&any))),
            _ => None,
        })
        .collect();
    for key in current.keys() {
        if !wanted.contains_key(key) {
            map.remove(txn, key);
        }
    }
    for (key, value) in wanted {
        if current.get(key) != Some(value) {
            set_any(txn, map, key, value);
        }
    }
}

/// Makes the connector label of `c` equal to `wanted` (Markdown): a text fragment, rewritten only
/// when the text differs, and dropped when the label is gone or empty.
fn sync_label(txn: &mut TransactionMut, c: &MapRef, wanted: Option<&Value>) {
    match wanted.and_then(Value::as_str).filter(|md| !md.is_empty()) {
        Some(md) => {
            let fragment = ensure_fragment(txn, c, LABEL);
            if text::fragment_markdown(txn, &fragment) != md {
                text::set_fragment(txn, &fragment, md);
            }
        }
        None => {
            if c.get(txn, LABEL).is_some() {
                c.remove(txn, LABEL);
            }
        }
    }
}

fn add_item(txn: &mut TransactionMut, items: &MapRef, item: &BoardItem) {
    let atomic = item.to_atomic();
    let map: MapRef = items.insert(
        txn,
        item.id.as_str(),
        MapPrelim::from_iter(std::iter::empty::<(String, Any)>()),
    );
    for (key, value) in &atomic {
        match key.as_str() {
            "s" | "d" | "c" => {
                let sub = fresh_map(txn, &map, key);
                if let Value::Object(entries) = value {
                    for (k, v) in entries {
                        if key == "c" && k == LABEL {
                            // The label is a text fragment, as the web engine reads it.
                            if let Value::String(md) = v
                                && !md.is_empty()
                            {
                                let fragment = ensure_fragment(txn, &sub, LABEL);
                                text::set_fragment(txn, &fragment, md);
                            }
                        } else {
                            set_any(txn, &sub, k, v);
                        }
                    }
                }
            }
            "tx" => {}
            _ => set_any(txn, &map, key, value),
        }
    }
    // The style and data maps always exist, as the engine creates them.
    for key in ["s", "d"] {
        if !atomic.contains_key(key) {
            fresh_map(txn, &map, key);
        }
    }
    if TEXT_TYPES.contains(&item.t.as_str()) {
        let fragment = ensure_fragment(txn, &map, "tx");
        if let Some(md) = item.text.as_deref().filter(|t| !t.is_empty()) {
            text::set_fragment(txn, &fragment, md);
        }
    }
}

fn current_geometry(txn: &TransactionMut, item: &MapRef) -> Geometry {
    match item.get(txn, "g") {
        Some(Out::Any(any)) => Geometry::from_atomic(&any_to_json(&any)).unwrap_or_default(),
        _ => Geometry::default(),
    }
}

const GEOMETRY_KEYS: &[&str] = &["x", "y", "w", "h", "r", "p"];

fn set_item(
    txn: &mut TransactionMut,
    item: &MapRef,
    set: &Map<String, Value>,
    unset: &[String],
    splice: bool,
) {
    // Geometry is one atomic value: any of its flat keys rewrites the whole array.
    if GEOMETRY_KEYS
        .iter()
        .any(|k| set.contains_key(*k) || unset.iter().any(|u| u == k))
    {
        let mut g = current_geometry(txn, item);
        for key in unset {
            match key.as_str() {
                "x" => g.x = 0.0,
                "y" => g.y = 0.0,
                "w" => g.w = 0.0,
                "h" => g.h = 0.0,
                "r" => g.r = 0.0,
                "p" => g.p = None,
                _ => {}
            }
        }
        for (key, value) in set {
            match key.as_str() {
                "x" => g.x = value.as_f64().unwrap_or(g.x),
                "y" => g.y = value.as_f64().unwrap_or(g.y),
                "w" => g.w = value.as_f64().unwrap_or(g.w),
                "h" => g.h = value.as_f64().unwrap_or(g.h),
                "r" => g.r = value.as_f64().unwrap_or(g.r),
                "p" => g.p = value.as_str().map(str::to_owned),
                _ => {}
            }
        }
        set_any(txn, item, "g", &g.to_atomic());
    }
    for key in unset {
        match key.as_str() {
            k if GEOMETRY_KEYS.contains(&k) => {}
            "text" => {
                let fragment = ensure_fragment(txn, item, "tx");
                if splice {
                    text::patch_fragment(txn, &fragment, "");
                } else {
                    text::set_fragment(txn, &fragment, "");
                }
            }
            "s" | "d" => {
                let map = ensure_map(txn, item, key);
                sync_map(txn, &map, &Map::new());
            }
            // `t` is never dropped.
            "t" | "id" => {}
            other => {
                item.remove(txn, other);
            }
        }
    }
    for (key, value) in set {
        match key.as_str() {
            k if GEOMETRY_KEYS.contains(&k) => {}
            "text" => {
                if let Value::String(md) = value {
                    let fragment = ensure_fragment(txn, item, "tx");
                    let current = text::fragment_markdown(txn, &fragment);
                    if &current != md {
                        if splice {
                            text::patch_fragment(txn, &fragment, md);
                        } else {
                            text::set_fragment(txn, &fragment, md);
                        }
                    }
                }
            }
            "c" => {
                if let Value::Object(entries) = value {
                    let map = ensure_map(txn, item, key);
                    let mut rest = entries.clone();
                    let label = rest.remove(LABEL);
                    sync_map(txn, &map, &rest);
                    sync_label(txn, &map, label.as_ref());
                }
            }
            "s" | "d" => {
                if let Value::Object(entries) = value {
                    let map = ensure_map(txn, item, key);
                    sync_map(txn, &map, entries);
                }
            }
            "id" => {}
            "lock" => {
                if value.as_bool() == Some(true) {
                    set_any(txn, item, "lock", value);
                } else {
                    item.remove(txn, "lock");
                }
            }
            other => set_any(txn, item, other, value),
        }
    }
}

// ---- world geometry and the delete helper (board-engine `delete.ts`)

#[derive(Debug, Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    r: f64,
}

fn world_rect(items: &BTreeMap<String, BoardItem>, id: &str) -> Option<Rect> {
    let item = items.get(id)?;
    let parent = item.p.as_deref().and_then(|p| items.get(p));
    // A missing parent is repaired by the normalizer; until then the numbers read as world ones.
    Some(match parent {
        Some(parent) => Rect {
            x: parent.x + item.x,
            y: parent.y + item.y,
            w: item.w,
            h: item.h,
            r: item.r,
        },
        None => Rect {
            x: item.x,
            y: item.y,
            w: item.w,
            h: item.h,
            r: item.r,
        },
    })
}

fn centre(rect: Rect) -> (f64, f64) {
    (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0)
}

fn rotate(point: (f64, f64), about: (f64, f64), degrees: f64) -> (f64, f64) {
    if degrees == 0.0 {
        return point;
    }
    let angle = degrees.to_radians();
    let (sin, cos) = angle.sin_cos();
    let (dx, dy) = (point.0 - about.0, point.1 - about.1);
    (about.0 + dx * cos - dy * sin, about.1 + dx * sin + dy * cos)
}

fn facing_side(rect: Rect, toward: (f64, f64)) -> char {
    let c = centre(rect);
    let (dx, dy) = (toward.0 - c.0, toward.1 - c.1);
    let nx = if rect.w > 0.0 {
        dx.abs() / rect.w
    } else {
        dx.abs()
    };
    let ny = if rect.h > 0.0 {
        dy.abs() / rect.h
    } else {
        dy.abs()
    };
    if nx >= ny {
        if dx >= 0.0 { 'r' } else { 'l' }
    } else if dy >= 0.0 {
        'b'
    } else {
        't'
    }
}

fn side_point(rect: Rect, side: char, o: f64) -> (f64, f64) {
    match side {
        't' => (rect.x + o * rect.w, rect.y),
        'b' => (rect.x + o * rect.w, rect.y + rect.h),
        'l' => (rect.x, rect.y + o * rect.h),
        _ => (rect.x + rect.w, rect.y + o * rect.h),
    }
}

/// The world point a connector end occupies on an item (`anchorPoint` of the engine).
fn anchor_point(rect: Rect, side: &str, offset: f64, toward: Option<(f64, f64)>) -> (f64, f64) {
    let o = offset.clamp(0.0, 1.0);
    let point = if side == "auto" || side.is_empty() {
        toward.map_or_else(
            || centre(rect),
            |t| side_point(rect, facing_side(rect, t), 0.5),
        )
    } else {
        side_point(rect, side.chars().next().unwrap_or('r'), o)
    };
    rotate(point, centre(rect), rect.r)
}

fn end_of(item: &BoardItem, key: char) -> Option<&Endpoint> {
    let c = item.c.as_ref()?;
    Some(if key == 'a' { &c.a } else { &c.b })
}

fn other_end_point(
    other: Option<&Endpoint>,
    items: &BTreeMap<String, BoardItem>,
) -> Option<(f64, f64)> {
    let other = other?;
    match &other.i {
        None => other.x.zip(other.y),
        Some(i) => match world_rect(items, i) {
            Some(rect) => Some(centre(rect)),
            None => other.pt.map(|p| (p[0], p[1])),
        },
    }
}

fn free_end(point: (f64, f64), was: Option<&Endpoint>) -> Value {
    let mut end = serde_json::json!({"x": point.0, "y": point.1});
    if let Some(was) = was
        && let Some(i) = &was.i
    {
        end["was"] = serde_json::json!({
            "i": i,
            "s": was.s.clone().unwrap_or_else(|| "auto".to_owned()),
            "o": was.o.unwrap_or(0.5),
        });
    }
    end
}

/// Deletes items in the same transaction as the repairs it implies (ADR-0101 section 2): every
/// connector end attached to a deleted item becomes a free `{x, y}` at the point it occupied,
/// keeping the attachment as `was`; the children of a deleted frame that are not deleted
/// themselves keep their world position and become roots.
fn remove_items(txn: &mut TransactionMut, items_map: &MapRef, doomed: &BTreeSet<String>) {
    if doomed.is_empty() {
        return;
    }
    let all: BTreeMap<String, BoardItem> = {
        let mut out = BTreeMap::new();
        for (id, value) in items_map.iter(txn) {
            if let Out::YMap(item) = value
                && let Ok(item) = BoardItem::from_atomic(id, &atomic(txn, &item))
            {
                out.insert(id.to_owned(), item);
            }
        }
        out
    };
    let rects: BTreeMap<&str, Rect> = doomed
        .iter()
        .filter_map(|id| world_rect(&all, id).map(|r| (id.as_str(), r)))
        .collect();
    let kept_children: Vec<(String, Rect)> = all
        .values()
        .filter(|item| {
            !doomed.contains(&item.id)
                && item.p.as_deref().is_some_and(|p| {
                    doomed.contains(p) && all.get(p).is_some_and(|f| f.t == "frame")
                })
        })
        .filter_map(|item| world_rect(&all, &item.id).map(|r| (item.id.clone(), r)))
        .collect();
    for connector in all.values() {
        if connector.t != "connector" || doomed.contains(&connector.id) {
            continue;
        }
        let Some(Out::YMap(item)) = items_map.get(txn, connector.id.as_str()) else {
            continue;
        };
        let Some(Out::YMap(c)) = item.get(txn, "c") else {
            continue;
        };
        for key in ['a', 'b'] {
            let (Some(end), other) = (
                end_of(connector, key),
                end_of(connector, if key == 'a' { 'b' } else { 'a' }),
            ) else {
                continue;
            };
            let Some(attached) = end.i.as_deref() else {
                continue;
            };
            let Some(rect) = rects.get(attached) else {
                continue;
            };
            let point = anchor_point(
                *rect,
                end.s.as_deref().unwrap_or("auto"),
                end.o.unwrap_or(0.5),
                other_end_point(other, &all),
            );
            set_any(txn, &c, &key.to_string(), &free_end(point, Some(end)));
        }
    }
    for (id, rect) in kept_children {
        if let Some(Out::YMap(item)) = items_map.get(txn, id.as_str()) {
            let g = Geometry {
                x: rect.x,
                y: rect.y,
                w: rect.w,
                h: rect.h,
                r: rect.r,
                p: None,
            };
            set_any(txn, &item, "g", &g.to_atomic());
        }
    }
    for id in doomed {
        items_map.remove(txn, id.as_str());
    }
}

/// Applies `ops` to `doc` in one transaction. The caller checked the limits.
///
/// # Errors
/// [`DocsError::Invalid`] for a duplicate id, an id outside the grammar or an unknown type;
/// nothing is written then.
pub(crate) fn apply_ops(doc: &Doc, ops: &[ItemOp]) -> Result<(), DocsError> {
    apply_ops_with(doc, ops, &Mode::default())
}

/// How [`apply_ops_with`] writes.
#[derive(Debug, Clone, Default)]
pub(crate) struct Mode {
    /// Edit text with an identity-preserving splice ([`text::patch_fragment`]) instead of
    /// replacing it, so a person's concurrent typing in the same text survives (agent writes).
    pub(crate) splice_text: bool,
    /// The origin of the Yjs transaction (`agent` for agent writes), for observers.
    pub(crate) origin: Option<&'static str>,
}

/// [`apply_ops`] with a write [`Mode`]: all operations are one Yjs transaction.
pub(crate) fn apply_ops_with(doc: &Doc, ops: &[ItemOp], mode: &Mode) -> Result<(), DocsError> {
    // Validate first: one transaction applies entirely or not at all.
    check_ops(doc, ops)?;
    write_ops(doc, ops, mode);
    Ok(())
}

/// [`apply_ops`] for a private copy of the document, with a Yjs transaction for every operation
/// so that none of them is large. The removals go together, last, as in [`apply_ops`].
pub(crate) fn apply_ops_one_by_one(doc: &Doc, ops: &[ItemOp]) -> Result<(), DocsError> {
    check_ops(doc, ops)?;
    let (removals, changes): (Vec<ItemOp>, Vec<ItemOp>) = ops
        .iter()
        .cloned()
        .partition(|op| matches!(op, ItemOp::Remove(_)));
    for change in &changes {
        write_ops(doc, std::slice::from_ref(change), &Mode::default());
    }
    write_ops(doc, &removals, &Mode::default());
    Ok(())
}

/// Refuses operations that cannot all be applied.
fn check_ops(doc: &Doc, ops: &[ItemOp]) -> Result<(), DocsError> {
    let items = doc.get_or_insert_map(ITEMS);
    let txn = doc.transact();
    let mut known: BTreeSet<String> = items.keys(&txn).map(str::to_owned).collect();
    for op in ops {
        match op {
            ItemOp::Add(item) => {
                if !wrapt_boards_api::is_item_id(&item.id) {
                    return Err(DocsError::Invalid(format!("bad item id {}", item.id)));
                }
                if !ITEM_TYPES.contains(&item.t.as_str()) {
                    return Err(DocsError::Invalid(format!("unknown item type {}", item.t)));
                }
                if !known.insert(item.id.clone()) {
                    return Err(DocsError::Invalid(format!("duplicate item id {}", item.id)));
                }
            }
            ItemOp::Remove(id) => {
                known.remove(id);
            }
            ItemOp::Set { .. } => {}
        }
    }
    Ok(())
}

/// Writes operations that [`check_ops`] let through, in one Yjs transaction.
fn write_ops(doc: &Doc, ops: &[ItemOp], mode: &Mode) {
    let items = doc.get_or_insert_map(ITEMS);
    let mut txn = match mode.origin {
        Some(origin) => doc.transact_mut_with(origin),
        None => doc.transact_mut(),
    };
    let mut doomed = BTreeSet::new();
    for op in ops {
        match op {
            ItemOp::Add(item) => add_item(&mut txn, &items, item),
            ItemOp::Set { id, set, unset } => {
                if let Some(Out::YMap(item)) = items.get(&txn, id.as_str()) {
                    set_item(&mut txn, &item, set, unset, mode.splice_text);
                }
            }
            ItemOp::Remove(id) => {
                doomed.insert(id.clone());
            }
        }
    }
    remove_items(&mut txn, &items, &doomed);
}

// ---------------------------------------------------------------- the normalizer

enum Repair {
    /// Write the format version into `meta`.
    Meta,
    /// Re-attach a free end whose `was` item exists again.
    Reattach {
        item: String,
        key: char,
        value: Value,
    },
    /// Free a dangling end at its `pt`.
    Free {
        item: String,
        key: char,
        value: Value,
    },
    /// Make an orphan a root item.
    Orphan { item: String, g: Value },
}

/// The deterministic repairs of ADR-0101 section 2, computed from the merged document only and
/// written in one transaction. Idempotent: a repaired board is left alone. Returns whether
/// anything was written.
///
/// 1. A connector end attached to a missing item becomes a free end at its `pt` hint (at 0, 0
///    without one); the old attachment is kept as `was`.
/// 2. A child whose parent frame is missing becomes a root item: `g[5] = null`, numbers kept.
/// 3. A free end whose `was` item exists again is attached again.
/// 4. A document without `meta.v` gets `v = 1` (the first load of a new board).
pub(crate) fn normalize(doc: &Doc) -> bool {
    let items_map = doc.get_or_insert_map(ITEMS);
    let meta = doc.get_or_insert_map(META);
    let repairs = {
        let txn = doc.transact();
        let mut ids: Vec<String> = items_map.keys(&txn).map(str::to_owned).collect();
        ids.sort();
        let mut repairs = Vec::new();
        if !matches!(meta.get(&txn, "v"), Some(Out::Any(_))) {
            repairs.push(Repair::Meta);
        }
        for id in &ids {
            let Some(Out::YMap(item)) = items_map.get(&txn, id.as_str()) else {
                continue;
            };
            if let Some(Out::Any(any)) = item.get(&txn, "g")
                && let Ok(g) = Geometry::from_atomic(&any_to_json(&any))
                && let Some(parent) = &g.p
                && ids.binary_search(parent).is_err()
            {
                let mut root = g.clone();
                root.p = None;
                repairs.push(Repair::Orphan {
                    item: id.clone(),
                    g: root.to_atomic(),
                });
            }
            let Some(Out::YMap(c)) = item.get(&txn, "c") else {
                continue;
            };
            for key in ['a', 'b'] {
                let Some(Out::Any(any)) = c.get(&txn, &key.to_string()) else {
                    continue;
                };
                let Ok(end) = serde_json::from_value::<Endpoint>(any_to_json(&any)) else {
                    continue;
                };
                if let Some(target) = &end.i {
                    if ids.binary_search(target).is_err() {
                        let [x, y] = end.pt.unwrap_or([0.0, 0.0]);
                        repairs.push(Repair::Free {
                            item: id.clone(),
                            key,
                            value: free_end((x, y), Some(&end)),
                        });
                    }
                } else if let Some(was) = &end.was
                    && let Some(was_item) = was.get("i").and_then(Value::as_str)
                    && ids.binary_search(&was_item.to_owned()).is_ok()
                {
                    repairs.push(Repair::Reattach {
                        item: id.clone(),
                        key,
                        value: serde_json::json!({
                            "i": was_item,
                            "s": was.get("s").cloned().unwrap_or(Value::from("auto")),
                            "o": was.get("o").cloned().unwrap_or(Value::from(0.5)),
                            "pt": [end.x.unwrap_or(0.0), end.y.unwrap_or(0.0)],
                        }),
                    });
                }
            }
        }
        repairs
    };
    if repairs.is_empty() {
        return false;
    }
    let mut txn = doc.transact_mut();
    for repair in repairs {
        match repair {
            Repair::Meta => {
                meta.insert(&mut txn, "v", Any::from(FORMAT_V));
            }
            Repair::Reattach { item, key, value } | Repair::Free { item, key, value } => {
                if let Some(Out::YMap(item)) = items_map.get(&txn, item.as_str())
                    && let Some(Out::YMap(c)) = item.get(&txn, "c")
                {
                    set_any(&mut txn, &c, &key.to_string(), &value);
                }
            }
            Repair::Orphan { item, g } => {
                if let Some(Out::YMap(item)) = items_map.get(&txn, item.as_str()) {
                    set_any(&mut txn, &item, "g", &g);
                }
            }
        }
    }
    true
}
