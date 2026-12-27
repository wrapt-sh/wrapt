//! Editing the inline content of a paired text block in place (plan D12 step 3).
//!
//! The old content is read from the Yjs children of the block (runs of `XmlText` and inline atom
//! elements between them); the new content comes from the parsed Markdown. Both become token
//! sequences (one token per character, one per atom) that are diffed; retained characters stay,
//! the Markdown-expressible marks of retained characters are brought in line with `format`,
//! deleted and inserted characters become `XmlText` deletes and inserts at UTF-16 offsets, and an
//! atom replaced by an atom of the same type keeps its element.
//!
//! Hunks are applied from the end of the block to its start, so the offsets read at the start stay
//! valid. An atom is only inserted where no existing text run has to be split: splitting would give
//! the text after the atom new CRDT identities and could resurrect text a person deletes at the
//! same time. Such an operation fails with `unsupported_inline`.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use serde_json::{Map, Value};
use yrs::types::Attrs;
use yrs::types::xml::XmlOut;
use yrs::{
    Any, Out, Text, TransactionMut, Xml, XmlElementRef, XmlFragment, XmlTextPrelim, XmlTextRef,
};

use super::reconcile::{Cx, EXPRESSIBLE_MARKS, read_only, round_trips};
use super::{OpProblem, OpProblemCode};
use crate::model::{Mark, Node};
use crate::schema;
use crate::yjs::{
    any_to_value, insert_element, mark_keys, mark_name, utf16_len, value_to_any,
    with_defaults_shallow,
};

#[derive(Debug, Clone)]
struct OldMark {
    key: String,
    name: String,
    attrs: Map<String, Value>,
}

enum Old {
    Char {
        ch: char,
        child: u32,
        off: u32,
        w: u32,
        marks: Rc<Vec<OldMark>>,
    },
    Atom {
        child: u32,
        tag: String,
        attrs: Map<String, Value>,
        key: String,
        unknown: bool,
    },
}

enum New {
    Char { ch: char, marks: Rc<Vec<Mark>> },
    Atom { node: Node, key: String },
}

fn atom_key(node: &Node, all: bool) -> String {
    if matches!(
        node.r#type.as_str(),
        "harness:inline_placeholder" | "workplace:inline_placeholder"
    ) {
        return format!("ph:{}", node.str_attr("type").unwrap_or(""));
    }
    if schema::node_spec(&node.r#type).is_none() {
        return format!("ph:{}", node.r#type);
    }
    let filled = with_defaults_shallow(node);
    let names = super::reconcile::expressible_attrs(&filled.r#type);
    let attrs: Map<String, Value> = filled
        .attrs
        .iter()
        .filter(|(k, v)| !v.is_null() && (all || names.contains(&k.as_str())))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    format!("{}:{}", filled.r#type, Value::Object(attrs))
}

fn scan_old(txn: &TransactionMut, el: &XmlElementRef, all: bool) -> Vec<Old> {
    let children: Vec<XmlOut> = el.children(txn).collect();
    let mut out = Vec::new();
    for (ci, child) in children.iter().enumerate() {
        let child_idx = u32::try_from(ci).unwrap_or(u32::MAX);
        match child {
            XmlOut::Text(t) => {
                let mut off = 0u32;
                for d in t.diff(txn, |_| ()) {
                    let Out::Any(Any::String(s)) = &d.insert else {
                        continue;
                    };
                    let marks: Vec<OldMark> = d
                        .attributes
                        .as_ref()
                        .map(|a| {
                            a.iter()
                                .map(|(k, v)| OldMark {
                                    key: k.to_string(),
                                    name: mark_name(k).to_owned(),
                                    attrs: match any_to_value(v) {
                                        Value::Object(m) => m,
                                        _ => Map::new(),
                                    },
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let marks = Rc::new(marks);
                    for ch in s.chars() {
                        let w = u32::try_from(ch.len_utf16()).unwrap_or(1);
                        out.push(Old::Char {
                            ch,
                            child: child_idx,
                            off,
                            w,
                            marks: Rc::clone(&marks),
                        });
                        off += w;
                    }
                }
            }
            XmlOut::Element(e) => {
                let mut attrs = Map::new();
                for (name, value) in e.attributes(txn) {
                    if let Out::Any(any) = value {
                        let v = any_to_value(&any);
                        if !v.is_null() {
                            attrs.insert(name.to_owned(), v);
                        }
                    }
                }
                let tag = e.tag().to_string();
                let node = Node {
                    r#type: tag.clone(),
                    attrs: attrs.clone(),
                    ..Node::default()
                };
                out.push(Old::Atom {
                    child: child_idx,
                    unknown: schema::node_spec(&tag).is_none(),
                    key: atom_key(&node, all),
                    tag,
                    attrs,
                });
            }
            XmlOut::Fragment(_) => {}
        }
    }
    out
}

fn new_tokens(content: &[Node], all: bool) -> Vec<New> {
    let mut out = Vec::new();
    for n in content {
        if n.r#type == "text" {
            let marks = Rc::new(n.marks.clone());
            for ch in n.text.as_deref().unwrap_or("").chars() {
                out.push(New::Char {
                    ch,
                    marks: Rc::clone(&marks),
                });
            }
        } else {
            out.push(New::Atom {
                key: atom_key(n, all),
                node: n.clone(),
            });
        }
    }
    out
}

enum Seg {
    Eq {
        o: usize,
        n: usize,
        len: usize,
    },
    Rep {
        o0: usize,
        o1: usize,
        n0: usize,
        n1: usize,
    },
    Pair {
        o: usize,
        n: usize,
    },
}

/// Private-use characters standing for atoms, chosen so that no real character collides.
fn encode(old: &[Old], new: &[New]) -> (String, String) {
    let mut used: BTreeSet<char> = BTreeSet::new();
    for t in old {
        if let Old::Char { ch, .. } = t {
            used.insert(*ch);
        }
    }
    for t in new {
        if let New::Char { ch, .. } = t {
            used.insert(*ch);
        }
    }
    let mut next = 0xF0000u32;
    let mut codes: BTreeMap<String, char> = BTreeMap::new();
    let mut code_for = |key: &str| -> char {
        if let Some(c) = codes.get(key) {
            return *c;
        }
        let c = loop {
            let candidate = char::from_u32(next).unwrap_or('\u{fffd}');
            next += 1;
            if !used.contains(&candidate) {
                break candidate;
            }
        };
        codes.insert(key.to_owned(), c);
        c
    };
    let a: String = old
        .iter()
        .map(|t| match t {
            Old::Char { ch, .. } => *ch,
            Old::Atom { key, .. } => code_for(key),
        })
        .collect();
    let b: String = new
        .iter()
        .map(|t| match t {
            New::Char { ch, .. } => *ch,
            New::Atom { key, .. } => code_for(key),
        })
        .collect();
    (a, b)
}

fn segments(old: &[Old], new: &[New]) -> Vec<Seg> {
    let (a, b) = encode(old, new);
    let mut segs = Vec::new();
    let (mut oi, mut ni) = (0usize, 0usize);
    let mut rep: Option<(usize, usize)> = None;
    for chunk in dissimilar::diff(&a, &b) {
        match chunk {
            dissimilar::Chunk::Equal(s) => {
                if let Some((o0, n0)) = rep.take() {
                    segs.push(Seg::Rep {
                        o0,
                        o1: oi,
                        n0,
                        n1: ni,
                    });
                }
                let len = s.chars().count();
                segs.push(Seg::Eq { o: oi, n: ni, len });
                oi += len;
                ni += len;
            }
            dissimilar::Chunk::Delete(s) => {
                rep.get_or_insert((oi, ni));
                oi += s.chars().count();
            }
            dissimilar::Chunk::Insert(s) => {
                rep.get_or_insert((oi, ni));
                ni += s.chars().count();
            }
        }
    }
    if let Some((o0, n0)) = rep {
        segs.push(Seg::Rep {
            o0,
            o1: oi,
            n0,
            n1: ni,
        });
    }
    split_pairs(segs, old, new)
}

/// In a replaced stretch, atoms of the same type in the same order are replaced in place.
fn split_pairs(segs: Vec<Seg>, old: &[Old], new: &[New]) -> Vec<Seg> {
    let mut out = Vec::new();
    for seg in segs {
        let Seg::Rep { o0, o1, n0, n1 } = seg else {
            out.push(seg);
            continue;
        };
        let old_atoms: Vec<usize> = (o0..o1)
            .filter(|i| matches!(old[*i], Old::Atom { .. }))
            .collect();
        let new_atoms: Vec<usize> = (n0..n1)
            .filter(|i| matches!(new[*i], New::Atom { .. }))
            .collect();
        let pairable =
            old_atoms.len() == new_atoms.len() || (old_atoms.len() == 1 && new_atoms.len() == 1);
        let mut pairs = Vec::new();
        if pairable {
            for (&oa, &na) in old_atoms.iter().zip(&new_atoms) {
                if let (
                    Old::Atom {
                        tag,
                        unknown: false,
                        ..
                    },
                    New::Atom { node, .. },
                ) = (&old[oa], &new[na])
                    && *tag == node.r#type
                {
                    pairs.push((oa, na));
                }
            }
        }
        let (mut co, mut cn) = (o0, n0);
        for (oa, na) in pairs {
            if oa > co || na > cn {
                out.push(Seg::Rep {
                    o0: co,
                    o1: oa,
                    n0: cn,
                    n1: na,
                });
            }
            out.push(Seg::Pair { o: oa, n: na });
            co = oa + 1;
            cn = na + 1;
        }
        if co < o1 || cn < n1 {
            out.push(Seg::Rep {
                o0: co,
                o1,
                n0: cn,
                n1,
            });
        }
    }
    out
}

// ---------------------------------------------------------------- marks

type MarkChange = (String, Option<Map<String, Value>>);

fn mark_changes(old: &[OldMark], new: &[Mark], all: bool) -> Vec<MarkChange> {
    let mut names: BTreeSet<&str> = BTreeSet::new();
    if all {
        names.extend(old.iter().map(|m| m.name.as_str()));
        names.extend(new.iter().map(|m| m.r#type.as_str()));
    } else {
        names.extend(EXPRESSIBLE_MARKS.iter().copied());
    }
    let mut out = Vec::new();
    for name in names {
        let o = old.iter().find(|m| m.name == name);
        let n = new.iter().find(|m| m.r#type == name);
        match (o, n) {
            (None, None) => {}
            (None, Some(n)) => out.push((name.to_owned(), Some(n.attrs.clone()))),
            (Some(o), None) => out.push((o.key.clone(), None)),
            (Some(o), Some(n)) => {
                if all {
                    if o.attrs != n.attrs {
                        out.push((o.key.clone(), Some(n.attrs.clone())));
                    }
                } else if name == "link" && o.attrs.get("href") != n.attrs.get("href") {
                    let mut attrs = o.attrs.clone();
                    if let Some(href) = n.attrs.get("href") {
                        attrs.insert("href".to_owned(), href.clone());
                    }
                    out.push((o.key.clone(), Some(attrs)));
                }
            }
        }
    }
    out
}

fn attrs_of(key: &str, value: Option<&Map<String, Value>>) -> Attrs {
    let any = value.map_or(Any::Null, |m| value_to_any(&Value::Object(m.clone())));
    Attrs::from([(Arc::from(key), any)])
}

fn text_at(txn: &TransactionMut, el: &XmlElementRef, child: u32) -> Option<XmlTextRef> {
    match el.get(txn, child) {
        Some(XmlOut::Text(t)) => Some(t),
        _ => None,
    }
}

fn structure() -> OpProblem {
    OpProblem::new(
        OpProblemCode::Conflict,
        "the page changed under the operation (unexpected structure); re-read the page",
    )
}

/// Inserts `s` with exactly the marks `marks` at `off`.
fn put_chars(
    cx: &mut Cx,
    txn: &mut TransactionMut,
    text: &XmlTextRef,
    off: u32,
    s: &str,
    marks: &[Mark],
) {
    let keys = mark_keys(marks);
    let mut rows: Vec<(usize, String, &Mark)> = marks
        .iter()
        .zip(keys)
        .map(|(m, k)| (schema::mark_rank(&m.r#type), k, m))
        .collect();
    rows.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let mut rest = rows.into_iter();
    let first = rest
        .next()
        .map_or_else(Attrs::new, |(_, k, m)| attrs_of(&k, Some(&m.attrs)));
    text.insert_with_attributes(txn, off, s, first);
    cx.muts += 1;
    let len = utf16_len(s);
    for (_, k, m) in rest {
        text.format(txn, off, len, attrs_of(&k, Some(&m.attrs)));
    }
}

#[derive(Clone, Copy)]
enum Cur {
    /// Inside the text child `child`, at a UTF-16 offset strictly between its start and end.
    Interior { child: u32, off: u32 },
    /// Between children: before the child with this index.
    Boundary(u32),
}

fn locate(
    txn: &TransactionMut,
    el: &XmlElementRef,
    anchor: Option<&Old>,
) -> Result<Cur, OpProblem> {
    match anchor {
        None => Ok(Cur::Boundary(0)),
        Some(Old::Atom { child, .. }) => Ok(Cur::Boundary(child + 1)),
        Some(Old::Char { child, off, w, .. }) => {
            let t = text_at(txn, el, *child).ok_or_else(structure)?;
            if off + w < t.len(txn) {
                Ok(Cur::Interior {
                    child: *child,
                    off: off + w,
                })
            } else {
                Ok(Cur::Boundary(child + 1))
            }
        }
    }
}

enum Run<'a> {
    Chars(Vec<(String, Rc<Vec<Mark>>)>),
    Atom(&'a Node),
}

fn runs(new: &[New]) -> Vec<Run<'_>> {
    let mut out: Vec<Run<'_>> = Vec::new();
    for t in new {
        match t {
            New::Atom { node, .. } => out.push(Run::Atom(node)),
            New::Char { ch, marks } => {
                if let Some(Run::Chars(parts)) = out.last_mut() {
                    if let Some((s, m)) = parts.last_mut()
                        && **m == **marks
                    {
                        s.push(*ch);
                        continue;
                    }
                    parts.push((ch.to_string(), Rc::clone(marks)));
                } else {
                    out.push(Run::Chars(vec![(ch.to_string(), Rc::clone(marks))]));
                }
            }
        }
    }
    out
}

fn unsupported(node: &Node) -> OpProblem {
    let what = match node.r#type.as_str() {
        "entityRef" => "chip",
        "mention" => "mention",
        "hardBreak" => "line break",
        _ => "inline element",
    };
    OpProblem::new(
        OpProblemCode::UnsupportedInline,
        format!(
            "the result needs a new {what} inside existing text, which would split the text run \
             and could undo a concurrent edit; put the {what} at the start or end of the \
             paragraph, or in a new paragraph"
        ),
    )
}

fn insert_tokens(
    cx: &mut Cx,
    txn: &mut TransactionMut,
    el: &XmlElementRef,
    start: Cur,
    new: &[New],
) -> Result<(), OpProblem> {
    let runs = runs(new);
    if let (Cur::Interior { .. }, Some(Run::Atom(node))) =
        (start, runs.iter().find(|r| matches!(r, Run::Atom(_))))
    {
        return Err(unsupported(node));
    }
    let mut cur = start;
    let count = runs.len();
    for (ri, run) in runs.iter().enumerate() {
        match run {
            Run::Atom(node) => {
                let Cur::Boundary(idx) = cur else {
                    return Err(unsupported(node));
                };
                insert_element(txn, el, idx, node);
                cx.muts += 1;
                cur = Cur::Boundary(idx + 1);
            }
            Run::Chars(parts) => {
                for (s, marks) in parts {
                    match cur {
                        Cur::Interior { child, off } => {
                            let t = text_at(txn, el, child).ok_or_else(structure)?;
                            put_chars(cx, txn, &t, off, s, marks);
                            cur = Cur::Interior {
                                child,
                                off: off + utf16_len(s),
                            };
                        }
                        Cur::Boundary(idx) => {
                            let left = idx.checked_sub(1).and_then(|l| text_at(txn, el, l));
                            if let Some(t) = left {
                                let end = t.len(txn);
                                put_chars(cx, txn, &t, end, s, marks);
                            } else if ri + 1 == count
                                && let Some(t) = text_at(txn, el, idx)
                            {
                                put_chars(cx, txn, &t, 0, s, marks);
                                cur = Cur::Interior {
                                    child: idx,
                                    off: utf16_len(s),
                                };
                            } else {
                                let t = el.insert(txn, idx, XmlTextPrelim::new(String::new()));
                                put_chars(cx, txn, &t, 0, s, marks);
                                cur = Cur::Boundary(idx + 1);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn delete_tokens(
    cx: &mut Cx,
    txn: &mut TransactionMut,
    el: &XmlElementRef,
    old: &[Old],
    o0: usize,
    o1: usize,
) -> Result<(), OpProblem> {
    let mut i = o1;
    while i > o0 {
        i -= 1;
        match &old[i] {
            Old::Atom { child, .. } => {
                el.remove(txn, *child);
                cx.muts += 1;
            }
            Old::Char { child, off, w, .. } => {
                let end = off + w;
                let mut start = *off;
                while i > o0 {
                    if let Old::Char {
                        child: c2, off: o2, ..
                    } = &old[i - 1]
                        && c2 == child
                    {
                        start = *o2;
                        i -= 1;
                    } else {
                        break;
                    }
                }
                let t = text_at(txn, el, *child).ok_or_else(structure)?;
                t.remove_range(txn, start, end - start);
                cx.muts += 1;
            }
        }
    }
    Ok(())
}

fn set_atom_attrs(
    cx: &mut Cx,
    txn: &mut TransactionMut,
    el: &XmlElementRef,
    child: u32,
    old_attrs: &Map<String, Value>,
    new: &Node,
) -> Result<(), OpProblem> {
    let Some(XmlOut::Element(atom)) = el.get(txn, child) else {
        return Err(structure());
    };
    let new = with_defaults_shallow(new);
    for (k, v) in &new.attrs {
        if v.is_null() || k == "ychange" {
            continue;
        }
        if old_attrs.get(k) != Some(v) {
            atom.insert_attribute(txn, k.as_str(), value_to_any(v));
            cx.muts += 1;
        }
    }
    if let Some(spec) = schema::node_spec(&new.r#type) {
        for a in spec.attrs {
            if old_attrs.contains_key(a.name) && new.attrs.get(a.name).is_none_or(Value::is_null) {
                atom.remove_attribute(txn, &a.name);
                cx.muts += 1;
            }
        }
    }
    Ok(())
}

fn format_retained(
    cx: &mut Cx,
    txn: &mut TransactionMut,
    el: &XmlElementRef,
    old: &[Old],
    new: &[New],
    seg: (usize, usize, usize),
) -> Result<(), OpProblem> {
    let (o, n, len) = seg;
    // runs of retained characters in one text child with the same mark changes
    let mut group: Option<(u32, u32, u32, Vec<MarkChange>)> = None;
    let flush = |cx: &mut Cx,
                 txn: &mut TransactionMut,
                 g: Option<(u32, u32, u32, Vec<MarkChange>)>|
     -> Result<(), OpProblem> {
        if let Some((child, start, glen, changes)) = g {
            let t = text_at(txn, el, child).ok_or_else(structure)?;
            for (key, value) in changes {
                t.format(txn, start, glen, attrs_of(&key, value.as_ref()));
                cx.muts += 1;
            }
        }
        Ok(())
    };
    for k in 0..len {
        let (
            Old::Char {
                child,
                off,
                w,
                marks: om,
                ..
            },
            New::Char { marks: nm, .. },
        ) = (&old[o + k], &new[n + k])
        else {
            flush(cx, txn, group.take())?;
            continue;
        };
        let changes = mark_changes(om, nm, cx.all);
        if changes.is_empty() {
            flush(cx, txn, group.take())?;
            continue;
        }
        match &mut group {
            Some((gc, gs, gl, gch)) if *gc == *child && *gs + *gl == *off && *gch == changes => {
                *gl += w;
            }
            _ => {
                flush(cx, txn, group.take())?;
                group = Some((*child, *off, *w, changes));
            }
        }
    }
    flush(cx, txn, group.take())
}

/// Edits the text block `el` (whose canonical form is `old`) so that it reads as `new`.
pub(crate) fn diff_text_block(
    cx: &mut Cx,
    txn: &mut TransactionMut,
    el: &XmlElementRef,
    old_block: &Node,
    new_block: &Node,
) -> Result<(), OpProblem> {
    let all = cx.all;
    let old = scan_old(txn, el, all);
    let new = new_tokens(&new_block.content, all);
    let segs = segments(&old, &new);
    // refuse before touching anything
    for seg in &segs {
        if let Seg::Rep { o0, o1, n0, n1 } = seg {
            if (*o0..*o1).any(|i| matches!(old[i], Old::Atom { unknown: true, .. })) {
                return Err(read_only(
                    "the operation would delete content inside this text that cannot be shown in \
                     Markdown (a `<!-- harness:inline … -->` placeholder); leave it as it is",
                ));
            }
            if (*n0..*n1).any(|i| matches!(&new[i], New::Atom { node, .. } if matches!(node.r#type.as_str(), "harness:inline_placeholder" | "workplace:inline_placeholder"))) {
                return Err(read_only(
                    "a `<!-- harness:inline … -->` placeholder in the new Markdown has nothing \
                     to stand for",
                ));
            }
        }
    }
    let marks_on = all || round_trips(old_block);
    for seg in segs.into_iter().rev() {
        match seg {
            Seg::Eq { o, n, len } => {
                if marks_on {
                    format_retained(cx, txn, el, &old, &new, (o, n, len))?;
                }
            }
            Seg::Pair { o, n } => {
                if let (Old::Atom { child, attrs, .. }, New::Atom { node, .. }) = (&old[o], &new[n])
                {
                    set_atom_attrs(cx, txn, el, *child, attrs, node)?;
                }
            }
            Seg::Rep { o0, o1, n0, n1 } => {
                let has_new = n0 < n1;
                let anchor = o0.checked_sub(1).map(|i| &old[i]);
                delete_tokens(cx, txn, el, &old, o0, o1)?;
                if has_new {
                    let cur = locate(txn, el, anchor)?;
                    insert_tokens(cx, txn, el, cur, &new[n0..n1])?;
                }
            }
        }
    }
    Ok(())
}
