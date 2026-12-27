//! Placement of agent-created items that came without coordinates (ADR-0103 "Applying a write").
//!
//! Items live in **spaces**: the board root, or one frame (children are positioned relative to
//! their frame). Placement works per space on that space's own coordinates, so a frame's
//! children never need the frame's world position.
//!
//! Rules:
//! - items with both `x` and `y` keep them and count as occupied;
//! - the unplaced items of one space are laid out as a block of uniform cells (the largest
//!   width and height among them), row-major, `cols` per row and `gap` apart; without a `grid`
//!   hint the block flows in rows of up to five with a 24 px gap;
//! - the block starts where the hint says (`near` an item: 40 px to its right in its space;
//!   `near` a frame: inside that frame at its top-left plus 16 px) and otherwise in the free
//!   space right of the space's content (its right edge plus 40 px, at the content's top; an
//!   empty root starts at the origin, an empty frame at 16 px);
//! - when the hinted block would overlap an occupied rectangle the whole block moves to the free
//!   space right of the content, which no occupied rectangle can reach, so placed items **never
//!   overlap** existing items or each other (touching edges are allowed);
//! - connectors are not placed (their ends decide where they are drawn).

use std::collections::BTreeMap;

use wrapt_boards_api::{BoardItem, BoardsError, Layout};
use wrapt_core::FieldError;

/// Gap between a hint's anchor and the block, and between content and the block.
const MARGIN: f64 = 40.0;
/// Inset inside an empty or targeted frame.
const FRAME_INSET: f64 = 16.0;
/// Items per row and gap without a `grid` hint.
const DEFAULT_COLS: usize = 5;
const DEFAULT_GAP: f64 = 24.0;

/// The size an item of type `t` gets when the agent gives none (the click sizes of the canvas
/// tools, `packages/board-engine/src/tools/create.ts`).
#[must_use]
pub(crate) fn default_size(t: &str) -> (f64, f64) {
    match t {
        "sticky" => (150.0, 150.0),
        "text" => (200.0, 40.0),
        "shape" => (160.0, 90.0),
        "card" | "ref_card" => (240.0, 74.0),
        "frame" => (360.0, 280.0),
        "stroke" => (150.0, 70.0),
        "table" => (330.0, 132.0),
        "embed" => (300.0, 74.0),
        "file" => (240.0, 74.0),
        "image" => (240.0, 180.0),
        _ => (0.0, 0.0),
    }
}

/// The default size of an item of type `t` with type data `d`: [`default_size`], except that a
/// stroke keeps the base space of its points (`bw` x `bh`, so it is drawn unscaled), a table is
/// 110 x 44 pixels per column and row (or its `widths`), and an embed that already has a title
/// is the taller preview card.
#[must_use]
pub(crate) fn default_size_of(
    t: &str,
    d: &serde_json::Map<String, serde_json::Value>,
) -> (f64, f64) {
    let (w, h) = default_size(t);
    let num = |key: &str| {
        d.get(key)
            .and_then(serde_json::Value::as_f64)
            .filter(|n| *n > 0.0)
    };
    match t {
        "stroke" => (num("bw").unwrap_or(w), num("bh").unwrap_or(h)),
        "table" => {
            let rows = d.get("cells").and_then(serde_json::Value::as_array);
            let cols = rows
                .and_then(|r| r.first())
                .and_then(serde_json::Value::as_array)
                .map_or(3, Vec::len);
            let widths: Option<f64> = d
                .get("widths")
                .and_then(serde_json::Value::as_array)
                .filter(|w| !w.is_empty())
                .map(|w| w.iter().filter_map(serde_json::Value::as_f64).sum());
            #[allow(clippy::cast_precision_loss)]
            let (cols, rows) = (cols as f64, rows.map_or(3, Vec::len) as f64);
            (widths.unwrap_or(110.0 * cols), 44.0 * rows)
        }
        "embed" if d.get("title").is_some() => (w, 150.0),
        _ => (w, h),
    }
}

#[derive(Debug, Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Rect {
    fn right(self) -> f64 {
        self.x + self.w
    }
    fn bottom(self) -> f64 {
        self.y + self.h
    }
    fn overlaps(self, o: Self) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
}

fn rect(i: &BoardItem) -> Rect {
    Rect {
        x: i.x,
        y: i.y,
        w: i.w,
        h: i.h,
    }
}

fn invalid(pointer: &str, message: &str) -> BoardsError {
    BoardsError::Invalid(vec![FieldError::new(pointer, "not_found", message)])
}

/// Places the items of `new` whose `unplaced` flag is set, writing `x` and `y` (and `p` for
/// items that `near: <frame>` pulls into the frame). `new` items already carry their resolved
/// parent `p` and their sizes. `existing` is the board's current items.
///
/// # Errors
/// [`BoardsError::Invalid`] (`/layout/near`) when `layout.near` names no item of the board.
pub(crate) fn place(
    new: &mut [BoardItem],
    unplaced: &[bool],
    existing: &[BoardItem],
    layout: Option<&Layout>,
) -> Result<(), BoardsError> {
    let near = match layout.and_then(|l| l.near.as_deref()) {
        None => None,
        Some(id) => Some(
            existing
                .iter()
                .find(|i| i.id == id)
                .ok_or_else(|| invalid("/layout/near", "no such item on the board"))?,
        ),
    };
    let near_frame = near.filter(|n| n.t == "frame").map(|n| n.id.clone());
    if let Some(frame) = &near_frame {
        for (item, flag) in new.iter_mut().zip(unplaced) {
            if *flag && item.p.is_none() && item.t != "frame" && item.t != "connector" {
                item.p = Some(frame.clone());
            }
        }
    }
    let (cols_hint, gap) = match layout.and_then(|l| l.grid.as_ref()) {
        Some(g) => (Some(g.cols as usize), g.gap),
        None => (None, DEFAULT_GAP),
    };

    // Group the unplaced indexes by space, in input order.
    let mut groups: BTreeMap<Option<String>, Vec<usize>> = BTreeMap::new();
    for (n, item) in new.iter().enumerate() {
        if unplaced.get(n).copied().unwrap_or(false) && item.t != "connector" {
            groups.entry(item.p.clone()).or_default().push(n);
        }
    }
    for (space, indexes) in groups {
        let mut occupied: Vec<Rect> = existing
            .iter()
            .filter(|i| i.t != "connector" && i.p == space)
            .map(rect)
            .collect();
        for (n, item) in new.iter().enumerate() {
            if item.t != "connector"
                && item.p == space
                && !unplaced.get(n).copied().unwrap_or(false)
            {
                occupied.push(rect(item));
            }
        }
        let count = indexes.len();
        let cols = cols_hint.unwrap_or_else(|| count.min(DEFAULT_COLS)).max(1);
        let cell_w = indexes.iter().map(|&n| new[n].w).fold(0.0_f64, f64::max);
        let cell_h = indexes.iter().map(|&n| new[n].h).fold(0.0_f64, f64::max);
        let used_cols = count.min(cols);
        let rows = count.div_ceil(cols);
        let block = |ox: f64, oy: f64| Rect {
            x: ox,
            y: oy,
            w: (used_cols as f64) * cell_w + (used_cols.saturating_sub(1) as f64) * gap,
            h: (rows as f64) * cell_h + (rows.saturating_sub(1) as f64) * gap,
        };

        let free = if occupied.is_empty() {
            let inset = if space.is_some() { FRAME_INSET } else { 0.0 };
            (inset, inset)
        } else {
            let right = occupied.iter().map(|r| r.right()).fold(f64::MIN, f64::max);
            let top = occupied.iter().map(|r| r.y).fold(f64::MAX, f64::min);
            (right + MARGIN, top)
        };
        let hint = match (near, &near_frame) {
            (Some(n), Some(frame)) if space.as_deref() == Some(frame.as_str()) => {
                let _ = n;
                Some((FRAME_INSET, FRAME_INSET))
            }
            (Some(n), None) if n.p == space => Some((n.x + n.w + MARGIN, n.y)),
            _ => None,
        };
        let origin = match hint {
            Some((ox, oy)) if !occupied.iter().any(|r| block(ox, oy).overlaps(*r)) => (ox, oy),
            _ => free,
        };
        for (slot, &n) in indexes.iter().enumerate() {
            let (col, row) = (slot % cols, slot / cols);
            new[n].x = origin.0 + (col as f64) * (cell_w + gap);
            new[n].y = origin.1 + (row as f64) * (cell_h + gap);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss
    )]

    #[test]
    fn every_creatable_kind_has_a_default_size() {
        for t in wrapt_boards_api::AGENT_TYPES {
            let (w, h) = default_size(t);
            assert!(*t == "connector" || (w > 0.0 && h > 0.0), "{t}");
        }
    }

    #[test]
    fn a_stroke_keeps_its_base_space_and_a_table_its_grid() {
        let d = |v: serde_json::Value| v.as_object().unwrap().clone();
        assert_eq!(
            default_size_of("stroke", &d(serde_json::json!({"bw": 80, "bh": 30}))),
            (80.0, 30.0)
        );
        assert_eq!(
            default_size_of(
                "table",
                &d(serde_json::json!({"cells": [["a", "b"], ["c", "d"], ["e", "f"], ["g", "h"]]}))
            ),
            (220.0, 176.0)
        );
        assert_eq!(
            default_size_of(
                "table",
                &d(serde_json::json!({"cells": [["a", "b"]], "widths": [100, 50]}))
            ),
            (150.0, 44.0)
        );
        assert_eq!(
            default_size_of("sticky", &d(serde_json::json!({}))),
            (150.0, 150.0)
        );
    }

    use wrapt_boards_api::GridSpec;

    use super::*;

    fn it(id: &str, t: &str, x: f64, y: f64, w: f64, h: f64, p: Option<&str>) -> BoardItem {
        BoardItem {
            id: id.to_owned(),
            t: t.to_owned(),
            x,
            y,
            w,
            h,
            p: p.map(str::to_owned),
            ..BoardItem::default()
        }
    }

    fn fresh(n: usize, p: Option<&str>) -> Vec<BoardItem> {
        (0..n)
            .map(|i| it(&format!("new{i:09}"), "sticky", 0.0, 0.0, 150.0, 150.0, p))
            .collect()
    }

    fn hint(near: Option<&str>, grid: Option<(u32, f64)>) -> Layout {
        Layout {
            near: near.map(str::to_owned),
            grid: grid.map(|(cols, gap)| GridSpec { cols, gap }),
        }
    }

    fn no_overlap(items: &[BoardItem], in_space: Option<&str>) {
        let r: Vec<Rect> = items
            .iter()
            .filter(|i| i.t != "connector" && i.p.as_deref() == in_space)
            .map(rect)
            .collect();
        for (a, ra) in r.iter().enumerate() {
            for rb in &r[a + 1..] {
                assert!(!ra.overlaps(*rb), "{ra:?} overlaps {rb:?}");
            }
        }
    }

    #[test]
    fn empty_board_starts_at_the_origin_in_rows_of_five() {
        let mut new = fresh(7, None);
        place(&mut new, &[true; 7], &[], None).unwrap();
        assert_eq!((new[0].x, new[0].y), (0.0, 0.0));
        assert_eq!((new[1].x, new[1].y), (174.0, 0.0));
        assert_eq!((new[5].x, new[5].y), (0.0, 174.0));
        no_overlap(&new, None);
    }

    #[test]
    fn without_a_hint_items_go_right_of_the_content() {
        let existing = vec![it(
            "aaaaaaaaaaaa",
            "sticky",
            100.0,
            50.0,
            200.0,
            200.0,
            None,
        )];
        let mut new = fresh(2, None);
        place(&mut new, &[true; 2], &existing, None).unwrap();
        assert_eq!((new[0].x, new[0].y), (340.0, 50.0));
        no_overlap(&[existing, new].concat(), None);
    }

    #[test]
    fn grid_hint_sets_columns_and_gap() {
        let mut new = fresh(4, None);
        place(
            &mut new,
            &[true; 4],
            &[],
            Some(&hint(None, Some((2, 10.0)))),
        )
        .unwrap();
        assert_eq!((new[1].x, new[1].y), (160.0, 0.0));
        assert_eq!((new[2].x, new[2].y), (0.0, 160.0));
        assert_eq!((new[3].x, new[3].y), (160.0, 160.0));
    }

    #[test]
    fn near_an_item_goes_to_its_right_unless_taken() {
        let a = it("aaaaaaaaaaaa", "sticky", 0.0, 0.0, 100.0, 100.0, None);
        let mut new = fresh(1, None);
        place(
            &mut new,
            &[true],
            std::slice::from_ref(&a),
            Some(&hint(Some("aaaaaaaaaaaa"), None)),
        )
        .unwrap();
        assert_eq!((new[0].x, new[0].y), (140.0, 0.0));
        // The spot to the right is occupied: the block moves right of all content.
        let blocker = it("bbbbbbbbbbbb", "sticky", 150.0, 20.0, 100.0, 100.0, None);
        let existing = vec![a, blocker];
        let mut new = fresh(1, None);
        place(
            &mut new,
            &[true],
            &existing,
            Some(&hint(Some("aaaaaaaaaaaa"), None)),
        )
        .unwrap();
        assert_eq!((new[0].x, new[0].y), (290.0, 0.0));
        no_overlap(&[existing, new].concat(), None);
    }

    #[test]
    fn near_a_frame_places_inside_it() {
        let frame = it("ffffffffffff", "frame", 500.0, 500.0, 360.0, 280.0, None);
        let mut new = fresh(2, None);
        place(
            &mut new,
            &[true; 2],
            std::slice::from_ref(&frame),
            Some(&hint(Some("ffffffffffff"), None)),
        )
        .unwrap();
        assert!(new.iter().all(|i| i.p.as_deref() == Some("ffffffffffff")));
        assert_eq!((new[0].x, new[0].y), (16.0, 16.0));
        // frame already holds a child at the hinted spot
        let child = it(
            "cccccccccccc",
            "sticky",
            16.0,
            16.0,
            150.0,
            150.0,
            Some("ffffffffffff"),
        );
        let existing = vec![frame, child];
        let mut new = fresh(1, None);
        place(
            &mut new,
            &[true],
            &existing,
            Some(&hint(Some("ffffffffffff"), None)),
        )
        .unwrap();
        assert_eq!((new[0].x, new[0].y), (206.0, 16.0));
    }

    #[test]
    fn children_of_a_new_frame_are_placed_in_its_space() {
        let mut new = fresh(2, Some("nnnnnnnnnnnn"));
        place(&mut new, &[true; 2], &[], None).unwrap();
        assert_eq!((new[0].x, new[0].y), (16.0, 16.0));
        no_overlap(&new, Some("nnnnnnnnnnnn"));
    }

    #[test]
    fn explicit_positions_are_kept_and_avoided() {
        let mut new = fresh(2, None);
        new[0].x = 0.0;
        new[0].y = 0.0;
        place(&mut new, &[false, true], &[], None).unwrap();
        assert_eq!((new[0].x, new[0].y), (0.0, 0.0));
        assert!(!rect(&new[0]).overlaps(rect(&new[1])));
    }

    #[test]
    fn connectors_are_not_placed() {
        let mut new = vec![it("cccccccccccc", "connector", 0.0, 0.0, 0.0, 0.0, None)];
        new.extend(fresh(1, None));
        place(&mut new, &[true, true], &[], None).unwrap();
        assert_eq!((new[0].x, new[0].y), (0.0, 0.0));
        assert_eq!((new[1].x, new[1].y), (0.0, 0.0));
    }

    #[test]
    fn unknown_near_is_invalid() {
        let mut new = fresh(1, None);
        let err = place(
            &mut new,
            &[true],
            &[],
            Some(&hint(Some("zzzzzzzzzzzz"), None)),
        )
        .unwrap_err();
        assert!(matches!(err, BoardsError::Invalid(_)));
    }

    /// Property-style: many seeded random boards, hints and batches never produce an overlap.
    #[test]
    fn placement_never_overlaps_on_random_boards() {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move |m: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % m
        };
        for case in 0..300 {
            let n_existing = next(12) as usize;
            let mut existing: Vec<BoardItem> = Vec::new();
            if next(3) == 0 {
                existing.push(it("ffffffffffff", "frame", 0.0, 0.0, 600.0, 400.0, None));
            }
            for k in 0..n_existing {
                let in_frame = existing.iter().any(|f| f.t == "frame") && next(2) == 0;
                existing.push(it(
                    &format!("old{k:09}"),
                    "sticky",
                    next(900) as f64,
                    next(600) as f64,
                    (20 + next(300)) as f64,
                    (20 + next(300)) as f64,
                    in_frame.then_some("ffffffffffff"),
                ));
            }
            let count = 1 + next(20) as usize;
            let mut new: Vec<BoardItem> = (0..count)
                .map(|k| {
                    it(
                        &format!("new{k:09}"),
                        "sticky",
                        0.0,
                        0.0,
                        (20 + next(250)) as f64,
                        (20 + next(250)) as f64,
                        None,
                    )
                })
                .collect();
            let near = match next(3) {
                0 => existing.first().map(|i| i.id.as_str()),
                _ => None,
            };
            let grid = (next(2) == 0).then(|| (1 + next(6) as u32, next(40) as f64));
            let layout = hint(near, grid);
            let flags = vec![true; count];
            place(&mut new, &flags, &existing, Some(&layout)).unwrap();
            let all: Vec<BoardItem> = [existing.clone(), new.clone()].concat();
            let spaces: Vec<Option<&str>> = vec![None, Some("ffffffffffff")];
            for space in spaces {
                // Existing items may overlap each other (humans); only new ones are held to it.
                let theirs: Vec<Rect> = all
                    .iter()
                    .filter(|i| i.p.as_deref() == space)
                    .filter(|i| existing.iter().any(|e| e.id == i.id))
                    .map(rect)
                    .collect();
                let mine: Vec<Rect> = new
                    .iter()
                    .filter(|i| i.p.as_deref() == space)
                    .map(rect)
                    .collect();
                for (a, ra) in mine.iter().enumerate() {
                    for rb in theirs.iter().chain(&mine[a + 1..]) {
                        assert!(!ra.overlaps(*rb), "case {case}: {ra:?} overlaps {rb:?}");
                    }
                }
            }
        }
    }
}
