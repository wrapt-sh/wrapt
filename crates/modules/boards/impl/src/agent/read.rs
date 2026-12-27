//! The read side of agent access (ADR-0103 "Reads and privacy"): the outline of a board and the
//! selection, ordering and paging of `boards.read_items`. Pure functions over the live
//! document's items; the service in [`super::api`] supplies the items and the authorization.
//!
//! A page holds at most [`MAX_PAGE_CHARS`] characters (the first item always fits), and the
//! `continue` cursor names the last item of the page: the next page starts after it in the same
//! ordering, so a board that changes between pages loses or repeats nothing it did not change.
//! A cursor belongs to its selection; another selection, or an item that has since vanished from
//! the ordering, is [`BoardsError::CursorMismatch`].

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use base64::Engine as _;
use serde_json::{Value, json};
use wrapt_boards_api::{
    BoardItem, BoardsError, ItemView, ItemsPage, OutlineFrame, ReadFormat, ReadItems, Region,
};
use wrapt_core::FieldError;

use crate::projection::{card_ref, plain_of, search_of, tags_of, world_boxes};

/// Most characters of one page of items.
pub(crate) const MAX_PAGE_CHARS: usize = 24_000;

fn bad(pointer: &str, message: &str) -> BoardsError {
    BoardsError::Invalid(vec![FieldError::new(pointer, "invalid", message)])
}

fn count_types<'a>(items: impl Iterator<Item = &'a BoardItem>) -> BTreeMap<String, u32> {
    let mut out = BTreeMap::new();
    for item in items {
        *out.entry(item.t.clone()).or_insert(0) += 1;
    }
    out
}

/// Presentation order of frames: the frame's `pr` rank, frames without one last in reading order.
fn frame_order(a: &BoardItem, b: &BoardItem) -> Ordering {
    match (&a.pr, &b.pr) {
        (Some(x), Some(y)) => x.cmp(y).then_with(|| a.id.cmp(&b.id)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => reading(a, b),
    }
}

/// Reading order: top to bottom, left to right, then by id.
fn reading(a: &BoardItem, b: &BoardItem) -> Ordering {
    a.y.total_cmp(&b.y)
        .then_with(|| a.x.total_cmp(&b.x))
        .then_with(|| a.id.cmp(&b.id))
}

/// The frames of `items` in presentation order.
fn frames_in_order(items: &[BoardItem]) -> Vec<&BoardItem> {
    let mut frames: Vec<&BoardItem> = items.iter().filter(|i| i.t == "frame").collect();
    frames.sort_by(|a, b| frame_order(a, b));
    frames
}

fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_owned)
}

/// The counts and frames of `boards.get`: `(counts of every item, frames in presentation order,
/// counts of the items outside every frame)`.
pub(crate) fn outline(
    items: &[BoardItem],
) -> (
    BTreeMap<String, u32>,
    Vec<OutlineFrame>,
    BTreeMap<String, u32>,
) {
    let counts = count_types(items.iter());
    let frames = frames_in_order(items)
        .into_iter()
        .enumerate()
        .map(|(n, frame)| {
            let inside = || items.iter().filter(|i| i.p.as_deref() == Some(&frame.id));
            let mut refs: Vec<String> = inside()
                .filter_map(|i| card_ref(i).map(|r| r.to_string()))
                .collect();
            refs.sort();
            refs.dedup();
            OutlineFrame {
                id: frame.id.clone(),
                title: first_line(&plain_of(frame)),
                order: u32::try_from(n + 1).unwrap_or(u32::MAX),
                x: frame.x,
                y: frame.y,
                w: frame.w,
                h: frame.h,
                counts: count_types(inside()),
                refs,
            }
        })
        .collect();
    let loose = count_types(items.iter().filter(|i| i.p.is_none() && i.t != "frame"));
    (counts, frames, loose)
}

fn intersects(b: [f64; 4], r: &Region) -> bool {
    b[0] <= r.x + r.w && b[0] + b[2] >= r.x && b[1] <= r.y + r.h && b[1] + b[3] >= r.y
}

/// The items `query` selects, unordered (the filters combine with AND; connectors that touch
/// the selection join it when asked for).
pub(crate) fn select<'a>(
    items: &'a [BoardItem],
    query: &ReadItems,
) -> Result<Vec<&'a BoardItem>, BoardsError> {
    if let Some(frame) = &query.frame
        && items.iter().all(|i| i.id != *frame || i.t != "frame")
    {
        return Err(bad("/frame", "No such frame on the board."));
    }
    let ids: BTreeSet<&str> = query.ids.iter().map(String::as_str).collect();
    let types: BTreeSet<&str> = query.types.iter().map(String::as_str).collect();
    let tags: BTreeSet<String> = query
        .tags
        .iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let needle = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    let boxes = query.region.as_ref().map(|_| world_boxes(items));
    let mut picked: Vec<&BoardItem> = items
        .iter()
        .filter(|item| {
            (ids.is_empty() || ids.contains(item.id.as_str()))
                && query
                    .frame
                    .as_deref()
                    .is_none_or(|f| item.p.as_deref() == Some(f))
                && (types.is_empty() || types.contains(item.t.as_str()))
                && (tags.is_empty()
                    || tags_of(item)
                        .iter()
                        .any(|t| tags.contains(&t.trim().to_lowercase())))
                && needle
                    .as_deref()
                    .is_none_or(|n| search_of(item).to_lowercase().contains(n))
                && match (&query.region, &boxes) {
                    (Some(region), Some(boxes)) => boxes
                        .get(item.id.as_str())
                        .is_some_and(|b| intersects(*b, region)),
                    _ => true,
                }
        })
        .collect();
    if query.include_connectors {
        let chosen: BTreeSet<&str> = picked.iter().map(|i| i.id.as_str()).collect();
        let extra: Vec<&BoardItem> = items
            .iter()
            .filter(|i| i.t == "connector" && !chosen.contains(i.id.as_str()))
            .filter(|i| {
                i.c.as_ref().is_some_and(|c| {
                    [&c.a, &c.b]
                        .into_iter()
                        .any(|end| end.i.as_deref().is_some_and(|t| chosen.contains(t)))
                })
            })
            .collect();
        picked.extend(extra);
    }
    Ok(picked)
}

/// One entry of the ordered selection.
struct Entry<'a> {
    item: &'a BoardItem,
    /// The frame section the entry belongs to (`None` for loose items).
    group: Option<&'a str>,
}

/// The selection in the order of `format`: by id for `json`; for `markdown`, frames in
/// presentation order each followed by its items in reading order, then the loose items.
fn ordered<'a>(
    selected: &[&'a BoardItem],
    all: &'a [BoardItem],
    format: ReadFormat,
) -> Vec<Entry<'a>> {
    if format == ReadFormat::Json {
        let mut list: Vec<Entry<'a>> = selected
            .iter()
            .map(|item| Entry {
                item,
                group: item.p.as_deref(),
            })
            .collect();
        list.sort_by(|a, b| a.item.id.cmp(&b.item.id));
        return list;
    }
    let chosen: HashMap<&str, &'a BoardItem> =
        selected.iter().map(|i| (i.id.as_str(), *i)).collect();
    let mut out: Vec<Entry<'a>> = Vec::new();
    let mut taken: BTreeSet<&str> = BTreeSet::new();
    for frame in frames_in_order(all) {
        let mut children: Vec<&'a BoardItem> = selected
            .iter()
            .copied()
            .filter(|i| i.p.as_deref() == Some(frame.id.as_str()))
            .collect();
        children.sort_by(|a, b| reading(a, b));
        if chosen.contains_key(frame.id.as_str()) || !children.is_empty() {
            out.push(Entry {
                item: frame,
                group: Some(frame.id.as_str()),
            });
            taken.insert(frame.id.as_str());
        }
        for child in children {
            taken.insert(child.id.as_str());
            out.push(Entry {
                item: child,
                group: Some(frame.id.as_str()),
            });
        }
    }
    let mut loose: Vec<&'a BoardItem> = selected
        .iter()
        .copied()
        .filter(|i| !taken.contains(i.id.as_str()))
        .collect();
    loose.sort_by(|a, b| reading(a, b));
    out.extend(loose.into_iter().map(|item| Entry { item, group: None }));
    out
}

fn one_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" / ")
}

fn end_of(end: &wrapt_boards_api::Endpoint) -> String {
    end.i.clone().unwrap_or_else(|| match (end.x, end.y) {
        (Some(x), Some(y)) => format!("({x}, {y})"),
        _ => "free".to_owned(),
    })
}

/// The Markdown line of an item (a frame's own entry is its section heading).
fn markdown_line(item: &BoardItem) -> String {
    let text = one_line(&plain_of(item));
    match item.t.as_str() {
        "frame" => format!(
            "## {} (`{}`)",
            if text.is_empty() {
                "Untitled frame"
            } else {
                &text
            },
            item.id
        ),
        "connector" => {
            let ends = item.c.as_ref().map_or_else(String::new, |c| {
                format!(": {} -> {}", end_of(&c.a), end_of(&c.b))
            });
            let label = if text.is_empty() {
                String::new()
            } else {
                format!(" \"{text}\"")
            };
            format!("- connector `{}`{ends}{label}", item.id)
        }
        "ref_card" => {
            let target = card_ref(item).map_or_else(String::new, |r| format!(": {r}"));
            format!("- ref_card `{}`{target}", item.id)
        }
        "table" => {
            let rows: Vec<Vec<&str>> = item
                .d
                .get("cells")
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .filter_map(Value::as_array)
                        .map(|r| r.iter().filter_map(Value::as_str).collect())
                        .collect()
                })
                .unwrap_or_default();
            let cols = rows.first().map_or(0, Vec::len);
            let body = rows
                .iter()
                .map(|r| r.join(" | "))
                .collect::<Vec<_>>()
                .join(" / ");
            format!(
                "- table `{}` {}x{cols}{}{}",
                item.id,
                rows.len(),
                if body.is_empty() { "" } else { ": " },
                one_line(&body)
            ) + &tags_suffix(item)
        }
        "embed" => {
            let url = item.d.get("url").and_then(Value::as_str).unwrap_or("");
            let title = item.d.get("title").and_then(Value::as_str).unwrap_or("");
            format!(
                "- embed `{}`: {}{}{}",
                item.id,
                one_line(url),
                if title.is_empty() {
                    String::new()
                } else {
                    format!(" \"{}\"", one_line(title))
                },
                tags_suffix(item)
            )
        }
        "file" => {
            let name = item.d.get("name").and_then(Value::as_str).unwrap_or("");
            let mime = item.d.get("mime").and_then(Value::as_str).unwrap_or("");
            format!(
                "- file `{}`: {}{}{}",
                item.id,
                one_line(name),
                if mime.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", one_line(mime))
                },
                tags_suffix(item)
            )
        }
        "stroke" => format!("- stroke `{}`{}", item.id, tags_suffix(item)),
        other => {
            if text.is_empty() {
                format!("- {other} `{}`{}", item.id, tags_suffix(item))
            } else {
                format!("- {other} `{}`: {text}{}", item.id, tags_suffix(item))
            }
        }
    }
}

/// ` #tag #tag` for the tags of an item, or nothing.
fn tags_suffix(item: &BoardItem) -> String {
    tags_of(item)
        .iter()
        .map(|t| format!(" #{}", one_line(t).replace(' ', "_")))
        .collect()
}

fn binding(query: &ReadItems) -> Value {
    json!({
        "ids": query.ids, "frame": query.frame, "region": query.region,
        "types": query.types, "tags": query.tags, "q": query.q, "format": query.format,
        "connectors": query.include_connectors,
    })
}

fn encode_cursor(after: &str, bound: &Value) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&json!({"after": after, "q": bound})).unwrap_or_default())
}

fn decode_cursor(raw: &str, bound: &Value) -> Result<String, BoardsError> {
    let value: Value = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(BoardsError::CursorMismatch)?;
    if &value["q"] != bound {
        return Err(BoardsError::CursorMismatch);
    }
    value["after"]
        .as_str()
        .map(str::to_owned)
        .ok_or(BoardsError::CursorMismatch)
}

/// One page of `query` over `items` (`doc_seq` is the sequence they were read at).
///
/// # Errors
/// [`BoardsError::Invalid`] for a frame that does not exist; [`BoardsError::CursorMismatch`].
pub(crate) fn read_page(
    items: &[BoardItem],
    query: &ReadItems,
    doc_seq: i64,
) -> Result<ItemsPage, BoardsError> {
    let selected = select(items, query)?;
    let list = ordered(&selected, items, query.format);
    let bound = binding(query);
    let start = match query.cursor.as_deref() {
        None => 0,
        Some(raw) => {
            let after = decode_cursor(raw, &bound)?;
            list.iter()
                .position(|e| e.item.id == after)
                .map(|p| p + 1)
                .ok_or(BoardsError::CursorMismatch)?
        }
    };
    // The budget covers the whole serialized response: the envelope (doc_seq, the markdown
    // wrapper, the cursor at its longest, the comments object) is reserved up front, each item
    // also costs its separator and, when comments are asked for, its count entry.
    let longest_id = list.iter().map(|e| e.item.id.len()).max().unwrap_or(0);
    let mut used = envelope_chars(
        query,
        doc_seq,
        &encode_cursor(&"x".repeat(longest_id), &bound),
    );
    let mut views: Vec<ItemView> = Vec::new();
    let mut markdown = String::new();
    let mut last_group: Option<Option<&str>> = None;
    let mut taken = 0_usize;
    for entry in &list[start..] {
        let mut chunk = String::new();
        let mut view = None;
        if query.format == ReadFormat::Json {
            let v = ItemView::new(entry.item.clone());
            chunk = serde_json::to_string(&v).unwrap_or_default();
            view = Some(v);
        } else {
            // A section heading precedes its first entry of the page (the frame's own entry is
            // the heading); loose items get theirs when the loose section starts.
            let starts_section = last_group != Some(entry.group);
            if starts_section && entry.item.t != "frame" {
                match entry.group {
                    Some(frame) => {
                        if let Some(f) = items.iter().find(|i| i.id == frame) {
                            chunk.push_str(&markdown_line(f));
                            chunk.push('\n');
                        }
                    }
                    None => chunk.push_str("## Loose items\n"),
                }
            }
            chunk.push_str(&markdown_line(entry.item));
            chunk.push('\n');
        }
        let cost = if view.is_some() {
            chunk.chars().count() + 1
        } else {
            // Inside a JSON string: escapes count, the quotes do not.
            serde_json::to_string(&chunk).map_or(chunk.chars().count(), |j| j.chars().count() - 2)
        } + if query.include_comments {
            entry.item.id.len() + 16
        } else {
            0
        };
        if taken > 0 && used + cost > MAX_PAGE_CHARS {
            break;
        }
        used += cost;
        taken += 1;
        last_group = Some(entry.group);
        if let Some(v) = view {
            views.push(v);
        } else {
            markdown.push_str(&chunk);
        }
    }
    let next = (taken > 0 && start + taken < list.len())
        .then(|| encode_cursor(&list[start + taken - 1].item.id, &bound));
    Ok(ItemsPage {
        items: views,
        markdown: (query.format == ReadFormat::Markdown).then_some(markdown),
        next,
        comments: BTreeMap::new(),
        doc_seq,
    })
}

/// Characters of a page's response without its items: the empty page as the MCP tool shapes it
/// (markdown wrapped as untrusted text under a long board key), with a cursor and the comments
/// object when they can appear.
fn envelope_chars(query: &ReadItems, doc_seq: i64, cursor: &str) -> usize {
    let page = ItemsPage {
        items: Vec::new(),
        markdown: (query.format == ReadFormat::Markdown).then(String::new),
        next: Some(cursor.to_owned()),
        comments: BTreeMap::new(),
        doc_seq,
    };
    let mut value = serde_json::to_value(&page).unwrap_or(Value::Null);
    if page.markdown.is_some() {
        value["markdown"] = wrapt_mcp_api::untrusted::untrusted(&"K".repeat(32), "");
    }
    let base = serde_json::to_string(&value).map_or(0, |j| j.chars().count());
    base + if query.include_comments {
        ",\"comments\":{}".len()
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn item(v: Value) -> BoardItem {
        let mut item: BoardItem = serde_json::from_value(v).unwrap();
        if item.w == 0.0 {
            item.w = 100.0;
            item.h = 80.0;
        }
        item
    }

    fn board() -> Vec<BoardItem> {
        vec![
            item(
                json!({"id": "frameAAAAAAA", "t": "frame", "x": 0.0, "y": 0.0, "w": 600.0, "h": 400.0, "pr": "b", "text": "Went well"}),
            ),
            item(
                json!({"id": "frameBBBBBBB", "t": "frame", "x": 700.0, "y": 0.0, "w": 600.0, "h": 400.0, "pr": "a", "text": "To improve"}),
            ),
            item(
                json!({"id": "stickyAAAAAA", "t": "sticky", "x": 10.0, "y": 10.0, "p": "frameAAAAAAA", "text": "Fast **reviews**"}),
            ),
            item(
                json!({"id": "stickyBBBBBB", "t": "sticky", "x": 10.0, "y": 120.0, "p": "frameAAAAAAA", "text": "Pairing"}),
            ),
            item(
                json!({"id": "stickyCCCCCC", "t": "sticky", "x": 10.0, "y": 10.0, "p": "frameBBBBBBB", "text": "Slow builds"}),
            ),
            item(
                json!({"id": "refcardDDDDD", "t": "ref_card", "x": 150.0, "y": 10.0, "p": "frameBBBBBBB", "d": {"ref": "T-12"}}),
            ),
            item(
                json!({"id": "looseEEEEEEE", "t": "text", "x": 2000.0, "y": 0.0, "text": "Notes"}),
            ),
            item(
                json!({"id": "connFFFFFFFF", "t": "connector", "c": {"a": {"i": "stickyAAAAAA"}, "b": {"i": "stickyBBBBBB"}}}),
            ),
        ]
    }

    #[test]
    fn the_outline_lists_frames_in_presentation_order_with_counts_and_refs() {
        let (counts, frames, loose) = outline(&board());
        assert_eq!(counts["sticky"], 3);
        assert_eq!(counts["frame"], 2);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].id, "frameBBBBBBB", "pr `a` comes first");
        assert_eq!(frames[0].order, 1);
        assert_eq!(frames[0].title.as_deref(), Some("To improve"));
        assert_eq!(frames[0].counts["sticky"], 1);
        assert_eq!(frames[0].refs, vec!["T-12".to_owned()]);
        assert_eq!(frames[1].counts["sticky"], 2);
        assert_eq!(loose["text"], 1);
        assert_eq!(loose["connector"], 1);
        assert!(!loose.contains_key("frame"));
    }

    #[test]
    fn filters_combine_with_and() {
        let items = board();
        let q = |v: Value| -> Vec<String> {
            let query: ReadItems = serde_json::from_value(v).unwrap();
            let mut ids: Vec<String> = select(&items, &query)
                .unwrap()
                .into_iter()
                .map(|i| i.id.clone())
                .collect();
            ids.sort();
            ids
        };
        assert_eq!(q(json!({"frame": "frameAAAAAAA"})).len(), 2);
        assert_eq!(
            q(json!({"frame": "frameAAAAAAA", "q": "pairing"})),
            vec!["stickyBBBBBB"]
        );
        assert_eq!(q(json!({"types": ["ref_card"]})), vec!["refcardDDDDD"]);
        assert_eq!(
            q(json!({"ids": ["looseEEEEEEE", "nopeNopeNope"]})),
            vec!["looseEEEEEEE"]
        );
        // The region is in world space: frame B's children sit at x 700+.
        assert_eq!(
            q(
                json!({"region": {"x": 690.0, "y": 0.0, "w": 400.0, "h": 200.0}, "types": ["sticky"]})
            ),
            vec!["stickyCCCCCC"]
        );
        assert!(
            select(
                &items,
                &serde_json::from_value(json!({"frame": "stickyAAAAAA"})).unwrap()
            )
            .is_err(),
            "a frame filter names a frame"
        );
        // Connectors that touch the selection join it when asked for.
        let with = q(json!({"ids": ["stickyAAAAAA"], "include_connectors": true}));
        assert_eq!(with, vec!["connFFFFFFFF", "stickyAAAAAA"]);
    }

    #[test]
    fn markdown_lists_frames_then_items_with_anchors() {
        let page = read_page(
            &board(),
            &serde_json::from_value(json!({"format": "markdown"})).unwrap(),
            7,
        )
        .unwrap();
        let md = page.markdown.unwrap();
        let lines: Vec<&str> = md.lines().collect();
        assert_eq!(lines[0], "## To improve (`frameBBBBBBB`)");
        assert!(md.contains("- sticky `stickyAAAAAA`: Fast reviews"));
        assert!(md.contains("- ref_card `refcardDDDDD`: T-12"));
        assert!(md.contains("## Loose items"));
        assert!(md.contains("- connector `connFFFFFFFF`: stickyAAAAAA -> stickyBBBBBB"));
        assert!(page.items.is_empty());
        assert_eq!(page.doc_seq, 7);
        assert!(page.next.is_none());
    }

    fn many(n: usize, text_len: usize) -> Vec<BoardItem> {
        (0..n)
            .map(|i| {
                item(json!({
                    "id": format!("sticky{i:06}"), "t": "sticky", "x": 0.0, "y": i as f64 * 100.0,
                    "text": "x".repeat(text_len),
                }))
            })
            .collect()
    }

    #[test]
    fn a_page_stops_at_24k_characters_and_continue_resumes_after_the_last_item() {
        let items = many(60, 1000);
        let query = ReadItems::default();
        let first = read_page(&items, &query, 1).unwrap();
        let size: usize = first
            .items
            .iter()
            .map(|v| serde_json::to_string(v).unwrap().chars().count())
            .sum();
        assert!(size <= MAX_PAGE_CHARS, "{size}");
        assert!(first.items.len() < 60 && !first.items.is_empty());
        let mut seen: Vec<String> = first.items.iter().map(|v| v.item.id.clone()).collect();
        let mut next = first.next.clone();
        assert!(next.is_some(), "more pages");
        let mut pages = 1;
        while let Some(c) = next {
            let page = read_page(
                &items,
                &ReadItems {
                    cursor: Some(c),
                    ..ReadItems::default()
                },
                1,
            )
            .unwrap();
            seen.extend(page.items.iter().map(|v| v.item.id.clone()));
            next = page.next;
            pages += 1;
            assert!(pages < 10);
        }
        let mut expected: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
        expected.sort();
        assert_eq!(seen, expected, "every item once, in id order");
    }

    #[test]
    fn the_first_item_always_fits_and_a_cursor_belongs_to_its_selection() {
        let big = vec![
            item(
                json!({"id": "bigAAAAAAAAA", "t": "text", "text": "y".repeat(19_000), "x": 0.0, "y": 0.0}),
            ),
            item(
                json!({"id": "bigBBBBBBBBB", "t": "text", "text": "y".repeat(19_000), "x": 0.0, "y": 500.0}),
            ),
        ];
        let page = read_page(&big, &ReadItems::default(), 1).unwrap();
        assert_eq!(page.items.len(), 1);
        let cursor = page.next.unwrap();
        let other = ReadItems {
            cursor: Some(cursor),
            types: vec!["sticky".to_owned()],
            ..ReadItems::default()
        };
        assert_eq!(
            read_page(&big, &other, 1).unwrap_err(),
            BoardsError::CursorMismatch
        );
        assert_eq!(
            read_page(
                &big,
                &ReadItems {
                    cursor: Some("not-a-cursor".to_owned()),
                    ..ReadItems::default()
                },
                1
            )
            .unwrap_err(),
            BoardsError::CursorMismatch
        );
    }

    #[test]
    fn the_whole_serialized_response_fits_the_budget_and_the_cursor_follows_what_is_in_it() {
        // Two items whose own JSON totals about 23,970 characters: with the envelope (doc_seq,
        // cursor) the page would be over 24,000, so only the first may be returned.
        let size = |len: usize| {
            let it = item(json!({
                "id": "stickyAAAAAA", "t": "sticky", "x": 0.0, "y": 0.0, "text": "x".repeat(len),
            }));
            serde_json::to_string(&ItemView::new(it))
                .unwrap()
                .chars()
                .count()
        };
        let fixed = size(0);
        let each = (23_970 - 2 * fixed) / 2;
        let items = vec![
            item(
                json!({"id": "stickyAAAAAA", "t": "sticky", "x": 0.0, "y": 0.0,
                "text": "x".repeat(each)}),
            ),
            item(
                json!({"id": "stickyBBBBBB", "t": "sticky", "x": 0.0, "y": 500.0,
                "text": "y".repeat(each)}),
            ),
        ];
        let total: usize = items
            .iter()
            .map(|i| {
                serde_json::to_string(&ItemView::new(i.clone()))
                    .unwrap()
                    .chars()
                    .count()
            })
            .sum();
        assert!((23_960..=23_975).contains(&total), "{total}");
        let first = read_page(&items, &ReadItems::default(), 1).unwrap();
        let whole = serde_json::to_string(&first).unwrap().chars().count();
        assert!(whole <= MAX_PAGE_CHARS, "{whole}");
        assert_eq!(first.items.len(), 1);
        let second = read_page(
            &items,
            &ReadItems {
                cursor: first.next.clone(),
                ..ReadItems::default()
            },
            1,
        )
        .unwrap();
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].item.id, "stickyBBBBBB");
        assert!(second.next.is_none());
    }

    #[test]
    fn a_markdown_page_continues_with_the_section_heading_it_left() {
        let mut items = vec![item(json!({
            "id": "frameAAAAAAA", "t": "frame", "x": 0.0, "y": 0.0, "w": 5000.0, "h": 5000.0,
            "pr": "a", "text": "Backlog"
        }))];
        for i in 0..40_i32 {
            items.push(item(json!({
                "id": format!("sticky{i:06}"), "t": "sticky", "x": 0.0, "y": f64::from(i) * 10.0,
                "p": "frameAAAAAAA", "text": "z".repeat(1000),
            })));
        }
        let query: ReadItems = serde_json::from_value(json!({"format": "markdown"})).unwrap();
        let first = read_page(&items, &query, 1).unwrap();
        assert!(first.markdown.as_ref().unwrap().chars().count() <= MAX_PAGE_CHARS);
        let mut second_query = query.clone();
        second_query.cursor = first.next;
        let second = read_page(&items, &second_query, 1).unwrap();
        assert!(second.markdown.unwrap().starts_with("## Backlog"));
    }
}
