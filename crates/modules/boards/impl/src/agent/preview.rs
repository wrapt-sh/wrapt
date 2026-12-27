//! The review preview of a `boards.edit` / `boards.create` proposal (ADR-0103 "Review policy"):
//! counts by type, the items added with their text, a before and after list of the changed
//! items and an image-free layout sketch. All of it is text the reviewer can read in the
//! review UI without a board painter; item text is quoted, never interpreted.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use wrapt_boards_api::BoardItem;

use crate::projection::{card_ref, plain_of, world_boxes};

/// Longest text quoted for one item.
const SNIPPET: usize = 80;
/// Columns and rows of the layout sketch.
const COLS: usize = 48;
const ROWS: usize = 12;

fn snippet(text: &str) -> String {
    let one: String = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" / ");
    if one.chars().count() > SNIPPET {
        let cut: String = one.chars().take(SNIPPET).collect();
        format!("{cut}...")
    } else {
        one
    }
}

/// One line about an item: its type and id, its text or reference, its place.
pub(crate) fn describe(item: &BoardItem) -> String {
    let text = snippet(&plain_of(item));
    let body = if let Some(reference) = card_ref(item) {
        reference.to_string()
    } else if text.is_empty() {
        String::new()
    } else {
        format!("\"{text}\"")
    };
    let place = if item.t == "connector" {
        String::new()
    } else {
        format!(
            " at ({}, {}) {}x{}{}",
            item.x.round(),
            item.y.round(),
            item.w.round(),
            item.h.round(),
            item.p
                .as_deref()
                .map_or_else(String::new, |p| format!(" in {p}")),
        )
    };
    format!("{} {} {body}{place}", item.t, item.id)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `3 items: 2 sticky, 1 connector`.
pub(crate) fn counts_line(verb: &str, items: &[&BoardItem]) -> String {
    let mut by: BTreeMap<&str, usize> = BTreeMap::new();
    for item in items {
        *by.entry(item.t.as_str()).or_insert(0) += 1;
    }
    let parts: Vec<String> = by.iter().map(|(t, n)| format!("{n} {t}")).collect();
    let noun = if items.len() == 1 { "item" } else { "items" };
    format!("{verb} {} {noun}: {}", items.len(), parts.join(", "))
}

fn glyph(t: &str) -> char {
    match t {
        "sticky" => 'S',
        "text" => 'T',
        "shape" => 'H',
        "card" => 'C',
        "ref_card" => 'R',
        "frame" => 'F',
        "connector" => '/',
        "stroke" => '~',
        "table" => 'B',
        "embed" => 'E',
        "file" => 'D',
        "image" => 'I',
        _ => '?',
    }
}

/// A coarse text map of where `added` items land among the `existing` ones: `.` marks existing
/// items, a letter per type (`S` sticky, `T` text, `F` frame, `C` card, `R` reference card, `H`
/// shape) marks the new ones. The world box of everything is mapped onto a 48 by 12 grid.
pub(crate) fn layout_sketch(existing: &[BoardItem], added: &[BoardItem]) -> String {
    let mut all: Vec<BoardItem> = existing.to_vec();
    all.extend(added.iter().cloned());
    let boxes = world_boxes(&all);
    let mut min = [f64::MAX, f64::MAX];
    let mut max = [f64::MIN, f64::MIN];
    for item in all.iter().filter(|i| i.t != "connector") {
        if let Some(b) = boxes.get(item.id.as_str()) {
            min = [min[0].min(b[0]), min[1].min(b[1])];
            max = [max[0].max(b[0] + b[2]), max[1].max(b[1] + b[3])];
        }
    }
    if min[0] > max[0] {
        return "(an empty board)".to_owned();
    }
    let (w, h) = ((max[0] - min[0]).max(1.0), (max[1] - min[1]).max(1.0));
    let mut grid = vec![vec![' '; COLS]; ROWS];
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let mut paint = |item: &BoardItem, ch: char| {
        let Some(b) = boxes.get(item.id.as_str()) else {
            return;
        };
        if item.t == "connector" {
            return;
        }
        let cell = |v: f64, lo: f64, span: f64, n: usize| -> usize {
            (((v - lo) / span) * n as f64)
                .floor()
                .clamp(0.0, (n - 1) as f64) as usize
        };
        let (c0, c1) = (
            cell(b[0], min[0], w, COLS),
            cell(b[0] + b[2], min[0], w, COLS),
        );
        let (r0, r1) = (
            cell(b[1], min[1], h, ROWS),
            cell(b[1] + b[3], min[1], h, ROWS),
        );
        for row in &mut grid[r0..=r1] {
            for c in &mut row[c0..=c1] {
                *c = ch;
            }
        }
    };
    for item in existing {
        paint(item, '.');
    }
    for item in added {
        paint(item, glyph(&item.t));
    }
    let mut out = String::new();
    for row in &grid {
        let line: String = row.iter().collect();
        let _ = writeln!(out, "|{}|", line.trim_end());
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use serde_json::json;

    use super::*;

    #[test]
    fn every_kind_has_a_glyph() {
        for t in wrapt_boards_api::ITEM_TYPES {
            assert_ne!(glyph(t), '?', "{t}");
        }
    }

    fn item(v: serde_json::Value) -> BoardItem {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn counts_and_descriptions_quote_text_and_place() {
        let a = item(
            json!({"id": "stickyAAAAAA", "t": "sticky", "x": 10.4, "y": 20.0, "w": 200.0, "h": 120.0, "text": "**Ship** it"}),
        );
        let c = item(
            json!({"id": "connBBBBBBBB", "t": "connector", "c": {"a": {"i": "stickyAAAAAA"}, "b": {"i": "stickyAAAAAA"}}}),
        );
        assert_eq!(
            counts_line("Adds", &[&a, &a, &c]),
            "Adds 3 items: 1 connector, 2 sticky"
        );
        assert_eq!(counts_line("Changes", &[&a]), "Changes 1 item: 1 sticky");
        assert_eq!(
            describe(&a),
            "sticky stickyAAAAAA \"Ship it\" at (10, 20) 200x120"
        );
        assert_eq!(describe(&c), "connector connBBBBBBBB");
    }

    #[test]
    fn the_layout_sketch_marks_new_items_among_existing_ones() {
        let old = vec![item(
            json!({"id": "frameAAAAAAA", "t": "frame", "x": 0.0, "y": 0.0, "w": 400.0, "h": 400.0}),
        )];
        let new = vec![
            item(
                json!({"id": "stickyAAAAAA", "t": "sticky", "x": 500.0, "y": 0.0, "w": 100.0, "h": 100.0}),
            ),
            item(
                json!({"id": "stickyBBBBBB", "t": "sticky", "x": 500.0, "y": 300.0, "w": 100.0, "h": 100.0}),
            ),
        ];
        let sketch = layout_sketch(&old, &new);
        let lines: Vec<&str> = sketch.lines().collect();
        assert_eq!(lines.len(), ROWS);
        assert!(lines[0].starts_with("|.") && lines[0].contains('S'));
        assert!(lines[ROWS - 1].contains('S'));
        assert!(!sketch.contains('F'), "existing items are dots");
        assert_eq!(layout_sketch(&[], &[]), "(an empty board)");
    }
}
