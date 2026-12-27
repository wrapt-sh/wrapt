//! Evidence spans: segment ids converted to millisecond ranges from the transcript start, the
//! form every artefact stores and reprocessing matches on (ADR-0043).

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::insights::prompt::parse_segment_id;
use crate::matching::Span;

/// The spans of `ids`, adjacent or overlapping ones merged, in time order. Unknown ids are
/// skipped (validation has rejected them already).
pub(crate) fn spans_of(ids: &[String], times: &BTreeMap<i64, (i64, i64)>) -> Vec<Span> {
    let mut spans: Vec<Span> = ids
        .iter()
        .filter_map(|id| parse_segment_id(id))
        .filter_map(|seq| times.get(&seq))
        .map(|(a, b)| Span {
            start_ms: *a,
            end_ms: (*b).max(*a),
        })
        .collect();
    spans.sort_by_key(|s| (s.start_ms, s.end_ms));
    let mut merged: Vec<Span> = Vec::new();
    for s in spans {
        match merged.last_mut() {
            Some(last) if s.start_ms <= last.end_ms => last.end_ms = last.end_ms.max(s.end_ms),
            _ => merged.push(s),
        }
    }
    merged
}

pub(crate) fn to_json(spans: &[Span]) -> Value {
    Value::Array(
        spans
            .iter()
            .map(|s| json!({"start_ms": s.start_ms, "end_ms": s.end_ms}))
            .collect(),
    )
}

pub(crate) fn from_json(value: &Value) -> Vec<Span> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|v| {
                    Some(Span {
                        start_ms: v.get("start_ms")?.as_i64()?,
                        end_ms: v.get("end_ms")?.as_i64()?,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}
