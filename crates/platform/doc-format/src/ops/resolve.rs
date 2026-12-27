//! Turning an operation into "replace the top-level blocks `first..last` by this Markdown".

use super::{Edit, Occurrence, OpProblem, OpProblemCode, OpsContext, Snapshot, Source};
use crate::model::Node;
use crate::project::{BlockInfo, BlockKey};

/// `<!-- id:… -->` lines an agent copied from a read with block ids.
fn strip_id_lines(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let t = line.trim();
        if t.starts_with("<!-- id:") && t.ends_with("-->") {
            continue;
        }
        out.push_str(line);
    }
    out
}

fn context_of(snap: &Snapshot, at: usize) -> Occurrence {
    let md = &snap.markdown;
    let start = md[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = md[at..].find('\n').map_or(md.len(), |i| at + i);
    let line = &md[start..end];
    let mut context: String = line.chars().take(160).collect();
    if line.chars().count() > 160 {
        context.push('…');
    }
    Occurrence {
        line: snap.line_of(at),
        context,
    }
}

fn occurrences(md: &str, needle: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = md[from..].find(needle) {
        out.push(from + i);
        let step = md[from + i..].chars().next().map_or(1, char::len_utf8);
        from += i + step;
    }
    out
}

/// The line range (as byte ranges) of every window of `n` consecutive lines.
fn windows(md: &str, n: usize) -> Vec<(usize, usize)> {
    let mut starts = Vec::new();
    let mut at = 0;
    for line in md.split_inclusive('\n') {
        starts.push((at, at + line.trim_end_matches('\n').len()));
        at += line.len();
    }
    if starts.len() < n || n == 0 {
        return Vec::new();
    }
    (0..=starts.len() - n)
        .map(|i| (starts[i].0, starts[i + n - 1].1))
        .collect()
}

fn word_overlap(words: &[&str], text: &str) -> usize {
    words.iter().filter(|w| text.contains(**w)).count()
}

/// The text of the page closest to `needle` by edit distance, one that is unique in the page so
/// that it succeeds when used as `old`.
fn closest(snap: &Snapshot, needle: &str) -> Option<(String, u32)> {
    let md = &snap.markdown;
    if md.is_empty() {
        return None;
    }
    let want = needle.trim_end_matches('\n');
    let n = want.split('\n').count();
    let words: Vec<&str> = want.split_whitespace().collect();
    let mut candidates: Vec<(usize, usize)> = windows(md, n);
    if candidates.is_empty() {
        candidates = windows(md, 1);
    }
    // a cheap pre-ranking keeps the edit distance to a handful of candidates
    candidates.sort_by_key(|(a, b)| std::cmp::Reverse(word_overlap(&words, &md[*a..*b])));
    candidates.truncate(12);
    let mut scored: Vec<(f32, usize, usize)> = candidates
        .into_iter()
        .map(|(a, b)| {
            let ratio = similar::TextDiff::from_chars(want, &md[a..b]).ratio();
            (ratio, a, b)
        })
        .collect();
    scored.sort_by(|x, y| y.0.total_cmp(&x.0));
    for (_, a, b) in &scored {
        let text = &md[*a..*b];
        if !text.is_empty() && md.matches(text).count() == 1 {
            return Some((text.to_owned(), snap.line_of(*a)));
        }
    }
    scored
        .first()
        .map(|(_, a, b)| (md[*a..*b].to_owned(), snap.line_of(*a)))
}

fn heading_level(node: &Node) -> u8 {
    node.attrs
        .get("level")
        .and_then(serde_json::Value::as_u64)
        .map_or(1, |l| u8::try_from(l.clamp(1, 3)).unwrap_or(1))
}

fn inline_text(node: &Node, out: &mut String) {
    if let Some(t) = &node.text {
        out.push_str(t);
    }
    match node.r#type.as_str() {
        "entityRef" => out.push_str(
            node.str_attr("label")
                .or(node.str_attr("ref"))
                .unwrap_or(""),
        ),
        "mention" => {
            out.push('@');
            out.push_str(node.str_attr("handle").unwrap_or(""));
        }
        _ => {}
    }
    for c in &node.content {
        inline_text(c, out);
    }
}

fn heading_text(node: &Node) -> String {
    let mut s = String::new();
    inline_text(node, &mut s);
    s.trim().to_owned()
}

/// The top-level index range `[h, end)` of the section of the heading at `h`.
fn section_end(snap: &Snapshot, h: usize) -> usize {
    let level = heading_level(&snap.top_nodes()[h]);
    snap.top_nodes()[h + 1..]
        .iter()
        .position(|n| n.r#type == "heading" && heading_level(n) <= level)
        .map_or(snap.top_nodes().len(), |p| h + 1 + p)
}

fn not_found_target(snap: &Snapshot, what: &str) -> OpProblem {
    let mut p = OpProblem::new(
        OpProblemCode::NotFound,
        format!("no block or heading `{what}` in the page; the outline is attached"),
    );
    p.outline = snap.outline.clone();
    p
}

/// A resolved target: a top-level block, and whether it came from a heading's text.
struct Target {
    top: usize,
    heading_text: bool,
}

fn entries_with_id<'a>(snap: &'a Snapshot, id: &str) -> Vec<&'a BlockInfo> {
    snap.index
        .iter()
        .filter(|(_, i)| i.id.as_deref() == Some(id))
        .map(|(_, i)| i)
        .collect()
}

/// The current block that stands for a block of the base version: same Yjs identity, else the
/// same type and text hash nearest to where it was.
fn via_base(snap: &Snapshot, ctx: &OpsContext, id: &str) -> Option<usize> {
    let base = ctx.base.as_ref()?;
    for (key, info) in &base.block_index {
        if info.id.as_deref() != Some(id) {
            continue;
        }
        if let BlockKey::Yjs(_) = key
            && let Some((_, now)) = snap.index.iter().find(|(k, _)| k == key)
        {
            return now.path.first().map(|p| *p as usize);
        }
        let base_top = info.path.first().map_or(0, |p| *p as usize);
        let best = snap
            .index
            .iter()
            .filter(|(_, i)| i.node_type == info.node_type && i.text_hash == info.text_hash)
            .filter_map(|(_, i)| i.path.first().map(|p| *p as usize))
            .min_by_key(|t| t.abs_diff(base_top));
        if best.is_some() {
            return best;
        }
    }
    None
}

fn resolve_target(snap: &Snapshot, ctx: &OpsContext, what: &str) -> Result<Target, OpProblem> {
    let found = entries_with_id(snap, what);
    let in_base = ctx.base.as_ref().is_some_and(|b| {
        b.block_index
            .values()
            .any(|i| i.id.as_deref() == Some(what))
    });
    if found.len() == 1 {
        if let Some(top) = found[0].path.first() {
            return Ok(Target {
                top: *top as usize,
                heading_text: false,
            });
        }
    } else if !found.is_empty() || in_base {
        if let Some(top) = via_base(snap, ctx, what) {
            return Ok(Target {
                top,
                heading_text: false,
            });
        }
        if found.len() > 1 {
            let mut p = OpProblem::new(
                OpProblemCode::Ambiguous,
                format!(
                    "the block id `{what}` is used by several blocks and the base version does not tell which one is meant"
                ),
            );
            p.occurrences = found
                .iter()
                .filter_map(|i| i.path.first())
                .map(|t| {
                    let at = snap.tops[*t as usize].start;
                    context_of(snap, at)
                })
                .collect();
            return Err(p);
        }
        return Err(not_found_target(snap, what));
    }
    // a heading's text
    let wanted = what.trim().trim_start_matches('#').trim();
    let headings: Vec<usize> = snap
        .top_nodes()
        .iter()
        .enumerate()
        .filter(|(_, n)| n.r#type == "heading")
        .map(|(i, _)| i)
        .collect();
    let exact: Vec<usize> = headings
        .iter()
        .copied()
        .filter(|i| heading_text(&snap.top_nodes()[*i]) == wanted)
        .collect();
    let matches = if exact.is_empty() {
        headings
            .iter()
            .copied()
            .filter(|i| heading_text(&snap.top_nodes()[*i]).eq_ignore_ascii_case(wanted))
            .collect()
    } else {
        exact
    };
    match matches.len() {
        0 => Err(not_found_target(snap, what)),
        1 => Ok(Target {
            top: matches[0],
            heading_text: true,
        }),
        _ => {
            let mut p = OpProblem::new(
                OpProblemCode::Ambiguous,
                format!("several headings read `{wanted}`; use a block id"),
            );
            p.occurrences = matches
                .iter()
                .map(|t| context_of(snap, snap.tops[*t].start))
                .collect();
            Err(p)
        }
    }
}

pub(crate) fn str_replace(
    snap: &Snapshot,
    old: &str,
    new: &str,
) -> Result<Option<Edit>, OpProblem> {
    let (old, new) = (strip_id_lines(old), strip_id_lines(new));
    let md = &snap.markdown;
    if old.is_empty() {
        return Err(OpProblem::new(
            OpProblemCode::NotFound,
            "`old` is empty; give the text to replace",
        ));
    }
    let hits = occurrences(md, &old);
    match hits.len() {
        0 => {
            let mut p = OpProblem::new(
                OpProblemCode::NotFound,
                "`old` does not occur in the page's Markdown; the closest text is attached",
            );
            if let Some((text, line)) = closest(snap, &old) {
                p.closest = Some(text);
                p.line = Some(line);
            }
            Err(p)
        }
        1 => {
            if old == new {
                return Ok(None);
            }
            let (s, e) = (hits[0], hits[0] + old.len());
            let tops = &snap.tops;
            let first = tops.iter().position(|r| r.end > s);
            let last = tops.iter().rposition(|r| r.start < e);
            let (a, b) = match (first, last) {
                (Some(f), Some(l)) if f <= l => (f, l),
                (Some(f), Some(l)) => (l, f),
                (Some(i), None) | (None, Some(i)) => (i, i),
                (None, None) => (tops.len().saturating_sub(1), tops.len().saturating_sub(1)),
            };
            let slice_start = tops[a].start;
            let slice_end = tops[b].end;
            let (s2, e2) = (s.max(slice_start), e.min(slice_end));
            let new_md = format!("{}{}{}", &md[slice_start..s2], new, &md[e2..slice_end]);
            Ok(Some(Edit {
                first: a,
                last: b + 1,
                source: Source::Markdown {
                    old_md: md[slice_start..slice_end].to_owned(),
                    new_md,
                },
                line: snap.line_of(s),
            }))
        }
        _ => {
            let mut p = OpProblem::new(
                OpProblemCode::Ambiguous,
                format!(
                    "`old` occurs {} times; include more surrounding text to make it unique",
                    hits.len()
                ),
            );
            p.occurrences = hits.iter().map(|at| context_of(snap, *at)).collect();
            Err(p)
        }
    }
}

pub(crate) fn insert(
    snap: &Snapshot,
    ctx: &OpsContext,
    after: &str,
    markdown: &str,
) -> Result<Option<Edit>, OpProblem> {
    let markdown = strip_id_lines(markdown);
    let target = resolve_target(snap, ctx, after)?;
    if markdown.trim().is_empty() {
        return Ok(None);
    }
    let (first, last) = if target.heading_text {
        (target.top, section_end(snap, target.top))
    } else {
        (target.top, target.top + 1)
    };
    let old_md = snap.slice(first, last).to_owned();
    Ok(Some(Edit {
        first,
        last,
        line: snap.line_of(snap.tops[first].start),
        source: Source::Markdown {
            new_md: format!("{old_md}\n\n{}", markdown.trim_end_matches('\n')),
            old_md,
        },
    }))
}

pub(crate) fn replace_section(
    snap: &Snapshot,
    ctx: &OpsContext,
    heading: &str,
    markdown: &str,
) -> Result<Option<Edit>, OpProblem> {
    let markdown = strip_id_lines(markdown);
    let target = resolve_target(snap, ctx, heading)?;
    let h = target.top;
    if snap.top_nodes()[h].r#type != "heading" {
        return Err(not_found_target(snap, heading));
    }
    let end = section_end(snap, h);
    let starts_with_heading = crate::parse::parse(&markdown)
        .content
        .first()
        .is_some_and(|n| n.r#type == "heading");
    let first = if starts_with_heading { h } else { h + 1 };
    let old_md = snap.slice(first, end).to_owned();
    if old_md.trim_end() == markdown.trim_end() {
        return Ok(None);
    }
    let line = snap.line_of(snap.tops[h].start);
    Ok(Some(Edit {
        first,
        last: end,
        line,
        source: Source::Markdown {
            old_md,
            new_md: markdown,
        },
    }))
}

pub(crate) fn append(snap: &Snapshot, markdown: &str) -> Option<Edit> {
    let markdown = strip_id_lines(markdown);
    if markdown.trim().is_empty() {
        return None;
    }
    let n = snap.tops.len();
    Some(Edit {
        first: n,
        last: n,
        line: snap.line_of(snap.markdown.len()),
        source: Source::Markdown {
            old_md: String::new(),
            new_md: markdown,
        },
    })
}
