//! `replace_all`: a block-level three-way merge (ADR-0034). Changes from the base version to the
//! agent's Markdown are applied to the current document; a block that both sides changed is a
//! `conflict`.

use similar::{Algorithm, DiffTag, capture_diff_slices};

use super::reconcile::key;
use super::{Edit, OpProblem, OpProblemCode, OpsContext, Snapshot, Source, parse_blocks};
use crate::model::Node;
use crate::parse::resolve_placeholders;

/// Base block index → current block index for the blocks both versions have unchanged.
fn align(base: &[String], current: &[String]) -> Vec<Option<usize>> {
    let mut map = vec![None; base.len()];
    for op in capture_diff_slices(Algorithm::Myers, base, current) {
        let (tag, b, c) = op.as_tag_tuple();
        if tag == DiffTag::Equal {
            for (i, j) in b.zip(c) {
                map[i] = Some(j);
            }
        }
    }
    map
}

fn conflict(message: &str, current_markdown: Option<String>) -> OpProblem {
    let mut p = OpProblem::new(OpProblemCode::Conflict, message);
    p.current_markdown = current_markdown;
    p
}

pub(crate) fn replace_all(
    snap: &Snapshot,
    ctx: &OpsContext,
    markdown: &str,
) -> Result<Option<Edit>, OpProblem> {
    if ctx.people_active {
        return Err(conflict(
            "people changed this page in the last 60 seconds; `replace_all` is refused while \
             they are editing. Use `str_replace`, `insert`, `replace_section` or `append` \
             instead",
            None,
        ));
    }
    let Some(base) = ctx.base.as_ref() else {
        return Err(conflict(
            "the version you read is no longer available; re-read the page and try again",
            None,
        ));
    };
    let mut base_doc = Node::with_content("doc", parse_blocks(&base.markdown));
    // a placeholder of the base that the page no longer has simply stays unresolved (changed)
    let _ = resolve_placeholders(&mut base_doc, &snap.canon);
    let mut agent_doc = Node::with_content("doc", parse_blocks(markdown));
    if !resolve_placeholders(&mut agent_doc, &snap.canon).is_empty() {
        return Err(OpProblem::new(
            OpProblemCode::ReadOnlyBlock,
            "the Markdown drops or changes a placeholder comment for content that cannot be \
             shown in Markdown; keep those lines as they are",
        ));
    }
    let (b, a, c) = (&base_doc.content, &agent_doc.content, snap.top_nodes());
    let kb: Vec<String> = b.iter().map(|n| key(n, false)).collect();
    let ka: Vec<String> = a.iter().map(|n| key(n, false)).collect();
    let kc: Vec<String> = c.iter().map(|n| key(n, false)).collect();
    if ka == kc {
        return Ok(None);
    }
    let to_current = align(&kb, &kc);

    // (current range replaced, agent blocks put there)
    let mut replacements: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut conflicts: Vec<String> = Vec::new();
    // the current blocks between the neighbours of a base range, for the conflict report
    let section = |lo: usize, hi: usize| -> String { snap.slice(lo, hi.max(lo)).to_owned() };
    for op in capture_diff_slices(Algorithm::Myers, &kb, &ka) {
        let (tag, br, ar) = op.as_tag_tuple();
        if tag == DiffTag::Equal {
            continue;
        }
        if br.is_empty() {
            // pure insertion at a base boundary
            let at = if br.start == 0 {
                Some(0)
            } else {
                to_current[br.start - 1]
                    .map(|c| c + 1)
                    .or_else(|| to_current.get(br.start).copied().flatten())
            };
            match at {
                Some(at) => replacements.push((at, at, ar.start, ar.end)),
                None => conflicts.push(String::new()),
            }
            continue;
        }
        let mapped: Vec<Option<usize>> = br.clone().map(|i| to_current[i]).collect();
        let contiguous = mapped.iter().all(Option::is_some)
            && mapped
                .windows(2)
                .all(|w| w[0].zip(w[1]).is_some_and(|(x, y)| y == x + 1));
        if contiguous {
            let lo = mapped[0].unwrap_or(0);
            let hi = mapped[mapped.len() - 1].unwrap_or(lo) + 1;
            replacements.push((lo, hi, ar.start, ar.end));
        } else {
            // the current blocks between the unchanged neighbours of the range
            let before = (0..br.start)
                .rev()
                .find_map(|i| to_current[i])
                .map_or(0, |c| c + 1);
            let after = (br.end..kb.len())
                .find_map(|i| to_current[i])
                .unwrap_or(c.len());
            conflicts.push(section(before, after));
        }
    }
    if !conflicts.is_empty() {
        return Err(conflict(
            "a block you changed was also changed by someone else since the version you read; \
             the current Markdown of those sections is attached. Re-read the page and apply your \
             change to it",
            Some(conflicts.join("\n\n")),
        ));
    }
    replacements.sort_by_key(|r| (r.0, r.1));
    let mut desired: Vec<Node> = Vec::new();
    let mut at = 0;
    for (lo, hi, a0, a1) in replacements {
        if lo < at {
            return Err(conflict(
                "the changes overlap with a concurrent change; re-read the page",
                None,
            ));
        }
        desired.extend_from_slice(&c[at..lo]);
        desired.extend_from_slice(&a[a0..a1]);
        at = hi;
    }
    desired.extend_from_slice(&c[at..]);
    Ok(Some(Edit {
        first: 0,
        last: c.len(),
        line: 1,
        source: Source::Blocks(desired),
    }))
}
