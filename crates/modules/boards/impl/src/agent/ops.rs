//! From item states to document operations: the [`ItemOp`]s that turn an item as it is into the
//! item an agent batch or a revert wants, writing only the field groups that differ so that a
//! concurrent edit of another group survives the merge.

use serde_json::{Map, Value};
use wrapt_boards_api::BoardItem;

use super::revert::changed_groups;
use crate::docs::ItemOp;

fn number(n: f64) -> Value {
    serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
}

/// The operation that turns `before` into `after`, or `None` when no field group differs.
/// `up` follows `after` when anything changed.
#[must_use]
pub(crate) fn item_set_op(before: &BoardItem, after: &BoardItem) -> Option<ItemOp> {
    let groups = changed_groups(before, after);
    if groups.is_empty() {
        return None;
    }
    let mut set = Map::new();
    let mut unset = Vec::new();
    let mut put = |key: &str, value: Option<Value>| match value {
        Some(v) => {
            set.insert(key.to_owned(), v);
        }
        None => unset.push(key.to_owned()),
    };
    for group in &groups {
        match group.as_str() {
            "g" => {
                // Geometry is one atomic value in the document: write every number, so a
                // partial patch keeps the rest as it is in `after` (the current state).
                for (key, n) in [
                    ("x", after.x),
                    ("y", after.y),
                    ("w", after.w),
                    ("h", after.h),
                    ("r", after.r),
                ] {
                    put(key, Some(number(n)));
                }
                put("p", after.p.clone().map(Value::String));
            }
            "text" => put("text", after.text.clone().map(Value::String)),
            "s" => put("s", Some(Value::Object(after.s.clone()))),
            "d" => put("d", Some(Value::Object(after.d.clone()))),
            "z" => put("z", after.z.clone().map(Value::String)),
            "lock" => put("lock", Some(Value::Bool(after.lock))),
            "pr" => put("pr", after.pr.clone().map(Value::String)),
            "c" => put(
                "c",
                after.c.as_ref().and_then(|c| serde_json::to_value(c).ok()),
            ),
            _ => {}
        }
    }
    if let Some(up) = after.up {
        put("up", Some(Value::from(up)));
    }
    Some(ItemOp::Set {
        id: after.id.clone(),
        set,
        unset,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    fn item(v: Value) -> BoardItem {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn only_changed_groups_are_written() {
        let before = item(
            json!({"id": "aaaaaaaaaaaa", "t": "sticky", "x": 1.0, "y": 2.0,
            "w": 10.0, "h": 10.0, "text": "a", "s": {"c": "yellow"}}),
        );
        let mut after = before.clone();
        after.text = Some("b".into());
        after.up = Some(5);
        let Some(ItemOp::Set { set, unset, .. }) = item_set_op(&before, &after) else {
            panic!("a set")
        };
        assert_eq!(set.get("text"), Some(&json!("b")));
        assert_eq!(set.get("up"), Some(&json!(5)));
        assert!(!set.contains_key("x") && !set.contains_key("s"));
        assert!(unset.is_empty());
        assert_eq!(item_set_op(&before, &before), None);
    }

    #[test]
    fn a_cleared_parent_and_a_dropped_text_are_unset() {
        let before = item(
            json!({"id": "aaaaaaaaaaaa", "t": "sticky", "p": "ffffffffffff",
            "text": "a"}),
        );
        let mut after = before.clone();
        after.p = None;
        after.text = None;
        let Some(ItemOp::Set { set, unset, .. }) = item_set_op(&before, &after) else {
            panic!("a set")
        };
        assert!(unset.contains(&"p".to_owned()) && unset.contains(&"text".to_owned()));
        assert!(set.contains_key("x"));
    }
}
