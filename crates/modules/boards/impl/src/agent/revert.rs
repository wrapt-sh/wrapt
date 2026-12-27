//! Field groups and revert planning (ADR-0103 "Revert").
//!
//! An applied batch is stored as a list of [`ItemEdit`]s. To undo it, [`plan_revert`] compares
//! every edited item with the board as it is **now**:
//!
//! - a changed item: each field group the batch changed (`g`, `text`, `s`, `d`, `z`, `lock`,
//!   `pr`, `c`) whose current hash still equals the batch's after-hash for that group is
//!   restored from the `before` image; a group people changed since is a `changed_since`
//!   conflict and stays as it is; an item that no longer exists is a `deleted` conflict;
//! - an added item: removed only when its whole-item hash still equals the batch's after-hash
//!   (untouched since); otherwise a `changed_since` conflict; an added item that is already gone
//!   is skipped; an added frame that people put new children into is a `has_new_children`
//!   conflict, so the revert never orphans or deletes content that is not the agent's.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use wrapt_boards_api::{
    BoardItem, FIELD_GROUPS, ItemEdit, RevertConflict, canonical_json, item_hash, short_hash,
};

/// The JSON a field group of an item is hashed over.
fn group_value(item: &BoardItem, group: &str) -> Value {
    match group {
        "g" => json!([item.x, item.y, item.w, item.h, item.r, item.p]),
        "text" => json!(item.text),
        "s" => Value::Object(item.s.clone()),
        "d" => Value::Object(item.d.clone()),
        "z" => json!(item.z),
        "lock" => json!(item.lock),
        "pr" => json!(item.pr),
        "c" => serde_json::to_value(&item.c).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// The hash of one field group of an item (12 hex characters), stable across key order.
#[must_use]
pub(crate) fn group_hash(item: &BoardItem, group: &str) -> String {
    short_hash(&canonical_json(&group_value(item, group)))
}

/// The field groups whose value differs between two states of an item.
#[must_use]
pub(crate) fn changed_groups(before: &BoardItem, after: &BoardItem) -> Vec<String> {
    FIELD_GROUPS
        .iter()
        .filter(|g| group_hash(before, g) != group_hash(after, g))
        .map(|g| (*g).to_owned())
        .collect()
}

/// Copies one field group from `from` into `target`.
pub(crate) fn restore_group(target: &mut BoardItem, from: &BoardItem, group: &str) {
    match group {
        "g" => {
            target.x = from.x;
            target.y = from.y;
            target.w = from.w;
            target.h = from.h;
            target.r = from.r;
            target.p.clone_from(&from.p);
        }
        "text" => target.text.clone_from(&from.text),
        "s" => target.s.clone_from(&from.s),
        "d" => target.d.clone_from(&from.d),
        "z" => target.z.clone_from(&from.z),
        "lock" => target.lock = from.lock,
        "pr" => target.pr.clone_from(&from.pr),
        "c" => target.c.clone_from(&from.c),
        _ => {}
    }
}

/// The record of a changed item: `before` is its state before the batch, `after` right after.
#[must_use]
pub(crate) fn changed_edit(before: &BoardItem, after: &BoardItem) -> ItemEdit {
    let groups = changed_groups(before, after);
    let after_groups = groups
        .iter()
        .map(|g| (g.clone(), group_hash(after, g)))
        .collect();
    ItemEdit {
        id: after.id.clone(),
        before: Some(before.clone()),
        groups,
        after_groups,
        after_hash: item_hash(after),
    }
}

/// The record of an added item.
#[must_use]
pub(crate) fn added_edit(item: &BoardItem) -> ItemEdit {
    ItemEdit {
        id: item.id.clone(),
        before: None,
        groups: Vec::new(),
        after_groups: std::collections::BTreeMap::new(),
        after_hash: item_hash(item),
    }
}

/// Field groups of one item to restore.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Restore {
    /// The item id.
    pub id: String,
    /// The groups to copy back from `before`.
    pub groups: Vec<String>,
    /// The item as it was before the batch.
    pub before: BoardItem,
}

impl Restore {
    /// The item as it is after the restore, given its current state.
    #[must_use]
    pub(crate) fn apply(&self, current: &BoardItem) -> BoardItem {
        let mut out = current.clone();
        for g in &self.groups {
            restore_group(&mut out, &self.before, g);
        }
        out
    }
}

/// What a revert will do.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct RevertPlan {
    /// Items to restore, in the batch's order.
    pub restore: Vec<Restore>,
    /// Added items to remove.
    pub remove: Vec<String>,
    /// What stays as it is.
    pub conflicts: Vec<RevertConflict>,
}

impl RevertPlan {
    /// Whether the revert changes nothing.
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.restore.is_empty() && self.remove.is_empty()
    }
}

fn conflict(id: &str, group: Option<&str>, reason: &str) -> RevertConflict {
    RevertConflict {
        id: id.to_owned(),
        group: group.map(str::to_owned),
        reason: reason.to_owned(),
    }
}

/// Plans the undo of `edits` against the board's `current` items.
#[must_use]
pub(crate) fn plan_revert(edits: &[ItemEdit], current: &[BoardItem]) -> RevertPlan {
    let by_id: std::collections::HashMap<&str, &BoardItem> =
        current.iter().map(|i| (i.id.as_str(), i)).collect();
    let added: BTreeSet<&str> = edits
        .iter()
        .filter(|e| e.before.is_none())
        .map(|e| e.id.as_str())
        .collect();
    let mut plan = RevertPlan::default();
    for edit in edits {
        let now = by_id.get(edit.id.as_str()).copied();
        match (&edit.before, now) {
            (None, None) => {}
            (None, Some(item)) => {
                if item_hash(item) != edit.after_hash {
                    plan.conflicts
                        .push(conflict(&edit.id, None, "changed_since"));
                } else if item.t == "frame"
                    && current.iter().any(|c| {
                        c.p.as_deref() == Some(item.id.as_str()) && !added.contains(c.id.as_str())
                    })
                {
                    plan.conflicts
                        .push(conflict(&edit.id, None, "has_new_children"));
                } else {
                    plan.remove.push(edit.id.clone());
                }
            }
            (Some(_), None) => plan.conflicts.push(conflict(&edit.id, None, "deleted")),
            (Some(before), Some(item)) => {
                let mut groups = Vec::new();
                for g in &edit.groups {
                    let expected = edit.after_groups.get(g);
                    if expected.is_some_and(|h| *h == group_hash(item, g)) {
                        groups.push(g.clone());
                    } else {
                        plan.conflicts
                            .push(conflict(&edit.id, Some(g), "changed_since"));
                    }
                }
                if !groups.is_empty() {
                    plan.restore.push(Restore {
                        id: edit.id.clone(),
                        groups,
                        before: before.clone(),
                    });
                }
            }
        }
    }
    couple_frame_geometry(edits, &mut plan);
    plan
}

/// A frame and the children the batch rebased with it (`g` in the same batch, parent the frame)
/// are one revert dependency: a child's `g` is relative to its frame, so restoring one side
/// without the other moves the child's world position. When any member's geometry changed since
/// the batch, none of them is restored (every member not already in conflict is reported as a
/// `changed_since` conflict on `g`).
fn couple_frame_geometry(edits: &[ItemEdit], plan: &mut RevertPlan) {
    let has_g = |e: &ItemEdit| e.before.is_some() && e.groups.iter().any(|g| g == "g");
    for frame in edits
        .iter()
        .filter(|e| has_g(e) && e.before.as_ref().is_some_and(|b| b.t == "frame"))
    {
        let members: Vec<&ItemEdit> = std::iter::once(frame)
            .chain(edits.iter().filter(|e| {
                has_g(e)
                    && e.before.as_ref().is_some_and(|b| {
                        b.t != "frame" && b.p.as_deref() == Some(frame.id.as_str())
                    })
            }))
            .collect();
        if members.len() < 2 {
            continue;
        }
        let blocked = |plan: &RevertPlan, id: &str| {
            plan.conflicts
                .iter()
                .any(|c| c.id == id && c.group.as_deref() == Some("g"))
        };
        if !members.iter().any(|m| blocked(plan, &m.id)) {
            continue;
        }
        for m in members {
            for r in plan.restore.iter_mut().filter(|r| r.id == m.id) {
                r.groups.retain(|g| g != "g");
            }
            if !blocked(plan, &m.id)
                && !plan
                    .conflicts
                    .iter()
                    .any(|c| c.id == m.id && c.group.is_none())
            {
                plan.conflicts
                    .push(conflict(&m.id, Some("g"), "changed_since"));
            }
        }
        plan.restore.retain(|r| !r.groups.is_empty());
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn item(id: &str) -> BoardItem {
        BoardItem {
            id: id.to_owned(),
            t: "sticky".to_owned(),
            x: 10.0,
            y: 20.0,
            w: 100.0,
            h: 100.0,
            text: Some("one".to_owned()),
            ..BoardItem::default()
        }
    }

    fn moved(mut i: BoardItem, x: f64) -> BoardItem {
        i.x = x;
        i
    }

    fn retexted(mut i: BoardItem, t: &str) -> BoardItem {
        i.text = Some(t.to_owned());
        i
    }

    #[test]
    fn changed_groups_name_only_what_differs() {
        let a = item("aaaaaaaaaaaa");
        assert!(changed_groups(&a, &a).is_empty());
        let b = retexted(moved(a.clone(), 50.0), "two");
        assert_eq!(changed_groups(&a, &b), ["g", "text"]);
    }

    #[test]
    fn restores_untouched_fields() {
        let before = item("aaaaaaaaaaaa");
        let after = retexted(moved(before.clone(), 50.0), "two");
        let edit = changed_edit(&before, &after);
        let plan = plan_revert(&[edit], std::slice::from_ref(&after));
        assert!(plan.conflicts.is_empty());
        assert_eq!(plan.restore.len(), 1);
        let restored = plan.restore[0].apply(&after);
        assert_eq!(restored, before);
    }

    #[test]
    fn a_field_people_changed_since_is_a_conflict_the_rest_is_restored() {
        let before = item("aaaaaaaaaaaa");
        let after = retexted(moved(before.clone(), 50.0), "two");
        let edit = changed_edit(&before, &after);
        // a person edits the text after the agent
        let now = retexted(after.clone(), "two, edited by a person");
        let plan = plan_revert(&[edit], std::slice::from_ref(&now));
        assert_eq!(
            plan.conflicts,
            [conflict("aaaaaaaaaaaa", Some("text"), "changed_since")]
        );
        assert_eq!(plan.restore[0].groups, ["g"]);
        let restored = plan.restore[0].apply(&now);
        assert_eq!(restored.x, 10.0);
        assert_eq!(restored.text.as_deref(), Some("two, edited by a person"));
    }

    #[test]
    fn a_deleted_item_is_a_conflict() {
        let before = item("aaaaaaaaaaaa");
        let edit = changed_edit(&before, &moved(before.clone(), 1.0));
        let plan = plan_revert(&[edit], &[]);
        assert!(plan.is_empty());
        assert_eq!(plan.conflicts, [conflict("aaaaaaaaaaaa", None, "deleted")]);
    }

    #[test]
    fn untouched_additions_are_removed_touched_ones_are_conflicts() {
        let a = item("aaaaaaaaaaaa");
        let b = item("bbbbbbbbbbbb");
        let edits = [added_edit(&a), added_edit(&b)];
        let b_now = retexted(b.clone(), "edited");
        let plan = plan_revert(&edits, &[a.clone(), b_now]);
        assert_eq!(plan.remove, ["aaaaaaaaaaaa"]);
        assert_eq!(
            plan.conflicts,
            [conflict("bbbbbbbbbbbb", None, "changed_since")]
        );
        // already gone: nothing to do, no conflict
        let plan = plan_revert(&edits, &[]);
        assert!(plan.is_empty() && plan.conflicts.is_empty());
    }

    #[test]
    fn up_clock_does_not_count_as_a_change() {
        let a = item("aaaaaaaaaaaa");
        let edit = added_edit(&a);
        let mut now = a.clone();
        now.up = Some(12345);
        assert_eq!(plan_revert(&[edit], &[now]).remove, ["aaaaaaaaaaaa"]);
    }

    #[test]
    fn an_added_frame_with_new_children_is_kept() {
        let mut frame = item("ffffffffffff");
        frame.t = "frame".into();
        let mut mine = item("mmmmmmmmmmmm");
        mine.p = Some("ffffffffffff".into());
        let mut theirs = item("tttttttttttt");
        theirs.p = Some("ffffffffffff".into());
        let edits = [added_edit(&frame), added_edit(&mine)];
        // only the agent's own child inside: everything is removed
        let plan = plan_revert(&edits, &[frame.clone(), mine.clone()]);
        assert_eq!(plan.remove, ["ffffffffffff", "mmmmmmmmmmmm"]);
        // a person's child inside: the frame stays, the agent's own child is removed
        let plan = plan_revert(&edits, &[frame, mine, theirs]);
        assert_eq!(plan.remove, ["mmmmmmmmmmmm"]);
        assert_eq!(
            plan.conflicts,
            [conflict("ffffffffffff", None, "has_new_children")]
        );
    }

    fn frame_batch() -> (BoardItem, BoardItem, Vec<ItemEdit>, BoardItem, BoardItem) {
        // The frame moves by (+100, +50) and its child is rebased by (-100, -50): the world
        // position of the child is unchanged.
        let mut frame_before = item("ffffffffffff");
        frame_before.t = "frame".to_owned();
        frame_before.x = 0.0;
        frame_before.y = 0.0;
        let mut child_before = item("cccccccccccc");
        child_before.p = Some(frame_before.id.clone());
        child_before.x = 100.0;
        child_before.y = 50.0;
        let mut frame_after = moved(frame_before.clone(), 100.0);
        frame_after.y = 50.0;
        let mut child_after = moved(child_before.clone(), 0.0);
        child_after.y = 0.0;
        let edits = vec![
            changed_edit(&frame_before, &frame_after),
            changed_edit(&child_before, &child_after),
        ];
        (frame_before, child_before, edits, frame_after, child_after)
    }

    #[test]
    fn a_frame_and_its_rebased_children_are_reverted_together() {
        let (frame_before, child_before, edits, frame_after, child_after) = frame_batch();
        let plan = plan_revert(&edits, &[frame_after.clone(), child_after.clone()]);
        assert!(plan.conflicts.is_empty());
        assert_eq!(plan.restore.len(), 2);
        assert_eq!(plan.restore[0].apply(&frame_after), frame_before);
        assert_eq!(plan.restore[1].apply(&child_after), child_before);
    }

    #[test]
    fn an_edit_to_a_child_since_keeps_the_frame_geometry_too() {
        let (_, _, edits, frame_after, child_after) = frame_batch();
        let edited = moved(child_after, 7.0);
        let plan = plan_revert(&edits, &[frame_after, edited]);
        // Restoring the frame alone would shift the child's world position.
        assert!(plan.restore.is_empty(), "{:?}", plan.restore);
        let ids: Vec<&str> = plan.conflicts.iter().map(|c| c.id.as_str()).collect();
        assert!(
            ids.contains(&"ffffffffffff") && ids.contains(&"cccccccccccc"),
            "{ids:?}"
        );
        assert!(
            plan.conflicts
                .iter()
                .all(|c| c.group.as_deref() == Some("g"))
        );
    }

    #[test]
    fn an_edit_to_the_frame_since_keeps_the_children_geometry_too() {
        let (_, _, edits, frame_after, child_after) = frame_batch();
        let edited = moved(frame_after, 300.0);
        let plan = plan_revert(&edits, &[edited, child_after]);
        assert!(plan.restore.is_empty(), "{:?}", plan.restore);
        assert_eq!(plan.conflicts.len(), 2);
    }

    #[test]
    fn other_groups_of_a_coupled_frame_still_revert() {
        let (_, _, mut edits, frame_after, child_after) = frame_batch();
        // The batch also changed the frame's style; a person moved the child since.
        let mut styled = frame_after.clone();
        styled.s.insert("fill".into(), json!("blue"));
        edits[0] = changed_edit(&edits[0].before.clone().unwrap(), &styled);
        let plan = plan_revert(&edits, &[styled, moved(child_after, 7.0)]);
        assert_eq!(plan.restore.len(), 1);
        assert_eq!(plan.restore[0].groups, ["s"]);
    }
}
