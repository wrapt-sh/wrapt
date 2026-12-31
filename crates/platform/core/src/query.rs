//! The canonical collection-query AST (ADR-0004 "Collection queries").
//!
//! This module defines the shape and the structural limits only. Whether a field exists, is
//! sortable or accepts an operator is checked against a module's field registry by the HTTP layer
//! (KR7).

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{ErrorCode, HasErrorCode};
use crate::page::{Cursor, Limit};
use crate::refs::Ref;

/// Most conditions a filter may contain.
pub const MAX_CONDITIONS: usize = 20;
/// Most nodes (groups and conditions together) in one filter.
pub const MAX_NODES: usize = 64;
/// Deepest `and`/`or` nesting. A root group has depth 1; conditions do not count.
pub const MAX_DEPTH: usize = 3;
/// Most items in a list value.
pub const MAX_LIST_ITEMS: usize = 500;

/// A query that breaks a rule; maps to `invalid_query` (400).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct QueryError(String);

impl QueryError {
    /// Builds an error with a message naming the broken rule.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// The message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl HasErrorCode for QueryError {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::InvalidQuery
    }
}

/// A comparison operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Op {
    /// Equal.
    Eq,
    /// Not equal.
    Neq,
    /// Less than.
    Lt,
    /// Less than or equal.
    Lte,
    /// Greater than.
    Gt,
    /// Greater than or equal.
    Gte,
    /// Between two values.
    Between,
    /// One of a list.
    In,
    /// None of a list.
    NotIn,
    /// Text contains.
    Contains,
    /// Text starts with.
    StartsWith,
    /// Array contains any of.
    ContainsAny,
    /// Array contains all of.
    ContainsAll,
    /// Array contains none of the supplied strings, including a null or empty array.
    ContainsNone,
    /// Value is null.
    IsNull,
    /// Array is empty.
    IsEmpty,
    /// Linked to an entity (`linked`).
    Has,
}

/// A scalar inside a list value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scalar {
    /// A boolean.
    Bool(bool),
    /// A number.
    Number(serde_json::Number),
    /// A string.
    String(String),
}

/// The relative-date object `{"relative": "+7d"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RelativeRepr {
    relative: String,
}

/// The link object `{"kind": "discussed_in", "ref": "M-41"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkRepr {
    kind: String,
    #[serde(rename = "ref")]
    reference: Ref,
}

/// A condition value, typed so the compiler can check operator and field type compatibility.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Value {
    /// `null` (also: no value, as for `is_null`).
    #[default]
    Null,
    /// A boolean.
    Bool(bool),
    /// A number.
    Number(serde_json::Number),
    /// A string, including `@me`.
    String(String),
    /// A list of scalars (`in`, `contains_any`, ...).
    List(Vec<Scalar>),
    /// A relative date such as `+7d` or `start_of_week`.
    Relative {
        /// The relative expression.
        relative: String,
    },
    /// A link target for `linked has`.
    Link {
        /// The link kind.
        kind: String,
        /// The target.
        reference: Ref,
    },
}

impl Value {
    const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum ValueRepr {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    String(String),
    List(Vec<Scalar>),
    Relative(RelativeRepr),
    Link(LinkRepr),
}

impl From<ValueRepr> for Value {
    fn from(r: ValueRepr) -> Self {
        match r {
            ValueRepr::Null => Self::Null,
            ValueRepr::Bool(b) => Self::Bool(b),
            ValueRepr::Number(n) => Self::Number(n),
            ValueRepr::String(s) => Self::String(s),
            ValueRepr::List(l) => Self::List(l),
            ValueRepr::Relative(RelativeRepr { relative }) => Self::Relative { relative },
            ValueRepr::Link(LinkRepr { kind, reference }) => Self::Link { kind, reference },
        }
    }
}

impl From<Value> for ValueRepr {
    fn from(v: Value) -> Self {
        match v {
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(b),
            Value::Number(n) => Self::Number(n),
            Value::String(s) => Self::String(s),
            Value::List(l) => Self::List(l),
            Value::Relative { relative } => Self::Relative(RelativeRepr { relative }),
            Value::Link { kind, reference } => Self::Link(LinkRepr { kind, reference }),
        }
    }
}

impl Serialize for Value {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        ValueRepr::from(self.clone()).serialize(s)
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        ValueRepr::deserialize(d).map(Self::from)
    }
}

/// `field op value`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    /// The queryable field (module registry, KR7), e.g. `status` or `custom.region`.
    pub field: String,
    /// The operator.
    pub op: Op,
    /// The value; omitted for operators that take none.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub value: Value,
}

/// A boolean filter tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Filter {
    /// All children must match.
    And {
        /// The children.
        and: Vec<Filter>,
    },
    /// Any child must match.
    Or {
        /// The children.
        or: Vec<Filter>,
    },
    /// A leaf.
    Condition(Condition),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilterRepr {
    and: Option<Vec<Filter>>,
    or: Option<Vec<Filter>>,
    field: Option<String>,
    op: Option<Op>,
    #[serde(default)]
    value: Value,
}

impl<'de> Deserialize<'de> for Filter {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let r = FilterRepr::deserialize(d)?;
        let is_condition = r.field.is_some() || r.op.is_some();
        match (r.and, r.or, is_condition) {
            (Some(and), None, false) if r.value.is_null() => Ok(Self::And { and }),
            (None, Some(or), false) if r.value.is_null() => Ok(Self::Or { or }),
            (None, None, true) => match (r.field, r.op) {
                (Some(field), Some(op)) => Ok(Self::Condition(Condition {
                    field,
                    op,
                    value: r.value,
                })),
                _ => Err(D::Error::custom("a condition needs both `field` and `op`")),
            },
            _ => Err(D::Error::custom(
                "a filter node is exactly one of `and`, `or` or a condition (`field`, `op`, `value`)",
            )),
        }
    }
}

/// Sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SortDir {
    /// Ascending.
    #[default]
    Asc,
    /// Descending.
    Desc,
}

/// One sort key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct SortKey {
    /// The field.
    pub field: String,
    /// The direction (default ascending).
    #[serde(default)]
    pub dir: SortDir,
}

fn valid_field_name(s: &str) -> bool {
    s.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.')
}

impl SortKey {
    /// Parses the `sort=` query parameter: `-priority,updated_at` (a leading `-` is descending).
    ///
    /// # Errors
    /// `invalid_query` for an empty item or a field name that is not `[a-z][a-z0-9_.]*`.
    pub fn parse_list(s: &str) -> Result<Vec<Self>, QueryError> {
        if s.trim().is_empty() {
            return Ok(Vec::new());
        }
        s.split(',')
            .map(|item| {
                let item = item.trim();
                let (dir, field) = item
                    .strip_prefix('-')
                    .map_or((SortDir::Asc, item), |f| (SortDir::Desc, f));
                if valid_field_name(field) {
                    Ok(Self {
                        field: field.to_owned(),
                        dir,
                    })
                } else {
                    Err(QueryError::new(format!("invalid sort key {item:?}")))
                }
            })
            .collect()
    }
}

impl fmt::Display for SortKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.dir {
            SortDir::Asc => f.write_str(&self.field),
            SortDir::Desc => write!(f, "-{}", self.field),
        }
    }
}

/// Grouping for board columns and grouped lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct GroupBy {
    /// The groupable field.
    pub field: String,
    /// Items returned per group.
    #[serde(default)]
    pub per_group_limit: Limit,
    /// The selected group, for "load more in a column" (ADR-0004). Absent means no group is
    /// selected; an explicit JSON `null` selects the null group (e.g. unassigned).
    #[serde(
        default,
        deserialize_with = "deserialize_group_key",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "utoipa", schema(value_type = GroupKey))]
    pub group_key: Option<GroupKey>,
}

/// The key of one group: the null group or a scalar value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupKey {
    /// The null group (JSON `null`).
    Null,
    /// A scalar group value.
    Scalar(Scalar),
}

impl Serialize for GroupKey {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            GroupKey::Null => s.serialize_none(),
            GroupKey::Scalar(v) => v.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for GroupKey {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match Option::<Scalar>::deserialize(d)? {
            None => GroupKey::Null,
            Some(v) => GroupKey::Scalar(v),
        })
    }
}

/// Called only when the key is present, so `null` becomes `Some(GroupKey::Null)`.
fn deserialize_group_key<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<GroupKey>, D::Error> {
    GroupKey::deserialize(d).map(Some)
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The canonical `POST /<collection>:query` body; saved views store exactly this shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct QueryRequest {
    /// The filter tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Filter>,
    /// Free-text search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Sort keys.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sort: Vec<SortKey>,
    /// Grouping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<GroupBy>,
    /// Page size.
    #[serde(default)]
    pub limit: Limit,
    /// Continuation token.
    #[serde(default)]
    pub cursor: Option<Cursor>,
    /// Ask for a (capped) total.
    #[serde(default, skip_serializing_if = "is_false")]
    pub include_total: bool,
}

/// The `and`/`or` nesting depth of a filter: a root group is 1, conditions do not count.
#[must_use]
pub fn depth(filter: &Filter) -> usize {
    match filter {
        Filter::Condition(_) => 0,
        Filter::And { and: children } | Filter::Or { or: children } => {
            1 + children.iter().map(depth).max().unwrap_or(0)
        }
    }
}

/// Counters gathered while walking a filter.
#[derive(Default)]
struct Walk {
    nodes: usize,
    conditions: usize,
    longest_list: usize,
}

/// Visits the filter, stopping as soon as the node count passes [`MAX_NODES`] so that a huge
/// or deeply nested filter costs bounded work and recursion.
fn walk(filter: &Filter, w: &mut Walk) {
    w.nodes += 1;
    if w.nodes > MAX_NODES {
        return;
    }
    match filter {
        Filter::Condition(c) => {
            w.conditions += 1;
            if let Value::List(items) = &c.value {
                w.longest_list = w.longest_list.max(items.len());
            }
        }
        Filter::And { and: children } | Filter::Or { or: children } => {
            for child in children {
                walk(child, w);
                if w.nodes > MAX_NODES {
                    return;
                }
            }
        }
    }
}

impl QueryRequest {
    /// Checks the structural limits: at most 64 nodes, 20 conditions, depth 3 and 500 items per list.
    /// (Page sizes are checked by [`Limit`] itself.)
    ///
    /// # Errors
    /// `invalid_query` with a message naming the limit that was exceeded.
    pub fn validate(&self) -> Result<(), QueryError> {
        let Some(filter) = &self.filter else {
            return Ok(());
        };
        let mut w = Walk::default();
        walk(filter, &mut w);
        if w.nodes > MAX_NODES {
            return Err(QueryError::new(format!(
                "filter has more than {MAX_NODES} nodes; the limit is {MAX_NODES} nodes (groups and conditions together)"
            )));
        }
        let (conditions, longest_list) = (w.conditions, w.longest_list);
        if conditions > MAX_CONDITIONS {
            return Err(QueryError::new(format!(
                "filter has {conditions} conditions; the limit is {MAX_CONDITIONS} conditions"
            )));
        }
        let d = depth(filter);
        if d > MAX_DEPTH {
            return Err(QueryError::new(format!(
                "filter nesting depth is {d}; the limit is depth {MAX_DEPTH}"
            )));
        }
        if longest_list > MAX_LIST_ITEMS {
            return Err(QueryError::new(format!(
                "a list value has {longest_list} items; the limit is {MAX_LIST_ITEMS} items"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ErrorCode, HasErrorCode};
    use crate::page::Limit;
    use rstest::rstest;
    use serde_json::json;

    /// The value maker finds only conditions: a group must not have the fields of one.
    #[test]
    fn a_filter_with_groups_can_be_sent() {
        let filter = adr_body()["filter"].clone();
        let filter: Filter = serde_json::from_value(filter).unwrap();
        let or = Filter::Or {
            or: vec![filter.clone()],
        };
        crate::samples::check_all("ListQuery", vec![filter, or]);
    }

    fn adr_body() -> serde_json::Value {
        json!({
          "filter": { "and": [
            { "field": "status",   "op": "in",  "value": ["todo", "doing"] },
            { "or": [ { "field": "assignee", "op": "eq", "value": "@me" },
                      { "field": "assignee", "op": "is_null" } ] },
            { "field": "labels",   "op": "contains_any", "value": ["pricing"] },
            { "field": "due",      "op": "lt",  "value": { "relative": "+7d" } },
            { "field": "custom.region", "op": "eq", "value": "emea" },
            { "field": "linked",   "op": "has", "value": { "kind": "discussed_in", "ref": "M-41" } }
          ]},
          "text": "pricing page",
          "sort": [ { "field": "priority", "dir": "desc" }, { "field": "updated_at", "dir": "desc" } ],
          "group_by": { "field": "status", "per_group_limit": 25 },
          "limit": 50,
          "cursor": null
        })
    }

    fn cond(field: &str) -> Filter {
        Filter::Condition(Condition {
            field: field.into(),
            op: Op::Eq,
            value: Value::Bool(true),
        })
    }

    fn req(filter: Filter) -> QueryRequest {
        QueryRequest {
            filter: Some(filter),
            ..QueryRequest::default()
        }
    }

    fn invalid(r: &QueryRequest, needle: &str) {
        let err = r.validate().unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::InvalidQuery);
        assert!(
            err.to_string().contains(needle),
            "{err} should mention {needle}"
        );
    }

    #[test]
    fn adr_body_deserialises_with_typed_values() {
        let q: QueryRequest = serde_json::from_value(adr_body()).unwrap();
        let Some(Filter::And { and }) = &q.filter else {
            panic!("root is and")
        };
        assert_eq!(and.len(), 6);
        let value_of = |i: usize| match &and[i] {
            Filter::Condition(c) => c.value.clone(),
            other => panic!("not a condition: {other:?}"),
        };
        assert_eq!(
            value_of(0),
            Value::List(vec![
                Scalar::String("todo".into()),
                Scalar::String("doing".into())
            ])
        );
        assert!(matches!(&and[1], Filter::Or { or } if or.len() == 2));
        if let Filter::Or { or } = &and[1] {
            let Filter::Condition(c) = &or[0] else {
                panic!()
            };
            assert_eq!(c.value, Value::String("@me".into()));
            let Filter::Condition(c) = &or[1] else {
                panic!()
            };
            assert_eq!(c.op, Op::IsNull);
            assert_eq!(c.value, Value::Null);
        }
        assert_eq!(
            value_of(2),
            Value::List(vec![Scalar::String("pricing".into())])
        );
        assert_eq!(
            value_of(3),
            Value::Relative {
                relative: "+7d".into()
            }
        );
        assert_eq!(value_of(4), Value::String("emea".into()));
        assert_eq!(
            value_of(5),
            Value::Link {
                kind: "discussed_in".into(),
                reference: "M-41".parse().unwrap()
            }
        );
        assert_eq!(q.text.as_deref(), Some("pricing page"));
        assert_eq!(q.sort.len(), 2);
        assert_eq!(
            q.sort[0],
            SortKey {
                field: "priority".into(),
                dir: SortDir::Desc
            }
        );
        let g = q.group_by.as_ref().unwrap();
        assert_eq!(g.field, "status");
        assert_eq!(g.per_group_limit.get(), 25);
        assert_eq!(q.limit.get(), 50);
        assert!(q.cursor.is_none());
        assert!(!q.include_total);
        q.validate().unwrap();
        assert_eq!(serde_json::to_value(&q).unwrap(), adr_body());
    }

    #[rstest]
    #[case(json!(null), Value::Null)]
    #[case(json!(true), Value::Bool(true))]
    #[case(json!(5), Value::Number(5.into()))]
    #[case(json!("x"), Value::String("x".into()))]
    #[case(json!([1, "a", false]), Value::List(vec![
        Scalar::Number(1.into()), Scalar::String("a".into()), Scalar::Bool(false)]))]
    #[case(json!({"relative": "today"}), Value::Relative { relative: "today".into() })]
    fn value_kinds(#[case] json: serde_json::Value, #[case] expected: Value) {
        let v: Value = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(v, expected);
        assert_eq!(serde_json::to_value(&v).unwrap(), json);
    }

    #[rstest]
    #[case(json!({"relative": "today", "extra": 1}))]
    #[case(json!({"kind": "x"}))]
    #[case(json!({"kind": "x", "ref": "not a ref"}))]
    #[case(json!([null]))]
    #[case(json!([[1]]))]
    #[case(json!({}))]
    fn bad_values(#[case] json: serde_json::Value) {
        assert!(serde_json::from_value::<Value>(json).is_err());
    }

    #[test]
    fn include_total_defaults_to_false_and_round_trips_when_true() {
        let q: QueryRequest = serde_json::from_value(json!({})).unwrap();
        assert!(!q.include_total);
        assert_eq!(q.limit, Limit::default());
        assert!(q.filter.is_none() && q.sort.is_empty() && q.group_by.is_none());
        let q: QueryRequest = serde_json::from_value(json!({"include_total": true})).unwrap();
        assert!(q.include_total);
        assert_eq!(
            serde_json::to_value(&q).unwrap()["include_total"],
            json!(true)
        );
    }

    #[rstest]
    #[case(json!({"bogus": 1}))]
    #[case(json!({"filter": {"field": "a", "op": "eq", "value": 1, "bogus": 2}}))]
    #[case(json!({"filter": {"and": [], "bogus": 2}}))]
    #[case(json!({"sort": [{"field": "a", "dir": "asc", "bogus": 1}]}))]
    #[case(json!({"group_by": {"field": "a", "bogus": 1}}))]
    #[case(json!({"filter": {"and": [], "or": []}}))]
    #[case(json!({"filter": {"and": [], "field": "a"}}))]
    #[case(json!({"filter": {"field": "a"}}))]
    #[case(json!({"filter": {"op": "eq"}}))]
    #[case(json!({"filter": {}}))]
    #[case(json!({"filter": {"field": "a", "op": "nope"}}))]
    #[case(json!({"limit": 0}))]
    #[case(json!({"limit": 201}))]
    #[case(json!({"group_by": {"field": "a", "per_group_limit": 201}}))]
    fn rejected_bodies(#[case] body: serde_json::Value) {
        assert!(serde_json::from_value::<QueryRequest>(body).is_err());
    }

    #[test]
    fn sort_key_parse_list() {
        let keys = SortKey::parse_list("-priority,updated_at").unwrap();
        assert_eq!(
            keys,
            vec![
                SortKey {
                    field: "priority".into(),
                    dir: SortDir::Desc
                },
                SortKey {
                    field: "updated_at".into(),
                    dir: SortDir::Asc
                },
            ]
        );
        assert_eq!(SortKey::parse_list(" -a , b ").unwrap().len(), 2);
        assert_eq!(
            SortKey::parse_list("custom.region").unwrap()[0].field,
            "custom.region"
        );
        assert!(SortKey::parse_list("").unwrap().is_empty());
        for bad in ["-", "a,,b", ",", "a b", "-,a", "--a", "A"] {
            let err = SortKey::parse_list(bad).unwrap_err();
            assert_eq!(err.error_code(), ErrorCode::InvalidQuery, "{bad}");
        }
    }

    #[test]
    fn sort_key_display_round_trip() {
        let keys = SortKey::parse_list("-priority,updated_at").unwrap();
        let text: Vec<String> = keys.iter().map(ToString::to_string).collect();
        assert_eq!(text.join(","), "-priority,updated_at");
    }

    #[test]
    fn condition_limit_is_20() {
        let ok = req(Filter::And {
            and: (0..20).map(|i| cond(&format!("f{i}"))).collect(),
        });
        ok.validate().unwrap();
        let bad = req(Filter::And {
            and: (0..21).map(|i| cond(&format!("f{i}"))).collect(),
        });
        invalid(&bad, "20 conditions");
    }

    #[test]
    fn conditions_are_counted_across_nesting() {
        let half = |n: usize| Filter::Or {
            or: (0..n).map(|i| cond(&format!("f{i}"))).collect(),
        };
        let ok = req(Filter::And {
            and: vec![half(10), half(10)],
        });
        ok.validate().unwrap();
        let bad = req(Filter::And {
            and: vec![half(10), half(10), cond("x")],
        });
        invalid(&bad, "20 conditions");
    }

    #[test]
    fn depth_limit_is_3() {
        assert_eq!(depth(&cond("a")), 0);
        let d1 = Filter::And {
            and: vec![cond("a")],
        };
        let d2 = Filter::And {
            and: vec![Filter::Or {
                or: vec![cond("a")],
            }],
        };
        let d3 = Filter::And {
            and: vec![Filter::Or {
                or: vec![Filter::And {
                    and: vec![cond("a")],
                }],
            }],
        };
        let d4 = Filter::And {
            and: vec![Filter::Or {
                or: vec![Filter::And {
                    and: vec![Filter::Or {
                        or: vec![cond("a")],
                    }],
                }],
            }],
        };
        assert_eq!(
            [depth(&d1), depth(&d2), depth(&d3), depth(&d4)],
            [1, 2, 3, 4]
        );
        for f in [cond("a"), d1, d2, d3] {
            req(f).validate().unwrap();
        }
        invalid(&req(d4), "depth 3");
    }

    fn empty_groups(n: usize) -> Filter {
        Filter::And {
            and: (0..n).map(|_| Filter::Or { or: vec![] }).collect(),
        }
    }

    #[test]
    fn node_limit_is_64() {
        // One root group plus 63 empty groups is exactly 64 nodes.
        req(empty_groups(63)).validate().unwrap();
        invalid(&req(empty_groups(64)), "64 nodes");
    }

    #[test]
    fn a_million_empty_groups_fail_fast_on_the_node_limit() {
        invalid(&req(empty_groups(1_000_000)), "64 nodes");
    }

    #[test]
    fn empty_groups_still_count_as_depth() {
        let d4 = Filter::And {
            and: vec![Filter::Or {
                or: vec![Filter::And {
                    and: vec![Filter::Or { or: vec![] }],
                }],
            }],
        };
        invalid(&req(d4), "depth 3");
    }

    fn list_cond(n: usize) -> Filter {
        Filter::Condition(Condition {
            field: "status".into(),
            op: Op::In,
            value: Value::List((0..n).map(|i| Scalar::Number(i.into())).collect()),
        })
    }

    #[test]
    fn list_limit_is_500() {
        req(list_cond(500)).validate().unwrap();
        invalid(&req(list_cond(501)), "500 items");
    }

    #[test]
    fn no_filter_is_valid() {
        QueryRequest::default().validate().unwrap();
    }

    #[test]
    fn per_group_limit_is_a_strict_limit() {
        let g = GroupBy {
            field: "status".into(),
            per_group_limit: Limit::new(200).unwrap(),
            group_key: None,
        };
        assert_eq!(g.per_group_limit.get(), 200);
        let err = Limit::new(201).unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::InvalidQuery);
        let err = serde_json::from_value::<GroupBy>(json!({"field": "a", "per_group_limit": 201}))
            .unwrap_err();
        assert!(err.to_string().contains("limit"), "{err}");
    }

    fn group(v: serde_json::Value) -> GroupBy {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn group_key_absent_null_string_number_round_trip() {
        let cases = [
            (json!({"field": "s", "per_group_limit": 25}), None),
            (
                json!({"field": "s", "per_group_limit": 25, "group_key": null}),
                Some(GroupKey::Null),
            ),
            (
                json!({"field": "s", "per_group_limit": 25, "group_key": "todo"}),
                Some(GroupKey::Scalar(Scalar::String("todo".into()))),
            ),
            (
                json!({"field": "s", "per_group_limit": 25, "group_key": 3}),
                Some(GroupKey::Scalar(Scalar::Number(3.into()))),
            ),
        ];
        for (body, expected) in cases {
            let g = group(body.clone());
            assert_eq!(g.group_key, expected);
            assert_eq!(serde_json::to_value(&g).unwrap(), body);
        }
    }

    #[test]
    fn load_more_request_with_group_key_deserialises() {
        for key in [json!("todo"), json!(null)] {
            let body =
                json!({"group_by": {"field": "status", "per_group_limit": 25, "group_key": key}});
            let req: QueryRequest = serde_json::from_value(body.clone()).unwrap();
            assert_eq!(
                serde_json::to_value(&req).unwrap()["group_by"],
                body["group_by"]
            );
        }
    }

    #[test]
    fn group_by_still_rejects_unknown_fields() {
        let r = serde_json::from_value::<GroupBy>(json!({"field": "a", "group_keys": "x"}));
        assert!(r.is_err());
    }
}

#[cfg(test)]
mod contains_none_tests {
    #[test]
    fn contains_none_has_a_stable_wire_string() {
        let op: super::Op = serde_json::from_str("\"contains_none\"").unwrap();
        assert_eq!(serde_json::to_string(&op).unwrap(), "\"contains_none\"");
    }
}
