//! OpenAPI (utoipa) schemas for core types whose serde shape is custom (feature `utoipa`).
//!
//! Types with a plain serde shape derive `ToSchema` next to their definition. The ones here have
//! hand-written `Serialize`/`Deserialize` or validation, so their schema is written out as the JSON
//! it must produce and a test per type pins it. The document is OpenAPI 3.1, so a nullable value is
//! a `type` list or a `oneOf` with `{"type": "null"}`.

use serde_json::{Value, json};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::Schema;
use utoipa::{PartialSchema, ToSchema};

use crate::error::{ErrorCode, FieldError, Problem};
use crate::id::RequestId;
use crate::page::{Cursor, Limit};
use crate::query::{Condition, Filter, GroupKey, Op, Scalar, Value as QueryValue};
use crate::refs::{Ref, grammar};
use crate::time::{Date, Timestamp};
use crate::version::Version;

/// Builds a schema from its JSON form. A malformed literal yields an empty schema; the tests
/// below round-trip every literal, so that cannot go unnoticed.
fn schema(json: Value) -> RefOr<Schema> {
    serde_json::from_value(json).unwrap_or_default()
}

/// A `$ref` to the component of `T`.
fn reference<T: ToSchema>() -> Value {
    json!({ "$ref": format!("#/components/schemas/{}", T::name()) })
}

/// Adds `T` and everything it refers to to the component list.
fn push<T: ToSchema>(out: &mut Vec<(String, RefOr<Schema>)>) {
    out.push((T::name().into_owned(), T::schema()));
    T::schemas(out);
}

/// Implements `PartialSchema` and `ToSchema` for `$ty` from a JSON literal built by `$json`, and
/// registers the listed dependencies as components.
macro_rules! json_schema {
    ($ty:ty, $json:expr $(, name = $name:literal)? $(, deps = [$($dep:ty),+ $(,)?])?) => {
        impl PartialSchema for $ty {
            fn schema() -> RefOr<Schema> {
                schema($json)
            }
        }

        impl ToSchema for $ty {
            $(
                fn name() -> std::borrow::Cow<'static, str> {
                    std::borrow::Cow::Borrowed($name)
                }
            )?

            #[allow(unused_variables)]
            fn schemas(out: &mut Vec<(String, RefOr<Schema>)>) {
                $($(push::<$dep>(out);)+)?
            }
        }
    };
}

json_schema!(
    Timestamp,
    json!({ "type": "string", "format": "date-time" })
);
json_schema!(Date, json!({ "type": "string", "format": "date" }));
json_schema!(
    Version,
    json!({ "type": "integer", "format": "int64", "minimum": 1 })
);
json_schema!(
    Ref,
    json!({
        "type": "string",
        "pattern": grammar::REF,
        "description": "An entity reference: a key such as `T-205` (optionally `/kind-n`, `@time` or `#fragment`), or an external reference such as `stripe:acme:cus_1`."
    })
);
json_schema!(
    Cursor,
    json!({ "type": "string", "description": "An opaque continuation token." })
);
json_schema!(
    Limit,
    json!({ "type": "integer", "minimum": 1, "maximum": 200, "default": 50 })
);
json_schema!(
    Scalar,
    json!({ "oneOf": [{ "type": "boolean" }, { "type": "number" }, { "type": "string" }] })
);
json_schema!(
    GroupKey,
    json!({ "oneOf": [
        { "type": "null" }, { "type": "boolean" }, { "type": "number" }, { "type": "string" }
    ] })
);
json_schema!(
    QueryValue,
    json!({
        "oneOf": [
            { "type": "null" },
            { "type": "boolean" },
            { "type": "number" },
            { "type": "string" },
            { "type": "array", "items": reference::<Scalar>() },
            {
                "type": "object",
                "properties": { "relative": { "type": "string" } },
                "required": ["relative"],
                "additionalProperties": false
            },
            {
                "type": "object",
                "properties": { "kind": { "type": "string" }, "ref": reference::<Ref>() },
                "required": ["kind", "ref"],
                "additionalProperties": false
            }
        ]
    }),
    name = "QueryValue",
    deps = [Scalar, Ref]
);
json_schema!(
    Condition,
    json!({
        "type": "object",
        "description": "`field op value`.",
        "properties": {
            "field": {
                "type": "string",
                "description": "The queryable field (module registry), e.g. `status` or `custom.region`."
            },
            "op": reference::<Op>(),
            "value": reference::<QueryValue>()
        },
        "required": ["field", "op"],
        "additionalProperties": false
    }),
    deps = [Op, QueryValue]
);
json_schema!(
    Filter,
    json!({
        "oneOf": [
            {
                "type": "object",
                "properties": { "and": { "type": "array", "items": reference::<Filter>() } },
                "required": ["and"],
                "additionalProperties": false
            },
            {
                "type": "object",
                "properties": { "or": { "type": "array", "items": reference::<Filter>() } },
                "required": ["or"],
                "additionalProperties": false
            },
            reference::<Condition>()
        ]
    }),
    deps = [Condition]
);

json_schema!(
    Problem,
    json!({
        "type": "object",
        "description": "An RFC 9457 `application/problem+json` document. Endpoints may add extension members, such as `current_version`.",
        "properties": {
            "type": { "type": "string", "description": "`/problems/<code>`." },
            "title": { "type": "string", "description": "Short summary." },
            "status": {
                "type": "integer", "format": "int32", "minimum": 100, "maximum": 599,
                "description": "HTTP status."
            },
            "code": reference::<ErrorCode>(),
            "detail": {
                "type": "string", "description": "Explanation specific to this occurrence."
            },
            "instance": { "type": "string", "description": "The request path." },
            "request_id": reference::<RequestId>(),
            "errors": {
                "type": "array", "items": reference::<FieldError>(),
                "description": "Field-level problems."
            }
        },
        "required": ["type", "title", "status", "code"],
        "additionalProperties": true
    }),
    deps = [ErrorCode, FieldError, RequestId]
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::{Group, GroupedPage, Page};
    use crate::query::{GroupBy, QueryRequest, SortDir, SortKey};

    crate::id!(
        /// An id declared outside the module that defines `id!`'s helpers.
        WidgetId
    );

    #[derive(utoipa::ToSchema)]
    #[allow(dead_code)]
    struct Item {
        name: String,
    }

    fn json_of<T: PartialSchema>() -> Value {
        serde_json::to_value(T::schema()).unwrap()
    }

    /// Drops doc-comment `description`s so tests pin the structure, not the prose.
    fn bare(v: Value) -> Value {
        match v {
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .filter(|(k, v)| !(k == "description" && v.is_string()))
                    .map(|(k, v)| (k, bare(v)))
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.into_iter().map(bare).collect()),
            other => other,
        }
    }

    fn refs(name: &str) -> Value {
        json!({ "$ref": format!("#/components/schemas/{name}") })
    }

    #[test]
    fn ids_are_uuid_strings() {
        assert_eq!(
            json_of::<WidgetId>(),
            json!({ "type": "string", "format": "uuid" })
        );
        assert_eq!(
            json_of::<RequestId>(),
            json!({ "type": "string", "format": "uuid" })
        );
        assert_eq!(<WidgetId as ToSchema>::name(), "WidgetId");
        let id = WidgetId::new();
        assert_eq!(WidgetId::from_uuid(id.as_uuid()), id);
    }

    #[test]
    fn time_types() {
        assert_eq!(
            json_of::<Timestamp>(),
            json!({ "type": "string", "format": "date-time" })
        );
        assert_eq!(
            json_of::<Date>(),
            json!({ "type": "string", "format": "date" })
        );
    }

    #[test]
    fn version_is_a_positive_int64() {
        assert_eq!(
            json_of::<Version>(),
            json!({ "type": "integer", "format": "int64", "minimum": 1 })
        );
    }

    #[test]
    fn ref_is_a_string_with_the_grammar_pattern() {
        let v = json_of::<Ref>();
        assert_eq!(v["type"], "string");
        assert_eq!(v["pattern"], grammar::REF);
        assert!(
            v["description"]
                .as_str()
                .is_some_and(|d| d.contains("T-205"))
        );
    }

    #[test]
    fn cursor_and_limit() {
        assert_eq!(bare(json_of::<Cursor>()), json!({ "type": "string" }));
        assert_eq!(
            json_of::<Limit>(),
            json!({ "type": "integer", "minimum": 1, "maximum": 200, "default": 50 })
        );
        assert_eq!(json_of::<Limit>()["default"], json!(Limit::DEFAULT.get()));
    }

    #[test]
    fn error_code_lists_every_code() {
        let v = json_of::<ErrorCode>();
        assert_eq!(v["type"], "string");
        let listed: Vec<&str> = v["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap())
            .collect();
        let all: Vec<&str> = ErrorCode::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(listed, all);
        for new in [
            "method_not_allowed",
            "payload_too_large",
            "unsupported_media_type",
        ] {
            assert!(listed.contains(&new), "{new}");
        }
    }

    #[test]
    fn field_error_schema() {
        let v = bare(json_of::<FieldError>());
        assert_eq!(v["required"], json!(["pointer", "code", "message"]));
        assert_eq!(v["properties"]["pointer"], json!({ "type": "string" }));
    }

    #[test]
    fn problem_schema_requires_the_core_members_and_allows_extensions() {
        let v = json_of::<Problem>();
        assert_eq!(v["type"], "object");
        assert_eq!(v["required"], json!(["type", "title", "status", "code"]));
        assert_eq!(v["additionalProperties"], json!(true));
        let props = v["properties"].as_object().unwrap();
        let mut names: Vec<&str> = props.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "code",
                "detail",
                "errors",
                "instance",
                "request_id",
                "status",
                "title",
                "type"
            ]
        );
        assert_eq!(props["code"], refs("ErrorCode"));
        assert_eq!(props["request_id"], refs("RequestId"));
        assert_eq!(props["errors"]["items"], refs("FieldError"));
        assert_eq!(props["status"]["type"], "integer");
        // Every member the real serializer emits is declared.
        let sample = serde_json::to_value(
            Problem::new(ErrorCode::NotFound)
                .detail("d")
                .instance("/x")
                .request_id(RequestId::new())
                .field_error(FieldError::new("/a", "c", "m")),
        )
        .unwrap();
        for key in sample.as_object().unwrap().keys() {
            assert!(props.contains_key(key), "undeclared member {key}");
        }
    }

    #[test]
    fn problem_registers_its_dependencies() {
        let mut out = Vec::new();
        Problem::schemas(&mut out);
        let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
        for want in ["ErrorCode", "FieldError", "RequestId"] {
            assert!(names.contains(&want), "{names:?}");
        }
    }

    #[test]
    fn page_schema_is_generic() {
        let v = bare(json_of::<Page<Item>>());
        assert_eq!(v["required"], json!(["items", "next_cursor"]));
        assert_eq!(v["properties"]["items"]["items"], refs("Item"));
        assert_eq!(v["properties"]["total"]["type"], "integer");
        assert_eq!(v["properties"]["total_capped"]["type"], "boolean");
        assert_eq!(
            v["properties"]["next_cursor"],
            json!({ "oneOf": [refs("Cursor"), { "type": "null" }] })
        );
        let mut out = Vec::new();
        Page::<Item>::schemas(&mut out);
        let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
        // The element type is collected by the path macro from the generic argument, not here.
        assert!(names.contains(&"Cursor"), "{names:?}");
    }

    #[test]
    fn grouped_page_schema() {
        let g = bare(json_of::<Group<Item>>());
        assert_eq!(
            g["required"],
            json!(["key", "count", "items", "next_cursor"])
        );
        assert_eq!(g["properties"]["key"], refs("GroupKey"));
        assert_eq!(g["properties"]["items"]["items"], refs("Item"));
        let p = bare(json_of::<GroupedPage<Item>>());
        assert_eq!(p["required"], json!(["groups"]));
        assert_eq!(p["properties"]["groups"]["type"], "array");
        assert!(
            p["properties"]["groups"]["items"]["$ref"]
                .as_str()
                .is_some_and(|r| r.starts_with("#/components/schemas/Group"))
        );
    }

    #[test]
    fn scalar_and_group_key() {
        assert_eq!(
            json_of::<Scalar>(),
            json!({ "oneOf": [{ "type": "boolean" }, { "type": "number" }, { "type": "string" }] })
        );
        let key = json_of::<GroupKey>();
        let types: Vec<&str> = key["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["type"].as_str().unwrap())
            .collect();
        assert_eq!(types, ["null", "boolean", "number", "string"]);
    }

    #[test]
    fn value_covers_every_json_form() {
        let v = json_of::<QueryValue>();
        let forms = v["oneOf"].as_array().unwrap();
        assert_eq!(forms.len(), 7);
        let types: Vec<&str> = forms.iter().map(|s| s["type"].as_str().unwrap()).collect();
        assert_eq!(
            types,
            [
                "null", "boolean", "number", "string", "array", "object", "object"
            ]
        );
        assert_eq!(forms[4]["items"], refs("Scalar"));
        assert_eq!(forms[5]["required"], json!(["relative"]));
        assert_eq!(forms[5]["additionalProperties"], json!(false));
        assert_eq!(forms[6]["required"], json!(["kind", "ref"]));
        assert_eq!(forms[6]["properties"]["ref"], refs("Ref"));
        assert_eq!(<QueryValue as ToSchema>::name(), "QueryValue");
    }

    #[test]
    fn filter_is_a_recursive_one_of() {
        let v = json_of::<Filter>();
        let forms = v["oneOf"].as_array().unwrap();
        assert_eq!(forms.len(), 3);
        assert_eq!(forms[0]["required"], json!(["and"]));
        assert_eq!(forms[0]["properties"]["and"]["items"], refs("Filter"));
        assert_eq!(forms[1]["required"], json!(["or"]));
        assert_eq!(forms[1]["properties"]["or"]["items"], refs("Filter"));
        assert_eq!(forms[2], refs("Condition"));
        assert_eq!(forms[0]["additionalProperties"], json!(false));
        let mut out = Vec::new();
        Filter::schemas(&mut out);
        let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
        for want in ["Condition", "Op", "QueryValue", "Scalar", "Ref"] {
            assert!(names.contains(&want), "{names:?}");
        }
    }

    #[test]
    fn condition_op_and_sort() {
        let c = bare(json_of::<Condition>());
        assert_eq!(c["required"], json!(["field", "op"]));
        assert_eq!(c["additionalProperties"], json!(false));
        assert_eq!(c["properties"]["op"], refs("Op"));
        assert_eq!(c["properties"]["value"], refs("QueryValue"));
        let op = json_of::<Op>();
        assert_eq!(op["enum"].as_array().unwrap().len(), 17);
        assert!(
            op["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("contains_none"))
        );
        assert_eq!(op["enum"][4], "gt");
        assert_eq!(json_of::<SortDir>()["enum"], json!(["asc", "desc"]));
        let k = bare(json_of::<SortKey>());
        assert_eq!(k["required"], json!(["field"]));
        assert_eq!(k["additionalProperties"], json!(false));
    }

    #[test]
    fn group_by_and_query_request_match_serde() {
        let g = bare(json_of::<GroupBy>());
        assert_eq!(g["required"], json!(["field"]));
        assert_eq!(g["additionalProperties"], json!(false));
        assert_eq!(g["properties"]["per_group_limit"], refs("Limit"));
        let q = bare(json_of::<QueryRequest>());
        assert_eq!(q["additionalProperties"], json!(false));
        assert!(q.get("required").is_none(), "every member is optional: {q}");
        let mut props: Vec<&str> = q["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        props.sort_unstable();
        assert_eq!(
            props,
            [
                "cursor",
                "filter",
                "group_by",
                "include_total",
                "limit",
                "sort",
                "text"
            ]
        );
        assert_eq!(q["properties"]["limit"], refs("Limit"));
        assert_eq!(q["properties"]["sort"]["items"], refs("SortKey"));
        // Every member serde writes is declared (deny_unknown_fields would reject the rest).
        let sample = serde_json::to_value(QueryRequest {
            filter: Some(Filter::And { and: vec![] }),
            text: Some("t".into()),
            sort: vec![SortKey {
                field: "a".into(),
                dir: SortDir::Asc,
            }],
            group_by: Some(GroupBy {
                field: "s".into(),
                per_group_limit: Limit::DEFAULT,
                group_key: None,
            }),
            limit: Limit::DEFAULT,
            cursor: Some(Cursor::new("c")),
            include_total: true,
        })
        .unwrap();
        for key in sample.as_object().unwrap().keys() {
            assert!(q["properties"].get(key).is_some(), "undeclared {key}");
        }
    }

    #[test]
    fn hand_written_literals_all_parse() {
        // `schema()` falls back to an empty schema on a malformed literal; none may.
        fn parses<T: PartialSchema>() {
            let v = json_of::<T>();
            assert!(v.as_object().is_some_and(|o| !o.is_empty()), "{v}");
        }
        parses::<Timestamp>();
        parses::<Date>();
        parses::<Version>();
        parses::<Ref>();
        parses::<Cursor>();
        parses::<Limit>();
        parses::<Scalar>();
        parses::<GroupKey>();
        parses::<QueryValue>();
        parses::<Filter>();
        parses::<Condition>();
        parses::<Problem>();
    }

    #[test]
    fn query_request_schema_collects_its_components() {
        let mut out = Vec::new();
        QueryRequest::schemas(&mut out);
        let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
        for want in ["Filter", "SortKey", "GroupBy", "Limit", "Cursor"] {
            assert!(names.contains(&want), "{want} missing from {names:?}");
        }
    }
}
