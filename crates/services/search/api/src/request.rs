//! The query request, its bounds and its validation (plan D9).
//!
//! Validation lives here, in one place: the REST and MCP layers only parse into
//! [`SearchRequest`]; [`SearchRequest::validate`] enforces every bound and resolves the defaults.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use crate::error::SearchError;

/// The bounds of a request.
pub mod bounds {
    /// Shortest query, in characters, after trimming.
    pub const Q_MIN: usize = 1;
    /// Longest query, in characters, after trimming.
    pub const Q_MAX: usize = 200;
    /// Most kinds in one request.
    pub const KINDS_MAX: usize = 20;
    /// Most facet conditions.
    pub const FACET_CONDITIONS_MAX: usize = 10;
    /// Most facet values over all conditions.
    pub const FACET_VALUES_MAX: usize = 50;
    /// Longest facet name.
    pub const FACET_NAME_MAX: usize = 32;
    /// Largest `limit` with `group=kind`.
    pub const LIMIT_KIND_MAX: u32 = 20;
    /// Default `limit` with `group=kind`.
    pub const LIMIT_KIND_DEFAULT: u32 = 5;
    /// Largest `limit` with `group=none`.
    pub const LIMIT_NONE_MAX: u32 = 100;
    /// Default `limit` with `group=none`.
    pub const LIMIT_NONE_DEFAULT: u32 = 20;
}

/// How a query is answered.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Exact, full-text and trigram retrieval.
    #[default]
    Lexical,
    /// Lexical plus vectors; not available until Phase 3.
    Hybrid,
    /// Vectors only; not available until Phase 3.
    Semantic,
}

/// How the hits are grouped.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    /// One group per kind, `limit` hits each (the palette).
    #[default]
    Kind,
    /// One flat list with a cursor (the search page).
    None,
}

/// A facet comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FacetOp {
    /// The facet equals the value.
    Eq,
    /// The facet equals one of the values.
    In,
}

/// One condition of a [`FacetFilter`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FacetCondition {
    /// The facet name, `^[a-z][a-z0-9_]{0,31}$`.
    pub field: String,
    /// `eq` (a string, number or boolean) or `in` (a non-empty list of them).
    pub op: FacetOp,
    /// The value or values.
    #[schema(value_type = Object)]
    pub value: Value,
}

/// The restricted filter AST of search: an `and` of facet conditions (ADR-0004's shape).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FacetFilter {
    /// All conditions must hold.
    pub and: Vec<FacetCondition>,
}

/// A search request as the REST and MCP layers parse it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchRequest {
    /// The query text.
    pub q: String,
    /// Only these kinds; absent means all.
    #[serde(default)]
    pub kinds: Option<Vec<String>>,
    /// Facet conditions.
    #[serde(default)]
    pub facets: Option<FacetFilter>,
    /// Only `lexical` is available.
    #[serde(default)]
    pub mode: Mode,
    /// Grouping.
    #[serde(default)]
    pub group: Group,
    /// Hits per group (`group=kind`) or in the list (`group=none`).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Continues a `group=none` list.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The project to search in, a slug or id; `all` means every project the caller can see.
    /// Absent adds no filter (ADR-0112 "Search"): the caller's visibility still applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// A request that passed [`SearchRequest::validate`], with defaults resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedRequest {
    /// The trimmed query.
    pub q: String,
    /// The kinds, when restricted.
    pub kinds: Option<Vec<String>>,
    /// The facet conditions (empty when none).
    pub facets: Vec<FacetCondition>,
    /// The grouping.
    pub group: Group,
    /// The effective limit.
    pub limit: u32,
    /// The cursor, when continuing.
    pub cursor: Option<String>,
    /// The `project` parameter, trimmed; `None` when absent or blank.
    pub project: Option<String>,
}

fn is_kind(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn is_facet_name(s: &str) -> bool {
    s.len() <= bounds::FACET_NAME_MAX && is_kind(s)
}

fn is_scalar(v: &Value) -> bool {
    matches!(v, Value::String(_) | Value::Number(_) | Value::Bool(_))
}

fn validate_facets(filter: &FacetFilter) -> Result<(), SearchError> {
    if filter.and.is_empty() {
        return Err(SearchError::invalid(
            "/facets/and",
            "needs at least one condition",
        ));
    }
    if filter.and.len() > bounds::FACET_CONDITIONS_MAX {
        return Err(SearchError::invalid(
            "/facets/and",
            format!("at most {} conditions", bounds::FACET_CONDITIONS_MAX),
        ));
    }
    let mut values = 0usize;
    for (i, c) in filter.and.iter().enumerate() {
        if !is_facet_name(&c.field) {
            return Err(SearchError::invalid(
                format!("/facets/and/{i}/field"),
                "a facet name is [a-z][a-z0-9_]{0,31}",
            ));
        }
        match (c.op, &c.value) {
            (FacetOp::Eq, v) if is_scalar(v) => values += 1,
            (FacetOp::Eq, _) => {
                return Err(SearchError::invalid(
                    format!("/facets/and/{i}/value"),
                    "`eq` takes a string, a number or a boolean",
                ));
            }
            (FacetOp::In, Value::Array(items))
                if !items.is_empty() && items.iter().all(is_scalar) =>
            {
                values += items.len();
            }
            (FacetOp::In, _) => {
                return Err(SearchError::invalid(
                    format!("/facets/and/{i}/value"),
                    "`in` takes a non-empty list of strings, numbers or booleans",
                ));
            }
        }
    }
    if values > bounds::FACET_VALUES_MAX {
        return Err(SearchError::invalid(
            "/facets/and",
            format!("at most {} values in total", bounds::FACET_VALUES_MAX),
        ));
    }
    Ok(())
}

impl SearchRequest {
    /// Enforces every bound of plan D9 and resolves the defaults.
    ///
    /// # Errors
    ///
    /// [`SearchError::InvalidQuery`] with the JSON pointer of the first offending parameter.
    pub fn validate(&self) -> Result<ValidatedRequest, SearchError> {
        let q = self.q.trim();
        let q_len = q.chars().count();
        if !(bounds::Q_MIN..=bounds::Q_MAX).contains(&q_len) {
            return Err(SearchError::invalid(
                "/q",
                format!("must be {} to {} characters", bounds::Q_MIN, bounds::Q_MAX),
            ));
        }
        if let Some(kinds) = &self.kinds {
            if kinds.is_empty() || kinds.len() > bounds::KINDS_MAX {
                return Err(SearchError::invalid(
                    "/kinds",
                    format!("must list 1 to {} kinds", bounds::KINDS_MAX),
                ));
            }
            if let Some(i) = kinds.iter().position(|k| !is_kind(k)) {
                return Err(SearchError::invalid(
                    format!("/kinds/{i}"),
                    "a kind is [a-z][a-z0-9_]*",
                ));
            }
        }
        let facets = match &self.facets {
            Some(f) => {
                validate_facets(f)?;
                f.and.clone()
            }
            None => Vec::new(),
        };
        match self.mode {
            Mode::Lexical => {}
            Mode::Hybrid => return Err(unavailable_mode("hybrid")),
            Mode::Semantic => return Err(unavailable_mode("semantic")),
        }
        let (max, default) = match self.group {
            Group::Kind => (bounds::LIMIT_KIND_MAX, bounds::LIMIT_KIND_DEFAULT),
            Group::None => (bounds::LIMIT_NONE_MAX, bounds::LIMIT_NONE_DEFAULT),
        };
        let limit = self.limit.unwrap_or(default);
        if !(1..=max).contains(&limit) {
            return Err(SearchError::invalid(
                "/limit",
                format!("must be 1 to {max}"),
            ));
        }
        if self.group == Group::Kind && self.cursor.is_some() {
            return Err(SearchError::invalid(
                "/cursor",
                "a cursor needs group=none (each group carries its own next_cursor)",
            ));
        }
        if self.cursor.as_deref().is_some_and(str::is_empty) {
            return Err(SearchError::invalid("/cursor", "must not be empty"));
        }
        Ok(ValidatedRequest {
            q: q.to_owned(),
            kinds: self.kinds.clone(),
            facets,
            group: self.group,
            limit,
            cursor: self.cursor.clone(),
            project: self
                .project
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_owned),
        })
    }
}

fn unavailable_mode(name: &str) -> SearchError {
    SearchError::invalid(
        "/mode",
        format!("mode `{name}` is not available until semantic search ships (Phase 3)"),
    )
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    fn req(q: &str) -> SearchRequest {
        SearchRequest {
            q: q.into(),
            kinds: None,
            facets: None,
            mode: Mode::Lexical,
            group: Group::Kind,
            limit: None,
            cursor: None,
            project: None,
        }
    }

    fn pointer(err: SearchError) -> String {
        match err {
            SearchError::InvalidQuery { pointer, .. } => pointer,
            other => panic!("not invalid_query: {other:?}"),
        }
    }

    fn facets(value: Value) -> Option<FacetFilter> {
        Some(serde_json::from_value(value).expect("filter"))
    }

    #[test]
    fn defaults_are_resolved() {
        let v = req("  nort  ").validate().expect("valid");
        assert_eq!((v.q.as_str(), v.group, v.limit), ("nort", Group::Kind, 5));
        let v = SearchRequest {
            group: Group::None,
            ..req("x")
        }
        .validate()
        .expect("valid");
        assert_eq!(v.limit, 20);
    }

    #[rstest]
    #[case("", false)]
    #[case("   ", false)]
    #[case("a", true)]
    #[case(&"x".repeat(200), true)]
    #[case(&"x".repeat(201), false)]
    #[case(&"\u{e9}".repeat(200), true)]
    fn q_is_one_to_two_hundred_characters(#[case] q: &str, #[case] ok: bool) {
        match req(q).validate() {
            Ok(_) => assert!(ok),
            Err(e) => {
                assert!(!ok);
                assert_eq!(pointer(e), "/q");
            }
        }
    }

    #[rstest]
    #[case(Group::Kind, 0, false)]
    #[case(Group::Kind, 1, true)]
    #[case(Group::Kind, 20, true)]
    #[case(Group::Kind, 21, false)]
    #[case(Group::None, 0, false)]
    #[case(Group::None, 100, true)]
    #[case(Group::None, 101, false)]
    fn limits_follow_the_grouping(#[case] group: Group, #[case] limit: u32, #[case] ok: bool) {
        let r = SearchRequest {
            group,
            limit: Some(limit),
            ..req("x")
        };
        assert_eq!(r.validate().is_ok(), ok);
    }

    #[test]
    fn a_blank_project_counts_as_absent_and_a_named_one_is_trimmed() {
        let v = req("x").validate().expect("valid");
        assert_eq!(v.project, None);
        let blank = SearchRequest {
            project: Some("  ".into()),
            ..req("x")
        };
        assert_eq!(blank.validate().expect("valid").project, None);
        let named = SearchRequest {
            project: Some(" halcyon ".into()),
            ..req("x")
        };
        assert_eq!(
            named.validate().expect("valid").project.as_deref(),
            Some("halcyon")
        );
    }

    #[test]
    fn a_cursor_needs_group_none() {
        let r = SearchRequest {
            cursor: Some("abc".into()),
            ..req("x")
        };
        assert_eq!(pointer(r.validate().unwrap_err()), "/cursor");
        let r = SearchRequest {
            group: Group::None,
            cursor: Some("abc".into()),
            ..req("x")
        };
        assert!(r.validate().is_ok());
    }

    #[rstest]
    #[case(vec![], false)]
    #[case(vec!["task".to_owned()], true)]
    #[case(vec!["Task".to_owned()], false)]
    #[case(vec!["1task".to_owned()], false)]
    #[case(vec!["a-b".to_owned()], false)]
    #[case(vec!["a_b2".to_owned()], true)]
    fn kinds_match_the_grammar(#[case] kinds: Vec<String>, #[case] ok: bool) {
        let r = SearchRequest {
            kinds: Some(kinds),
            ..req("x")
        };
        assert_eq!(r.validate().is_ok(), ok);
    }

    #[test]
    fn at_most_twenty_kinds() {
        let many = |n: usize| (0..n).map(|i| format!("k{i}")).collect::<Vec<_>>();
        assert!(
            SearchRequest {
                kinds: Some(many(20)),
                ..req("x")
            }
            .validate()
            .is_ok()
        );
        assert!(
            SearchRequest {
                kinds: Some(many(21)),
                ..req("x")
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn hybrid_and_semantic_are_not_available_yet() {
        for mode in [Mode::Hybrid, Mode::Semantic] {
            let err = SearchRequest { mode, ..req("x") }.validate().unwrap_err();
            assert_eq!(pointer(err), "/mode");
        }
    }

    #[rstest]
    #[case(json!({"and": [{"field": "status", "op": "eq", "value": "open"}]}), true)]
    #[case(json!({"and": [{"field": "points", "op": "eq", "value": 3}]}), true)]
    #[case(json!({"and": [{"field": "done", "op": "eq", "value": false}]}), true)]
    #[case(json!({"and": [{"field": "status", "op": "in", "value": ["open", "blocked"]}]}), true)]
    #[case(json!({"and": [{"field": "status", "op": "eq", "value": null}]}), false)]
    #[case(json!({"and": [{"field": "status", "op": "eq", "value": ["a"]}]}), false)]
    #[case(json!({"and": [{"field": "status", "op": "in", "value": []}]}), false)]
    #[case(json!({"and": [{"field": "status", "op": "in", "value": "open"}]}), false)]
    #[case(json!({"and": [{"field": "status", "op": "in", "value": [{"a": 1}]}]}), false)]
    #[case(json!({"and": [{"field": "Status", "op": "eq", "value": "x"}]}), false)]
    #[case(json!({"and": [{"field": "a.b", "op": "eq", "value": "x"}]}), false)]
    #[case(json!({"and": []}), false)]
    fn facet_conditions_are_restricted(#[case] filter: Value, #[case] ok: bool) {
        let r = SearchRequest {
            facets: facets(filter),
            ..req("x")
        };
        assert_eq!(r.validate().is_ok(), ok);
    }

    #[test]
    fn facet_limits() {
        let cond = |i: usize| json!({"field": format!("f{i}"), "op": "eq", "value": "x"});
        let ten: Vec<_> = (0..10).map(cond).collect();
        let eleven: Vec<_> = (0..11).map(cond).collect();
        assert!(
            SearchRequest {
                facets: facets(json!({"and": ten})),
                ..req("x")
            }
            .validate()
            .is_ok()
        );
        let err = SearchRequest {
            facets: facets(json!({"and": eleven})),
            ..req("x")
        }
        .validate();
        assert_eq!(pointer(err.unwrap_err()), "/facets/and");
        let vals = |n: usize| (0..n).map(|i| json!(i)).collect::<Vec<_>>();
        let fifty = json!({"and": [{"field": "a", "op": "in", "value": vals(50)}]});
        let fifty_one = json!({"and": [{"field": "a", "op": "in", "value": vals(51)}]});
        assert!(
            SearchRequest {
                facets: facets(fifty),
                ..req("x")
            }
            .validate()
            .is_ok()
        );
        assert!(
            SearchRequest {
                facets: facets(fifty_one),
                ..req("x")
            }
            .validate()
            .is_err()
        );
        let long_name = "a".repeat(33);
        let r = SearchRequest {
            facets: facets(json!({"and": [{"field": long_name, "op": "eq", "value": 1}]})),
            ..req("x")
        };
        assert_eq!(pointer(r.validate().unwrap_err()), "/facets/and/0/field");
    }

    #[test]
    fn unknown_filter_members_do_not_parse() {
        let bad = json!({"and": [{"field": "a", "op": "eq", "value": 1, "extra": 1}]});
        assert!(serde_json::from_value::<FacetFilter>(bad).is_err());
        let or = json!({"or": []});
        assert!(serde_json::from_value::<FacetFilter>(or).is_err());
        let neq = json!({"and": [{"field": "a", "op": "neq", "value": 1}]});
        assert!(serde_json::from_value::<FacetFilter>(neq).is_err());
    }

    #[test]
    fn the_request_parses_with_defaults_and_refuses_unknown_members() {
        let r: SearchRequest = serde_json::from_value(json!({"q": "x"})).expect("parses");
        assert_eq!(
            (r.mode, r.group, r.limit),
            (Mode::Lexical, Group::Kind, None)
        );
        assert!(serde_json::from_value::<SearchRequest>(json!({"q": "x", "zzz": 1})).is_err());
    }
}
