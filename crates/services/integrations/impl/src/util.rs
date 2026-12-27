//! Small helpers shared by the service's modules.

use jiff::SignedDuration;
use serde_json::Value;
use wrapt_core::time::Timestamp;

/// `at` plus `secs` seconds (saturating at the type's bounds is not needed for real clocks).
pub(crate) fn plus_secs(at: Timestamp, secs: i64) -> Timestamp {
    at.as_jiff()
        .checked_add(SignedDuration::from_secs(secs))
        .map_or(at, Timestamp::from_jiff)
}

/// `at` minus `days` days.
pub(crate) fn minus_days(at: Timestamp, days: i64) -> Timestamp {
    plus_secs(at, -days * 24 * 3600)
}

/// The key in a running cursor that holds the scope of backfills requested meanwhile.
const PENDING_KEY: &str = "pending";

/// Merges two backfill scopes: the arrays of a key are united (order kept), any other value of
/// `later` wins.
pub(crate) fn merge_scopes(earlier: &Value, later: &Value) -> Value {
    let (Some(a), Some(b)) = (earlier.as_object(), later.as_object()) else {
        return later.clone();
    };
    let mut merged = a.clone();
    for (key, value) in b {
        match (merged.get_mut(key), value) {
            (Some(Value::Array(have)), Value::Array(add)) => {
                for item in add {
                    if !have.contains(item) {
                        have.push(item.clone());
                    }
                }
            }
            _ => {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(merged)
}

/// Splits a stored cursor into the connector's own cursor and the pending backfill scope.
pub(crate) fn split_pending(cursor: Option<Value>) -> (Option<Value>, Option<Value>) {
    let Some(Value::Object(mut map)) = cursor else {
        return (cursor, None);
    };
    let pending = map.remove(PENDING_KEY);
    let own = (!map.is_empty()).then_some(Value::Object(map));
    (own, pending)
}

/// `cursor` with `pending` stored beside the connector's own state.
pub(crate) fn with_pending(cursor: Option<Value>, pending: &Value) -> Value {
    let mut map = match cursor {
        Some(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    map.insert(PENDING_KEY.to_owned(), pending.clone());
    Value::Object(map)
}

/// The key in a running cursor that holds the resting cursor the run started from. A run that
/// ends in `error` restores it; the connector never sees it.
const RESTING_KEY: &str = "run_resting";

/// Splits the run's start-of-run resting cursor off a stored running cursor: `(own, resting)`.
/// A cursor stored before a run was snapshotted has no resting entry (`None`).
pub(crate) fn take_resting(cursor: Option<Value>) -> (Option<Value>, Option<Value>) {
    let Some(Value::Object(mut map)) = cursor else {
        return (cursor, None);
    };
    let resting = map.remove(RESTING_KEY).filter(|v| !v.is_null());
    let own = (!map.is_empty()).then_some(Value::Object(map));
    (own, resting)
}

/// `cursor` with the run's starting `resting` cursor stored beside the connector's own state
/// (nothing is stored for no resting cursor, which an error end restores as `None` too).
pub(crate) fn with_resting(cursor: Option<Value>, resting: Option<&Value>) -> Option<Value> {
    let mut map = match cursor {
        Some(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    if let Some(resting) = resting {
        map.insert(RESTING_KEY.to_owned(), resting.clone());
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

/// The cursor an error-ended run leaves: the resting cursor it started from, plus any backfill
/// scope requested meanwhile. A cursor without a snapshot is cleared.
pub(crate) fn after_error(cursor: Option<Value>) -> Option<Value> {
    let (own, pending) = split_pending(cursor);
    let (_, resting) = take_resting(own);
    match (resting, pending) {
        (resting, Some(pending)) => Some(with_pending(resting, &pending)),
        (resting, None) => resting,
    }
}
