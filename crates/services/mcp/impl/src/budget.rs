//! The result budget (plan D13): at most 24,000 characters of compact JSON per result.
//!
//! Tools page themselves and stop adding items before the budget. [`fit`] is the backstop for
//! values that have no natural page: it cuts the longest strings to a common length (with `…`)
//! and sets `"truncated": true`, or says the value cannot be made to fit.

use serde_json::{Map, Value};

/// The most characters (Unicode scalar values) of compact JSON in one result.
pub const MAX_RESULT_CHARS: usize = 24_000;

/// The value cannot be made to fit, even with every string cut to one character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the result is too large")]
pub struct TooLarge;

/// The length of the compact JSON text of `value`, in characters.
#[must_use]
pub fn compact_chars(value: &Value) -> usize {
    // Serializing a `Value` cannot fail.
    serde_json::to_string(value).map_or(0, |s| s.chars().count())
}

/// Cuts every string longer than `cap` characters to `cap` characters ending in `…`.
fn apply_cap(value: &mut Value, cap: usize) {
    match value {
        Value::String(s) => {
            if s.chars().count() > cap {
                let mut cut: String = s.chars().take(cap.saturating_sub(1)).collect();
                cut.push('…');
                *s = cut;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| apply_cap(v, cap)),
        Value::Object(map) => map.values_mut().for_each(|v| apply_cap(v, cap)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn longest_string(value: &Value) -> usize {
    match value {
        Value::String(s) => s.chars().count(),
        Value::Array(items) => items.iter().map(longest_string).max().unwrap_or(0),
        Value::Object(map) => map.values().map(longest_string).max().unwrap_or(0),
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
    }
}

fn marked(value: Value) -> Value {
    match value {
        Value::Object(mut map) => {
            map.insert("truncated".to_owned(), Value::Bool(true));
            Value::Object(map)
        }
        other => {
            let mut map = Map::new();
            map.insert("truncated".to_owned(), Value::Bool(true));
            map.insert("value".to_owned(), other);
            Value::Object(map)
        }
    }
}

/// Makes the compact JSON of `value` at most `max_chars` characters.
///
/// A value that fits is returned as it is. Otherwise the longest strings are cut to the longest
/// common length that fits, each cut string ends in `…`, and the root gets `"truncated": true`
/// (a root that is not an object is wrapped as `{"truncated": true, "value": …}`).
///
/// # Errors
/// [`TooLarge`] when the value does not fit even with every string cut to one character.
pub fn fit(value: Value, max_chars: usize) -> Result<Value, TooLarge> {
    if compact_chars(&value) <= max_chars {
        return Ok(value);
    }
    let base = marked(value);
    let attempt = |cap: usize| {
        let mut candidate = base.clone();
        apply_cap(&mut candidate, cap);
        (compact_chars(&candidate) <= max_chars).then_some(candidate)
    };
    let (mut lo, mut hi) = (1_usize, longest_string(&base));
    let mut best = attempt(lo).ok_or(TooLarge)?;
    // The largest cap that fits; the size is monotonic in the cap.
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        match attempt(mid) {
            Some(candidate) => {
                best = candidate;
                lo = mid;
            }
            None => hi = mid - 1,
        }
    }
    Ok(best)
}
