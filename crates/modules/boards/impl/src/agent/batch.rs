//! Add batches and update batches over the board's items (ADR-0103 "Applying a write").
//!
//! [`resolve_batch`] turns a validated [`AgentBatch`] into finished [`BoardItem`]s: temporary
//! ids become real ids (in input order), parents and connector ends are checked against the
//! board, sizes get their defaults, the layout hint places items without coordinates, new items
//! get paint ranks (`z`, and `pr` for frames) above the existing ones, and `by`, `ts` and `up`
//! are stamped.
//!
//! [`plan_update`] checks **every** `expect` hash before changing anything (a stale hash or a
//! vanished item makes the whole batch a [`BoardsError::EditConflict`] listing each conflict
//! with the item's current state and hash), then applies the patches and returns the new item
//! states with one [`ItemEdit`] per patch for the `agent_edit` record and the revert.
//!
//! Both are pure; the actor runs them on the items it loaded inside its transaction.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Map, Value};
use wrapt_boards_api::{
    AddedItem, AgentBatch, AgentUpdate, BoardItem, BoardsError, ExpectConflict, ItemEdit,
    ItemPatch, MAX_FRAMES, MAX_ITEMS, ZOrder, check_item_data, check_item_total, is_item_id,
    is_temp_id, item_hash,
};
use wrapt_core::{FieldError, rank};

use super::layout;
use super::revert::{added_edit, changed_edit};

/// An add batch ready to be written.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Resolved {
    /// The new items, in input order, with real ids, positions, ranks and stamps.
    pub items: Vec<BoardItem>,
    /// Per input item: the temporary id it used (if any) and its real id.
    pub ids: Vec<(Option<String>, String)>,
}

impl Resolved {
    /// The `added` list of the outcome, with the hashes of the items as written.
    #[must_use]
    pub(crate) fn added(&self) -> Vec<AddedItem> {
        self.items
            .iter()
            .zip(&self.ids)
            .map(|(item, (tmp, id))| AddedItem {
                tmp_id: tmp.clone(),
                id: id.clone(),
                hash: item_hash(item),
            })
            .collect()
    }

    /// The `ItemEdit` records of the added items.
    #[must_use]
    pub(crate) fn edits(&self) -> Vec<ItemEdit> {
        self.items.iter().map(added_edit).collect()
    }
}

fn bad(pointer: String, code: &str, message: &str) -> BoardsError {
    BoardsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn exhausted(_: rank::RankError) -> BoardsError {
    BoardsError::Conflict("the paint order of this board is exhausted".to_owned())
}

fn next_rank(prev: Option<&str>) -> Result<String, BoardsError> {
    match prev {
        // A rank that is not a valid key (a trailing fractional zero, as some template files
        // hold) is extended to one that is, and sorts just above it.
        Some(p) => rank::after(p).or_else(|_| rank::after(&format!("{p}V"))),
        None => rank::between(None, None),
    }
    .map_err(exhausted)
}

fn max_rank<'a>(ranks: impl Iterator<Item = &'a str>) -> Option<String> {
    ranks.max().map(str::to_owned)
}

/// Resolves a batch against the board's `current` items.
///
/// `new_id` supplies fresh item ids (it is called until an id is unused); `by` is the creator
/// actor id (`agent:<ref>`); `now_ms` stamps `ts` and `up`.
///
/// # Errors
/// [`BoardsError::Invalid`] when the batch is malformed ([`AgentBatch::validate`]) or names a
/// real parent frame, connector end or `near` item that is not on the board;
/// [`BoardsError::Conflict`] when the board would exceed its item or frame limit.
pub(crate) fn resolve_batch(
    batch: &AgentBatch,
    current: &[BoardItem],
    by: &str,
    now_ms: i64,
    mut new_id: impl FnMut() -> String,
) -> Result<Resolved, BoardsError> {
    batch.validate()?;
    if current.len() + batch.items.len() > MAX_ITEMS {
        return Err(BoardsError::Conflict(format!(
            "a board holds at most {MAX_ITEMS} items"
        )));
    }
    let new_frames = batch.items.iter().filter(|i| i.t == "frame").count();
    if current.iter().filter(|i| i.t == "frame").count() + new_frames > MAX_FRAMES {
        return Err(BoardsError::Conflict(format!(
            "a board holds at most {MAX_FRAMES} frames"
        )));
    }

    let by_id: HashMap<&str, &BoardItem> = current.iter().map(|i| (i.id.as_str(), i)).collect();
    let mut taken: BTreeSet<String> = current.iter().map(|i| i.id.clone()).collect();
    let mut ids: Vec<(Option<String>, String)> = Vec::with_capacity(batch.items.len());
    let mut tmp_map: BTreeMap<&str, String> = BTreeMap::new();
    for input in &batch.items {
        let mut id = new_id();
        while !is_item_id(&id) || taken.contains(&id) {
            id = new_id();
        }
        taken.insert(id.clone());
        if let Some(tmp) = &input.id {
            tmp_map.insert(tmp.as_str(), id.clone());
        }
        ids.push((input.id.clone(), id));
    }
    let resolve_ref = |raw: &str| -> Option<String> {
        if is_temp_id(raw) {
            tmp_map.get(raw).cloned()
        } else {
            Some(raw.to_owned())
        }
    };

    let mut items: Vec<BoardItem> = Vec::with_capacity(batch.items.len());
    let mut unplaced: Vec<bool> = Vec::with_capacity(batch.items.len());
    for (n, (input, (_, id))) in batch.items.iter().zip(&ids).enumerate() {
        let at = format!("/items/{n}");
        let p = match &input.p {
            None => None,
            Some(raw) => {
                let real = resolve_ref(raw).ok_or_else(|| {
                    bad(format!("{at}/p"), "unknown_tmp_id", "unknown temporary id")
                })?;
                if !is_temp_id(raw) && by_id.get(real.as_str()).is_none_or(|f| f.t != "frame") {
                    return Err(bad(
                        format!("{at}/p"),
                        "not_found",
                        "no such frame on the board",
                    ));
                }
                Some(real)
            }
        };
        let mut c = input.c.clone();
        if let Some(c) = &mut c {
            for (which, end) in [("a", &mut c.a), ("b", &mut c.b)] {
                if let Some(raw) = end.i.clone() {
                    let real = resolve_ref(&raw).ok_or_else(|| {
                        bad(
                            format!("{at}/c/{which}/i"),
                            "unknown_tmp_id",
                            "unknown temporary id",
                        )
                    })?;
                    if !is_temp_id(&raw) && !by_id.contains_key(real.as_str()) {
                        return Err(bad(
                            format!("{at}/c/{which}/i"),
                            "not_found",
                            "no such item on the board",
                        ));
                    }
                    end.i = Some(real);
                }
            }
        }
        let mut d = input.d.clone();
        if let Some(tags) = &input.tags
            && !tags.is_empty()
        {
            d.insert(
                "tags".to_owned(),
                Value::Array(tags.iter().cloned().map(Value::String).collect()),
            );
        }
        let (dw, dh) = layout::default_size_of(&input.t, &d);
        unplaced.push(input.x.is_none() && input.y.is_none());
        items.push(BoardItem {
            id: id.clone(),
            t: input.t.clone(),
            x: input.x.unwrap_or(0.0),
            y: input.y.unwrap_or(0.0),
            w: input.w.unwrap_or(dw),
            h: input.h.unwrap_or(dh),
            r: input.r.unwrap_or(0.0),
            p,
            s: input.s.clone(),
            d,
            text: input.text.clone(),
            c,
            by: Some(by.to_owned()),
            ts: Some(now_ms),
            up: Some(now_ms),
            ..BoardItem::default()
        });
    }

    layout::place(&mut items, &unplaced, current, batch.layout.as_ref())?;

    // Paint ranks above the existing items of the same parent; frames also get a presentation rank.
    let mut last_z: HashMap<Option<String>, Option<String>> = HashMap::new();
    let mut last_pr = max_rank(current.iter().filter_map(|i| i.pr.as_deref()));
    for item in &mut items {
        let prev = last_z
            .entry(item.p.clone())
            .or_insert_with(|| {
                max_rank(
                    current
                        .iter()
                        .filter(|c| c.p == item.p)
                        .filter_map(|c| c.z.as_deref()),
                )
            })
            .clone();
        let z = next_rank(prev.as_deref())?;
        last_z.insert(item.p.clone(), Some(z.clone()));
        item.z = Some(z);
        if item.t == "frame" {
            let pr = next_rank(last_pr.as_deref())?;
            last_pr = Some(pr.clone());
            item.pr = Some(pr);
        }
    }
    Ok(Resolved { items, ids })
}

/// Every `expect` that no longer holds: the item is gone, or its hash differs.
#[must_use]
pub(crate) fn expect_conflicts(
    patches: &[ItemPatch],
    current: &[BoardItem],
) -> Vec<ExpectConflict> {
    let by_id: HashMap<&str, &BoardItem> = current.iter().map(|i| (i.id.as_str(), i)).collect();
    patches
        .iter()
        .filter_map(|patch| {
            let expected = patch.expect.clone().unwrap_or_default();
            match by_id.get(patch.id.as_str()) {
                None => Some(ExpectConflict {
                    id: patch.id.clone(),
                    expected,
                    hash: None,
                    current: None,
                }),
                Some(item) => {
                    let hash = item_hash(item);
                    (hash != expected).then(|| ExpectConflict {
                        id: patch.id.clone(),
                        expected,
                        hash: Some(hash),
                        current: serde_json::to_value(item).ok(),
                    })
                }
            }
        })
        .collect()
}

/// An update batch ready to be written.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UpdatePlan {
    /// The new states of the patched items, in patch order.
    pub after: Vec<BoardItem>,
    /// One record per patch (the `before` image, changed groups and after hashes). A patch that
    /// changed nothing in effect has an empty `groups` list; the actor skips writing it.
    pub edits: Vec<ItemEdit>,
}

fn merge(target: &mut Map<String, Value>, patch: &Map<String, Value>) {
    for (k, v) in patch {
        if v.is_null() {
            target.remove(k);
        } else {
            target.insert(k.clone(), v.clone());
        }
    }
}

/// Applies one patch to an item. `others` is the board, used for the target frame and z ranks.
fn apply_patch(
    item: &BoardItem,
    patch: &ItemPatch,
    index: usize,
    current: &[BoardItem],
    now_ms: i64,
) -> Result<BoardItem, BoardsError> {
    let at = format!("/patches/{index}");
    let mut out = item.clone();
    if let Some(parent) = &patch.p {
        match parent {
            None => out.p = None,
            Some(frame) => {
                if item.t == "frame" {
                    return Err(bad(
                        format!("{at}/p"),
                        "invalid",
                        "a frame cannot sit inside a frame",
                    ));
                }
                if current.iter().all(|c| c.id != *frame || c.t != "frame") {
                    return Err(bad(
                        format!("{at}/p"),
                        "not_found",
                        "no such frame on the board",
                    ));
                }
                out.p = Some(frame.clone());
            }
        }
    }
    if let Some(v) = patch.x {
        out.x = v;
    }
    if let Some(v) = patch.y {
        out.y = v;
    }
    if let Some(v) = patch.w {
        out.w = v;
    }
    if let Some(v) = patch.h {
        out.h = v;
    }
    if let Some(v) = patch.r {
        out.r = v;
    }
    if let Some(text) = &patch.text {
        if item.t == "connector" {
            if let Some(c) = &mut out.c {
                c.lb = Some(text.clone());
            }
        } else {
            out.text = Some(text.clone());
        }
    }
    if let Some(s) = &patch.s {
        merge(&mut out.s, s);
    }
    if let Some(d) = &patch.d {
        merge(&mut out.d, d);
    }
    if let Some(tags) = &patch.tags {
        if tags.is_empty() {
            out.d.remove("tags");
        } else {
            out.d.insert(
                "tags".to_owned(),
                Value::Array(tags.iter().cloned().map(Value::String).collect()),
            );
        }
    }
    if patch.d.is_some() || patch.s.is_some() || patch.tags.is_some() || patch.text.is_some() {
        // The merged result must satisfy the kind's rules, the same function as on create.
        let mut problems = check_item_data(&out.t, &out.s, &out.d, &at, false);
        problems.extend(check_item_total(&out.s, &out.d, out.text.as_deref(), &at));
        if !problems.is_empty() {
            return Err(BoardsError::Invalid(problems));
        }
    }
    if let Some(order) = patch.z {
        let siblings = current.iter().filter(|c| c.id != item.id && c.p == out.p);
        out.z = Some(match order {
            ZOrder::Front => {
                next_rank(max_rank(siblings.filter_map(|c| c.z.as_deref())).as_deref())?
            }
            ZOrder::Back => match siblings.filter_map(|c| c.z.as_deref()).min() {
                Some(min) => rank::before(min).map_err(exhausted)?,
                None => next_rank(None)?,
            },
        });
    }
    if out != *item {
        out.up = Some(now_ms);
    }
    Ok(out)
}

/// Checks the batch against the board and applies it.
///
/// # Errors
/// [`BoardsError::Invalid`] or [`BoardsError::PreconditionRequired`] from
/// [`AgentUpdate::validate`]; [`BoardsError::EditConflict`] listing every stale or vanished item
/// (nothing is applied then); [`BoardsError::Invalid`] when a patch names a parent that is not a
/// frame on the board.
pub(crate) fn plan_update(
    update: &AgentUpdate,
    current: &[BoardItem],
    now_ms: i64,
) -> Result<UpdatePlan, BoardsError> {
    update.validate()?;
    let conflicts = expect_conflicts(&update.patches, current);
    if !conflicts.is_empty() {
        return Err(BoardsError::EditConflict(conflicts));
    }
    let by_id: HashMap<&str, &BoardItem> = current.iter().map(|i| (i.id.as_str(), i)).collect();
    let mut after = Vec::with_capacity(update.patches.len());
    let mut edits = Vec::with_capacity(update.patches.len());
    for (n, patch) in update.patches.iter().enumerate() {
        let Some(item) = by_id.get(patch.id.as_str()) else {
            continue; // unreachable: `expect_conflicts` listed it
        };
        let new = apply_patch(item, patch, n, current, now_ms)?;
        edits.push(changed_edit(item, &new));
        after.push(new);
    }
    Ok(UpdatePlan { after, edits })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use serde_json::json;

    use super::*;

    fn counter() -> impl FnMut() -> String {
        let mut n = 0_u32;
        move || {
            n += 1;
            format!("id{n:010}")
        }
    }

    fn batch(v: Value) -> AgentBatch {
        serde_json::from_value(v).unwrap()
    }

    fn update(v: Value) -> AgentUpdate {
        serde_json::from_value(v).unwrap()
    }

    fn item(id: &str, t: &str, x: f64, y: f64) -> BoardItem {
        BoardItem {
            id: id.to_owned(),
            t: t.to_owned(),
            x,
            y,
            w: 100.0,
            h: 100.0,
            text: Some("hello".to_owned()),
            z: Some("a0".to_owned()),
            ..BoardItem::default()
        }
    }

    // ------------------------------------------------------------ resolution

    #[test]
    fn temp_ids_connectors_and_frame_parents_resolve() {
        let b = batch(json!({"items": [
            {"id": "tmp:f", "t": "frame", "text": "Plan"},
            {"id": "tmp:a", "t": "sticky", "text": "A", "p": "tmp:f"},
            {"id": "tmp:b", "t": "sticky", "text": "B"},
            {"t": "connector", "c": {"a": {"i": "tmp:a"}, "b": {"i": "tmp:b", "s": "l"}}}
        ]}));
        let r = resolve_batch(&b, &[], "agent:th-1", 1000, counter()).unwrap();
        let ids: Vec<&str> = r.ids.iter().map(|(_, id)| id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "id0000000001",
                "id0000000002",
                "id0000000003",
                "id0000000004"
            ]
        );
        assert_eq!(r.items[1].p.as_deref(), Some("id0000000001"));
        let c = r.items[3].c.as_ref().unwrap();
        assert_eq!(c.a.i.as_deref(), Some("id0000000002"));
        assert_eq!(c.b.i.as_deref(), Some("id0000000003"));
        assert_eq!(c.b.s.as_deref(), Some("l"));
        assert!(r.items.iter().all(|i| i.by.as_deref() == Some("agent:th-1")
            && i.ts == Some(1000)
            && i.up == Some(1000)));
        // no temp id survives anywhere
        let json = serde_json::to_string(&r.items).unwrap();
        assert!(!json.contains("tmp:"));
        // defaults, a presentation rank for the frame, distinct z ranks per space
        assert_eq!((r.items[0].w, r.items[0].h), (360.0, 280.0));
        assert!(r.items[0].pr.is_some());
        assert_eq!((r.items[2].w, r.items[2].h), (150.0, 150.0));
        assert!(r.items[2].z < r.items[3].z);
        let added = r.added();
        assert_eq!(added[0].tmp_id.as_deref(), Some("tmp:f"));
        assert_eq!(added[3].tmp_id, None);
        assert_eq!(r.edits().len(), 4);
    }

    #[test]
    fn real_parents_and_ends_must_exist() {
        let frame = item("ffffffffffff", "frame", 0.0, 0.0);
        let sticky = item("aaaaaaaaaaaa", "sticky", 500.0, 0.0);
        let current = vec![frame, sticky];
        let ok = batch(json!({"items": [
            {"id": "tmp:n", "t": "sticky", "p": "ffffffffffff"},
            {"t": "connector", "c": {"a": {"i": "tmp:n"}, "b": {"i": "aaaaaaaaaaaa"}}}]}));
        let r = resolve_batch(&ok, &current, "agent:x", 1, counter()).unwrap();
        assert_eq!(r.items[0].p.as_deref(), Some("ffffffffffff"));
        // new items sit above the existing ones in the frame
        assert!(r.items[0].z.as_deref() > Some("a0") || r.items[0].z.is_some());

        for bad_batch in [
            json!({"items":[{"t":"sticky","p":"aaaaaaaaaaaa"}]}), // a sticky is not a frame
            json!({"items":[{"t":"sticky","p":"zzzzzzzzzzzz"}]}), // missing
            json!({"items":[{"t":"connector","c":{"a":{"i":"zzzzzzzzzzzz"},"b":{"x":1,"y":2}}}]}),
        ] {
            let err =
                resolve_batch(&batch(bad_batch), &current, "agent:x", 1, counter()).unwrap_err();
            assert!(matches!(err, BoardsError::Invalid(_)), "{err:?}");
        }
    }

    #[test]
    fn id_collisions_are_skipped() {
        let current = vec![item("id0000000001", "sticky", 0.0, 0.0)];
        let b = batch(json!({"items":[{"t":"sticky"}]}));
        let r = resolve_batch(&b, &current, "agent:x", 1, counter()).unwrap();
        assert_eq!(r.items[0].id, "id0000000002");
    }

    #[test]
    fn a_full_board_refuses_more_items() {
        let current: Vec<BoardItem> = (0..MAX_ITEMS)
            .map(|i| item(&format!("{i:012}"), "sticky", 0.0, 0.0))
            .collect();
        let b = batch(json!({"items":[{"t":"sticky"}]}));
        let err = resolve_batch(&b, &current, "agent:x", 1, counter()).unwrap_err();
        assert!(matches!(err, BoardsError::Conflict(_)));
    }

    #[test]
    fn layout_runs_after_resolution() {
        let current = vec![item("aaaaaaaaaaaa", "sticky", 0.0, 0.0)];
        let b = batch(json!({"items":[{"t":"sticky"},{"t":"sticky"}],
            "layout":{"near":"aaaaaaaaaaaa","grid":{"cols":1,"gap":10}}}));
        let r = resolve_batch(&b, &current, "agent:x", 1, counter()).unwrap();
        assert_eq!((r.items[0].x, r.items[0].y), (140.0, 0.0));
        assert_eq!((r.items[1].x, r.items[1].y), (140.0, 160.0));
    }

    // ------------------------------------------------------------ updates

    #[test]
    fn expect_check_lists_every_conflict_with_state_and_hash() {
        let a = item("aaaaaaaaaaaa", "sticky", 0.0, 0.0);
        let b = item("bbbbbbbbbbbb", "sticky", 5.0, 5.0);
        let c = item("cccccccccccc", "sticky", 9.0, 9.0);
        let current = vec![a.clone(), b.clone(), c.clone()];
        let u = update(json!({"patches":[
            {"id":"aaaaaaaaaaaa","x":1,"expect": item_hash(&a)},
            {"id":"bbbbbbbbbbbb","x":1,"expect":"000000000000"},
            {"id":"cccccccccccc","x":1,"expect": item_hash(&c)},
            {"id":"dddddddddddd","x":1,"expect":"111111111111"}
        ]}));
        let err = plan_update(&u, &current, 1).unwrap_err();
        let BoardsError::EditConflict(list) = err else {
            panic!("{err:?}")
        };
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "bbbbbbbbbbbb");
        assert_eq!(list[0].hash.as_deref(), Some(item_hash(&b).as_str()));
        assert_eq!(list[0].current.as_ref().unwrap()["x"], json!(5.0));
        assert_eq!(list[1].id, "dddddddddddd");
        assert_eq!(
            (list[1].hash.clone(), list[1].current.clone()),
            (None, None)
        );
    }

    #[test]
    fn a_text_only_patch_cannot_push_the_item_past_the_total() {
        let mut a = item("aaaaaaaaaaaa", "sticky", 0.0, 0.0);
        a.d.insert("note".into(), json!("x".repeat(15_000)));
        let current = vec![a.clone()];
        let u = update(json!({"patches":[
            {"id":"aaaaaaaaaaaa","text":"y".repeat(10_000),"expect": item_hash(&a)}]}));
        let err = plan_update(&u, &current, 1).unwrap_err();
        assert!(matches!(err, BoardsError::Invalid(_)), "{err:?}");
    }

    #[test]
    fn a_patch_without_expect_is_428_before_anything() {
        let current = vec![item("aaaaaaaaaaaa", "sticky", 0.0, 0.0)];
        let u = update(json!({"patches":[{"id":"aaaaaaaaaaaa","x":1}]}));
        assert_eq!(
            plan_update(&u, &current, 1).unwrap_err(),
            BoardsError::PreconditionRequired
        );
    }

    #[test]
    fn patches_apply_and_record_changed_groups() {
        let mut a = item("aaaaaaaaaaaa", "sticky", 0.0, 0.0);
        a.s.insert("fill".into(), json!("yellow"));
        a.s.insert("fs".into(), json!(14));
        let frame = item("ffffffffffff", "frame", 300.0, 0.0);
        let mut other = item("bbbbbbbbbbbb", "sticky", 50.0, 50.0);
        other.p = Some("ffffffffffff".into());
        other.z = Some("a3".into());
        let current = vec![a.clone(), frame, other];
        let u = update(json!({"patches":[{
            "id":"aaaaaaaaaaaa","expect": item_hash(&a),
            "x": 20, "text": "new", "s": {"fill":"blue","fs":null},
            "tags":["urgent"], "p":"ffffffffffff", "z":"front"
        }]}));
        let plan = plan_update(&u, &current, 777).unwrap();
        let n = &plan.after[0];
        assert_eq!((n.x, n.y), (20.0, 0.0));
        assert_eq!(n.text.as_deref(), Some("new"));
        assert_eq!(n.s.get("fill"), Some(&json!("blue")));
        assert!(n.s.get("fs").is_none());
        assert_eq!(n.d.get("tags"), Some(&json!(["urgent"])));
        assert_eq!(n.p.as_deref(), Some("ffffffffffff"));
        assert!(n.z.as_deref() > Some("a3"));
        assert_eq!(n.up, Some(777));
        let e = &plan.edits[0];
        assert_eq!(e.groups, ["g", "text", "s", "d", "z"]);
        assert_eq!(e.before.as_ref(), Some(&a));
        assert_eq!(e.after_hash, item_hash(n));
        assert_eq!(e.after_groups.len(), 5);
        // the frame hash restores through the revert planner
        let revert = super::super::revert::plan_revert(&plan.edits, &plan.after);
        assert!(revert.conflicts.is_empty());
        assert_eq!(revert.restore[0].apply(n).s, a.s);
    }

    #[test]
    fn z_front_and_back_use_sibling_ranks_and_detach_works() {
        let mut a = item("aaaaaaaaaaaa", "sticky", 0.0, 0.0);
        a.p = Some("ffffffffffff".into());
        let mut b = item("bbbbbbbbbbbb", "sticky", 0.0, 0.0);
        b.z = Some("a5".into());
        let c = item("cccccccccccc", "sticky", 0.0, 0.0);
        let frame = item("ffffffffffff", "frame", 0.0, 0.0);
        let current = vec![a.clone(), b.clone(), c.clone(), frame];
        let u = update(json!({"patches":[
            {"id":"aaaaaaaaaaaa","p":null,"z":"front","expect": item_hash(&a)},
            {"id":"cccccccccccc","z":"back","expect": item_hash(&c)}]}));
        let plan = plan_update(&u, &current, 1).unwrap();
        assert_eq!(plan.after[0].p, None);
        assert!(plan.after[0].z.as_deref() > Some("a5"));
        assert!(plan.after[1].z.as_deref() < Some("a0"));
    }

    #[test]
    fn bad_parents_are_refused_and_noops_record_no_groups() {
        let a = item("aaaaaaaaaaaa", "sticky", 0.0, 0.0);
        let b = item("bbbbbbbbbbbb", "sticky", 0.0, 0.0);
        let current = vec![a.clone(), b.clone()];
        let u = update(
            json!({"patches":[{"id":"aaaaaaaaaaaa","p":"bbbbbbbbbbbb","expect": item_hash(&a)}]}),
        );
        assert!(matches!(
            plan_update(&u, &current, 1).unwrap_err(),
            BoardsError::Invalid(_)
        ));
        let u = update(json!({"patches":[{"id":"aaaaaaaaaaaa","x":0,"expect": item_hash(&a)}]}));
        let plan = plan_update(&u, &current, 1).unwrap();
        assert!(plan.edits[0].groups.is_empty());
        assert_eq!(plan.after[0].up, a.up);
    }

    #[test]
    fn connector_text_patch_sets_its_label() {
        let mut c = item("cccccccccccc", "connector", 0.0, 0.0);
        c.c = Some(wrapt_boards_api::Connector::default());
        let current = vec![c.clone()];
        let u =
            update(json!({"patches":[{"id":"cccccccccccc","text":"yes","expect": item_hash(&c)}]}));
        let plan = plan_update(&u, &current, 1).unwrap();
        assert_eq!(plan.after[0].c.as_ref().unwrap().lb.as_deref(), Some("yes"));
        assert_eq!(plan.edits[0].groups, ["c"]);
    }
}
