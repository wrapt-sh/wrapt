//! JSON merge patch (RFC 7396).

use serde_json::Value;

/// Applies an [RFC 7396](https://www.rfc-editor.org/rfc/rfc7396) JSON merge patch.
///
/// Object members merge recursively, null members remove keys, and any non-object
/// patch replaces the target in full. Neither input is modified.
#[must_use]
pub fn merge_patch(target: &Value, patch: &Value) -> Value {
    let Value::Object(patch) = patch else {
        return patch.clone();
    };
    let mut target = target.as_object().cloned().unwrap_or_default();
    for (key, value) in patch {
        if value.is_null() {
            target.remove(key);
        } else {
            let merged = merge_patch(target.get(key).unwrap_or(&Value::Null), value);
            target.insert(key.clone(), merged);
        }
    }
    Value::Object(target)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use rstest::rstest;
    use serde_json::{Value, json};

    // Every example from https://www.rfc-editor.org/rfc/rfc7396.html#appendix-A.
    #[rstest]
    #[case::replace_member(json!({"a":"b"}), json!({"a":"c"}), json!({"a":"c"}))]
    #[case::add_member(json!({"a":"b"}), json!({"b":"c"}), json!({"a":"b","b":"c"}))]
    #[case::remove_only_member(json!({"a":"b"}), json!({"a":null}), json!({}))]
    #[case::remove_one_member(json!({"a":"b","b":"c"}), json!({"a":null}), json!({"b":"c"}))]
    #[case::replace_array_with_string(json!({"a":["b"]}), json!({"a":"c"}), json!({"a":"c"}))]
    #[case::replace_string_with_array(json!({"a":"c"}), json!({"a":["b"]}), json!({"a":["b"]}))]
    #[case::patch_nested_object(json!({"a":{"b":"c"}}), json!({"a":{"b":"d","c":null}}), json!({"a":{"b":"d"}}))]
    #[case::replace_whole_array(json!({"a":[{"b":"c"}]}), json!({"a":[1]}), json!({"a":[1]}))]
    #[case::replace_array_target(json!(["a","b"]), json!(["c","d"]), json!(["c","d"]))]
    #[case::replace_object_with_array(json!({"a":"b"}), json!(["c"]), json!(["c"]))]
    #[case::replace_with_null(json!({"a":"foo"}), json!(null), json!(null))]
    #[case::replace_with_string(json!({"a":"foo"}), json!("bar"), json!("bar"))]
    #[case::preserve_existing_null(json!({"e":null}), json!({"a":1}), json!({"e":null,"a":1}))]
    #[case::object_patch_on_array(json!([1,2]), json!({"a":"b","c":null}), json!({"a":"b"}))]
    #[case::nested_null_on_missing_object(json!({}), json!({"a":{"bb":{"ccc":null}}}), json!({"a":{"bb":{}}}))]
    fn rfc7396_appendix_a(#[case] target: Value, #[case] patch: Value, #[case] expected: Value) {
        assert_eq!(merge_patch(&target, &patch), expected);
    }
}
