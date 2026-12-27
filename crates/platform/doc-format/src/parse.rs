//! Wrapt Markdown to a ProseMirror document (WK0 plan 4.3 "Parse"; plan D5).
//!
//! comrak 0.56 (GFM tables, strikethrough, task lists, autolinks) finds the CommonMark
//! structure. Around it, a pre-pass turns the dialect's own syntax (chips, mentions, `<u>`,
//! `==`, `<br>`, id markers, `<details>` lines, placeholders), raw HTML and entities into
//! private-use sentinels, and the conversion maps comrak's tree to nodes and looks the sentinels
//! up again. The result always goes through [`canonicalize`](crate::canonicalize), so it is in the
//! canonical domain by construction. The behaviour is WK0's `parse.ts` (marked 17 plus its own
//! tokenizers), fixture for fixture.

mod convert;
mod prepass;
mod table;
mod text_ref;

use crate::model::Node;

/// Parses Wrapt Markdown into a document in the canonical domain.
///
/// `<!-- id:… -->` lines are ignored. A `<!-- harness:block id=… type=… -->` line becomes a
/// block node of type `harness:placeholder` with attributes `{id, type}` and
/// `<!-- harness:inline type=… -->` an inline atom `harness:inline_placeholder` with `{type}`;
/// [`resolve_placeholders`] puts the original nodes back.
#[must_use]
pub fn parse(markdown: &str) -> Node {
    convert::parse(markdown)
}

/// Replaces every block placeholder (`harness:placeholder`) in `edited` by the node of
/// `original` that has the same `id` and type, keeping its content and Yjs identity. Returns the
/// ids of placeholders that have no counterpart (a placeholder without an id, an unknown id or
/// another type), which are left in place.
pub fn resolve_placeholders(edited: &mut Node, original: &Node) -> Vec<String> {
    let mut missing = Vec::new();
    resolve(edited, original, &mut missing);
    missing
}

fn find<'a>(node: &'a Node, id: &str, ty: &str) -> Option<&'a Node> {
    if node.r#type == ty && node.id() == Some(id) {
        return Some(node);
    }
    node.content.iter().find_map(|child| find(child, id, ty))
}

fn resolve(node: &mut Node, original: &Node, missing: &mut Vec<String>) {
    for child in &mut node.content {
        if matches!(
            child.r#type.as_str(),
            "harness:placeholder" | "workplace:placeholder"
        ) {
            let id = child.str_attr("id").map(str::to_owned);
            let ty = child.str_attr("type").map(str::to_owned);
            match (id, ty) {
                (Some(id), Some(ty)) => match find(original, &id, &ty) {
                    Some(found) => *child = found.clone(),
                    None => missing.push(id),
                },
                (None, _) => missing.push(String::new()),
                (Some(id), None) => missing.push(id),
            }
        } else {
            resolve(child, original, missing);
        }
    }
}
