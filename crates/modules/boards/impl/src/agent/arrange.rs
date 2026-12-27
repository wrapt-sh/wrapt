//! Layout helpers (ADR-0103 "As built (BD7c2)"): `arrange_items`, `place_item` and `fit_frame`
//! turn the caller's arguments and the board's current items into an ordinary [`AgentUpdate`].
//! The call keeps its **original** arguments (and the hashes in them) everywhere it is stored:
//! the proposal, the idempotency record and the edit record. The target positions are computed
//! when the call is applied, against the document the actor holds in its transaction, and the
//! resulting patches go through [`plan_update`](super::batch::plan_update) like any
//! `update_items` batch.
//!
//! Pure functions over `Vec<BoardItem>`.

use std::collections::HashMap;

use wrapt_boards_api::{
    AgentUpdate, ArrangeLayout, BoardItem, BoardsError, ItemPatch, LayoutWrite, MAX_BATCH_ITEMS,
    Side,
};
use wrapt_core::FieldError;

use super::batch::expect_conflicts;

/// What a helper call asks for, as patches.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Planned {
    /// The patches, each with the caller's `expect`. Empty when every item was skipped.
    pub update: AgentUpdate,
    /// Locked items left alone.
    pub skipped: Vec<String>,
}

fn bad(pointer: &str, code: &str, message: impl Into<String>) -> BoardsError {
    BoardsError::Invalid(vec![FieldError::new(pointer, code, message.into())])
}

/// A box in board coordinates: left, top, width, height.
type Rect = [f64; 4];

struct Space<'a> {
    by_id: HashMap<&'a str, &'a BoardItem>,
}

impl<'a> Space<'a> {
    fn new(items: &'a [BoardItem]) -> Self {
        Self {
            by_id: items.iter().map(|i| (i.id.as_str(), i)).collect(),
        }
    }

    /// The origin of the frame an item sits in (frames never nest).
    fn origin(&self, item: &BoardItem) -> (f64, f64) {
        item.p
            .as_deref()
            .and_then(|p| self.by_id.get(p))
            .filter(|f| f.t == "frame")
            .map_or((0.0, 0.0), |f| (f.x, f.y))
    }

    /// The item's axis-aligned world box. A rotated item (`r` degrees about its centre, as the
    /// engine's `rotatedBBox`) counts with the box that bounds its rotated shape, so layout
    /// leaves no overlap and a frame contains it.
    fn world(&self, item: &BoardItem) -> Rect {
        let (dx, dy) = self.origin(item);
        let (bw, bh) = bbox_size(item.w, item.h, item.r);
        [
            item.x + dx + (item.w - bw) / 2.0,
            item.y + dy + (item.h - bh) / 2.0,
            bw,
            bh,
        ]
    }

    /// The inset of the item's own `x, y` from its world box's top-left (zero unrotated).
    fn inset(item: &BoardItem) -> (f64, f64) {
        let (bw, bh) = bbox_size(item.w, item.h, item.r);
        ((item.w - bw) / 2.0, (item.h - bh) / 2.0)
    }
}

/// The size of the box bounding a `w` by `h` rectangle rotated by `degrees`.
fn bbox_size(w: f64, h: f64, degrees: f64) -> (f64, f64) {
    if !degrees.is_finite() || degrees % 360.0 == 0.0 {
        return (w, h);
    }
    let (sin, cos) = degrees.to_radians().sin_cos();
    (w * cos.abs() + h * sin.abs(), w * sin.abs() + h * cos.abs())
}

fn expect_of(refs: &[&wrapt_boards_api::ItemRef], id: &str) -> Option<String> {
    refs.iter()
        .find(|r| r.id == id)
        .and_then(|r| r.expect.clone())
}

fn patch(id: &str, expect: Option<String>) -> ItemPatch {
    ItemPatch {
        id: id.to_owned(),
        expect,
        ..ItemPatch::default()
    }
}

fn movable<'a>(space: &Space<'a>, id: &str, at: &str) -> Result<&'a BoardItem, BoardsError> {
    let item = space
        .by_id
        .get(id)
        .copied()
        .ok_or_else(|| bad(at, "not_found", "no such item on the board"))?;
    if item.t == "connector" {
        return Err(bad(at, "invalid", "a connector has no place of its own"));
    }
    Ok(item)
}

/// Plans a helper call against the board's `items`.
///
/// # Errors
/// [`BoardsError::Invalid`] or [`BoardsError::PreconditionRequired`] from
/// [`LayoutWrite::validate`] and for arguments the board does not allow;
/// [`BoardsError::EditConflict`] listing every stale or vanished item (checked first, nothing
/// is computed then); [`BoardsError::Conflict`] when no free place is found.
pub(crate) fn plan(write: &LayoutWrite, items: &[BoardItem]) -> Result<Planned, BoardsError> {
    write.validate()?;
    let refs = write.refs();
    let probes: Vec<ItemPatch> = refs
        .iter()
        .map(|r| patch(&r.id, r.expect.clone()))
        .collect();
    let conflicts = expect_conflicts(&probes, items);
    if !conflicts.is_empty() {
        return Err(BoardsError::EditConflict(conflicts));
    }
    let space = Space::new(items);
    let planned = match write {
        LayoutWrite::Arrange(a) => arrange(&space, &refs, &a.layout)?,
        LayoutWrite::Place(a) => place(&space, items, &refs, a)?,
        LayoutWrite::FitFrame(a) => fit_frame(&space, items, &refs, a)?,
    };
    debug_assert!(planned.update.patches.len() <= MAX_BATCH_ITEMS);
    Ok(planned)
}

fn positioned(id: &str, expect: Option<String>, x: f64, y: f64) -> ItemPatch {
    ItemPatch {
        x: Some(x),
        y: Some(y),
        ..patch(id, expect)
    }
}

// ---------------------------------------------------------------- arrange

fn arrange(
    space: &Space<'_>,
    refs: &[&wrapt_boards_api::ItemRef],
    layout: &ArrangeLayout,
) -> Result<Planned, BoardsError> {
    let mut active: Vec<&BoardItem> = Vec::new();
    let mut skipped = Vec::new();
    for (n, r) in refs.iter().enumerate() {
        let item = movable(space, &r.id, &format!("/items/{n}/id"))?;
        if item.lock {
            skipped.push(item.id.clone());
        } else {
            active.push(item);
        }
    }
    for (n, item) in active.iter().enumerate() {
        if item
            .p
            .as_deref()
            .is_some_and(|p| refs.iter().any(|r| r.id == p))
        {
            return Err(bad(
                &format!("/items/{n}"),
                "invalid",
                "a frame and its own children cannot be arranged together",
            ));
        }
    }
    let mut update = AgentUpdate::default();
    if active.is_empty() {
        return Ok(Planned { update, skipped });
    }
    let boxes: Vec<Rect> = active.iter().map(|i| space.world(i)).collect();
    let left = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
    let top = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
    let max_w = boxes.iter().map(|b| b[2]).fold(0.0, f64::max);
    let max_h = boxes.iter().map(|b| b[3]).fold(0.0, f64::max);
    let (mut cx, mut cy) = (left, top);
    for (n, (item, b)) in active.iter().zip(&boxes).enumerate() {
        let (x, y) = match layout {
            ArrangeLayout::Grid(g) => {
                let cols = usize::try_from(g.cols.max(1)).unwrap_or(1);
                #[allow(clippy::cast_precision_loss)]
                let (col, row) = ((n % cols) as f64, (n / cols) as f64);
                (left + col * (max_w + g.gap), top + row * (max_h + g.gap))
            }
            ArrangeLayout::Column(g) => {
                let at = (left, cy);
                cy += b[3] + g.gap;
                at
            }
            ArrangeLayout::Row(g) => {
                let at = (cx, top);
                cx += b[2] + g.gap;
                at
            }
        };
        // `x, y` is where the item's world box goes; the patch is the item's own x, y.
        let (dx, dy) = space.origin(item);
        let (ix, iy) = Space::inset(item);
        update.patches.push(positioned(
            &item.id,
            expect_of(refs, &item.id),
            x - dx - ix,
            y - dy - iy,
        ));
    }
    Ok(Planned { update, skipped })
}

// ---------------------------------------------------------------- place

fn overlaps(a: &Rect, b: &Rect) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

fn place(
    space: &Space<'_>,
    items: &[BoardItem],
    refs: &[&wrapt_boards_api::ItemRef],
    call: &wrapt_boards_api::PlaceItem,
) -> Result<Planned, BoardsError> {
    let item = movable(space, &call.item.id, "/item/id")?;
    if item.lock {
        return Err(bad("/item", "locked", "the item is locked"));
    }
    let near = movable(space, &call.near, "/near")?;
    if near.p.as_deref() == Some(item.id.as_str()) {
        return Err(bad("/near", "invalid", "the item is the frame of `near`"));
    }
    let nb = space.world(near);
    let (w, h) = {
        let b = space.world(item);
        (b[2], b[3])
    };
    let gap = call.gap;
    let obstacles: Vec<Rect> = items
        .iter()
        .filter(|o| o.t != "connector" && o.id != item.id && o.p.as_deref() != Some(&item.id))
        .filter(|o| (o.t == "frame") == (item.t == "frame"))
        .map(|o| space.world(o))
        .collect();
    let (mut x, mut y) = match call.side {
        Side::Right => (nb[0] + nb[2] + gap, nb[1]),
        Side::Left => (nb[0] - gap - w, nb[1]),
        Side::Above => (nb[0], nb[1] - gap - h),
        Side::Below => (nb[0], nb[1] + nb[3] + gap),
    };
    let mut settled = false;
    for _ in 0..=obstacles.len() + 1 {
        let me = [x, y, w, h];
        let Some(o) = obstacles.iter().find(|o| overlaps(&me, o)) else {
            settled = true;
            break;
        };
        match call.side {
            Side::Right => x = o[0] + o[2] + gap,
            Side::Left => x = o[0] - gap - w,
            Side::Above => y = o[1] - gap - h,
            Side::Below => y = o[1] + o[3] + gap,
        }
    }
    if !settled {
        return Err(BoardsError::Conflict(
            "no free place next to that item".to_owned(),
        ));
    }
    let (dx, dy) = space.origin(item);
    let (ix, iy) = Space::inset(item);
    let update = AgentUpdate {
        patches: vec![positioned(
            &item.id,
            expect_of(refs, &item.id),
            x - dx - ix,
            y - dy - iy,
        )],
        reason: None,
    };
    Ok(Planned {
        update,
        skipped: Vec::new(),
    })
}

// ---------------------------------------------------------------- fit_frame

fn fit_frame(
    space: &Space<'_>,
    items: &[BoardItem],
    refs: &[&wrapt_boards_api::ItemRef],
    call: &wrapt_boards_api::FitFrame,
) -> Result<Planned, BoardsError> {
    let frame = space
        .by_id
        .get(call.frame.id.as_str())
        .copied()
        .ok_or_else(|| bad("/frame/id", "not_found", "no such item on the board"))?;
    if frame.t != "frame" {
        return Err(bad("/frame/id", "invalid", "the item is not a frame"));
    }
    if frame.lock {
        return Err(bad("/frame", "locked", "the frame is locked"));
    }
    let mut children: Vec<&BoardItem> = Vec::new();
    for (n, r) in call.children.iter().enumerate() {
        let at = format!("/children/{n}");
        let child = space
            .by_id
            .get(r.id.as_str())
            .copied()
            .ok_or_else(|| bad(&at, "not_found", "no such item on the board"))?;
        if child.p.as_deref() != Some(frame.id.as_str()) {
            return Err(bad(&at, "invalid", "the item is not inside the frame"));
        }
        if child.lock {
            return Err(bad(&at, "locked", "a locked child cannot be rebased"));
        }
        children.push(child);
    }
    let unlisted: Vec<&str> = items
        .iter()
        .filter(|i| i.p.as_deref() == Some(frame.id.as_str()))
        .filter(|i| call.children.iter().all(|r| r.id != i.id))
        .map(|i| i.id.as_str())
        .take(5)
        .collect();
    if !unlisted.is_empty() {
        return Err(bad(
            "/children",
            "incomplete",
            format!(
                "list every child of the frame (they are rebased together); missing: {}",
                unlisted.join(", ")
            ),
        ));
    }
    let boxes: Vec<Rect> = children.iter().map(|c| space.world(c)).collect();
    let pad = call.padding;
    let left = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min) - pad;
    let top = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min) - pad;
    let right = boxes
        .iter()
        .map(|b| b[0] + b[2])
        .fold(f64::NEG_INFINITY, f64::max)
        + pad;
    let bottom = boxes
        .iter()
        .map(|b| b[1] + b[3])
        .fold(f64::NEG_INFINITY, f64::max)
        + pad;
    let mut patches = vec![ItemPatch {
        x: Some(left),
        y: Some(top),
        w: Some(right - left),
        h: Some(bottom - top),
        ..patch(&frame.id, expect_of(refs, &frame.id))
    }];
    for (child, b) in children.iter().zip(&boxes) {
        let (ix, iy) = Space::inset(child);
        patches.push(positioned(
            &child.id,
            expect_of(refs, &child.id),
            b[0] - left - ix,
            b[1] - top - iy,
        ));
    }
    Ok(Planned {
        update: AgentUpdate {
            patches,
            reason: None,
        },
        skipped: Vec::new(),
    })
}
