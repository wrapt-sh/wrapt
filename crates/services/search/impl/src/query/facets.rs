//! Facet conditions as JSONB comparisons (plan D9). Validation is `SearchRequest::validate`'s;
//! this only compiles what it accepted. Every name and value is bound.
//!
//! `d.facets -> $name = $value::jsonb` compares JSON values, so `"1"` and `1` differ, and a
//! missing facet (`NULL`) never matches.

use serde_json::Value;
use sqlx::{Postgres, QueryBuilder};
use wrapt_search_api::{FacetCondition, FacetOp};

/// Appends ` AND <condition>` for every condition, over the document aliased `alias`.
pub(crate) fn push_conditions(
    qb: &mut QueryBuilder<Postgres>,
    alias: &str,
    conditions: &[FacetCondition],
) {
    for condition in conditions {
        qb.push(format!(" AND {alias}.facets -> "));
        qb.push_bind(condition.field.clone());
        match (condition.op, &condition.value) {
            (FacetOp::In, Value::Array(values)) => {
                qb.push(" = ANY(");
                qb.push_bind(values.clone());
                qb.push("::jsonb[])");
            }
            // `eq`, and an `in` that is not a list (validation refuses it; compared as one value).
            (_, value) => {
                qb.push(" = ");
                qb.push_bind(value.clone());
                qb.push("::jsonb");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use sqlx::Execute;

    use super::*;

    fn sql(conditions: &[FacetCondition]) -> String {
        let mut qb = QueryBuilder::<Postgres>::new("WHERE true");
        push_conditions(&mut qb, "d", conditions);
        qb.build().sql().as_str().to_owned()
    }

    fn cond(field: &str, op: FacetOp, value: Value) -> FacetCondition {
        FacetCondition {
            field: field.to_owned(),
            op,
            value,
        }
    }

    #[test]
    fn no_conditions_add_nothing() {
        assert_eq!(sql(&[]), "WHERE true");
    }

    #[test]
    fn eq_compares_jsonb_with_both_sides_bound() {
        assert_eq!(
            sql(&[cond("status", FacetOp::Eq, json!("open"))]),
            "WHERE true AND d.facets -> $1 = $2::jsonb"
        );
    }

    #[test]
    fn in_compares_with_a_bound_jsonb_array() {
        assert_eq!(
            sql(&[cond("points", FacetOp::In, json!([1, 2, 3]))]),
            "WHERE true AND d.facets -> $1 = ANY($2::jsonb[])"
        );
    }

    #[test]
    fn conditions_are_anded_in_order_with_numbered_binds() {
        let text = sql(&[
            cond("a", FacetOp::Eq, json!(true)),
            cond("b", FacetOp::In, json!(["x", "y"])),
            cond("c", FacetOp::Eq, json!(1.5)),
        ]);
        assert_eq!(
            text,
            "WHERE true AND d.facets -> $1 = $2::jsonb AND d.facets -> $3 = ANY($4::jsonb[]) \
             AND d.facets -> $5 = $6::jsonb"
        );
    }

    #[test]
    fn a_value_never_reaches_the_sql_text() {
        let text = sql(&[cond("status", FacetOp::Eq, json!("x'); DROP TABLE y; --"))]);
        assert!(!text.contains("DROP"), "{text}");
    }
}
