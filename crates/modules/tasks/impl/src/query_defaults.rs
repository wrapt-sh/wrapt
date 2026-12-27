//! Tasks defaults over the canonical query AST; saved queries remain plain QueryRequests.

use wrapt_core::query::{Condition, Filter, Op, QueryError, QueryRequest, Scalar, Value};
use wrapt_tasks_api::CompletedWindow;

/// Options supplied alongside a plain query, or stored in a saved view's layout.
#[derive(Debug, Clone, Default)]
pub(crate) struct Options {
    pub(crate) completed_window: CompletedWindow,
    pub(crate) include_suggested: bool,
    pub(crate) view: Option<String>,
}

pub(crate) fn condition(field: &str, op: Op, value: Value) -> Filter {
    Filter::Condition(Condition {
        field: field.into(),
        op,
        value,
    })
}
pub(crate) fn strings(values: &[&str]) -> Value {
    Value::List(values.iter().map(|v| Scalar::String((*v).into())).collect())
}
pub(crate) fn and(filters: impl IntoIterator<Item = Filter>) -> Option<Filter> {
    let mut terms = Vec::new();
    for f in filters {
        match f {
            Filter::And { and } if !and.is_empty() => terms.extend(and),
            other => terms.push(other),
        }
    }
    match terms.len() {
        0 => None,
        1 => terms.pop(),
        _ => Some(Filter::And { and: terms }),
    }
}
fn mentions(filter: &Filter, test: &impl Fn(&Condition) -> bool) -> bool {
    match filter {
        Filter::Condition(c) => test(c),
        Filter::And { and: children } | Filter::Or { or: children } => {
            children.iter().any(|f| mentions(f, test))
        }
    }
}
fn status(c: &Condition, values: &[&str]) -> bool {
    c.field == "status"
        && match &c.value {
            Value::String(s) => values.contains(&s.as_str()),
            Value::List(items) => items
                .iter()
                .any(|v| matches!(v,Scalar::String(s) if values.contains(&s.as_str()))),
            _ => false,
        }
}
/// Validates the client request and builds a separately budgeted view/default filter.
pub(crate) fn apply(
    request: QueryRequest,
    options: &Options,
) -> Result<(QueryRequest, Option<Filter>), QueryError> {
    request.validate()?;
    let mut include_suggested = options.include_suggested;
    let view_filter = if let Some(id) = &options.view {
        let views = crate::views::built_ins();
        let view = views.iter().find(|v| v.id == *id).ok_or_else(|| {
            QueryError::new(format!(
                "unknown Tasks built-in view; valid views: {}",
                views
                    .iter()
                    .map(|v| v.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
        include_suggested |= view.layout.include_suggested;
        view.query.filter.clone()
    } else {
        None
    };
    let filters = || request.filter.iter().chain(view_filter.iter());
    let suggested =
        include_suggested || filters().any(|f| mentions(f, &|c| status(c, &["suggested"])));
    let explicit = filters().any(|f| {
        mentions(f, &|c| {
            status(c, &["done", "canceled"])
                || matches!(
                    c.field.as_str(),
                    "archived_at" | "completed_at" | "canceled_at"
                )
        })
    });
    let mut filters: Vec<_> = view_filter.into_iter().collect();
    if !suggested {
        filters.push(condition(
            "status",
            Op::Neq,
            Value::String("suggested".into()),
        ));
    }
    if !explicit && options.completed_window != CompletedWindow::All {
        let relative = format!("-{}", options.completed_window.as_str());
        let recent = |state, field| Filter::And {
            and: vec![
                condition("status", Op::Eq, Value::String(state)),
                condition(
                    field,
                    Op::Gte,
                    Value::Relative {
                        relative: relative.clone(),
                    },
                ),
            ],
        };
        filters.push(Filter::Or {
            or: vec![
                condition("status", Op::NotIn, strings(&["done", "canceled"])),
                recent("done".into(), "completed_at"),
                recent("canceled".into(), "canceled_at"),
            ],
        });
    }
    Ok((request, and(filters)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use serde_json::json;

    fn request(filter: serde_json::Value) -> QueryRequest {
        QueryRequest {
            filter: Some(serde_json::from_value(filter).unwrap()),
            ..QueryRequest::default()
        }
    }
    fn names(filter: &Filter) -> Vec<&str> {
        match filter {
            Filter::Condition(c) => vec![c.field.as_str()],
            Filter::And { and: children } | Filter::Or { or: children } => {
                children.iter().flat_map(names).collect()
            }
        }
    }
    #[test]
    fn default_ast_excludes_suggested_and_limits_both_closed_statuses() {
        let (q, base) = apply(QueryRequest::default(), &Options::default()).unwrap();
        assert_eq!(q, QueryRequest::default());
        assert_eq!(
            serde_json::to_value(base).unwrap(),
            json!({"and":[
                {"field":"status","op":"neq","value":"suggested"},
                {"or":[
                    {"field":"status","op":"not_in","value":["done","canceled"]},
                    {"and":[{"field":"status","op":"eq","value":"done"},{"field":"completed_at","op":"gte","value":{"relative":"-14d"}}]},
                    {"and":[{"field":"status","op":"eq","value":"canceled"},{"field":"canceled_at","op":"gte","value":{"relative":"-14d"}}]}
                ]}
            ]})
        );
    }
    #[test]
    fn explicit_overrides_are_found_anywhere_in_the_client_tree() {
        for leaf in [
            json!({"field":"status","op":"eq","value":"done"}),
            json!({"field":"status","op":"in","value":["todo","canceled"]}),
            json!({"field":"status","op":"neq","value":"done"}),
            json!({"field":"archived_at","op":"is_null"}),
            json!({"field":"completed_at","op":"gte","value":{"relative":"-30d"}}),
            json!({"field":"canceled_at","op":"is_null"}),
        ] {
            let input = request(
                json!({"or":[{"field":"title","op":"eq","value":"fictional"},{"and":[leaf]}]}),
            );
            let (q, base) = apply(input.clone(), &Options::default()).unwrap();
            assert_eq!(q, input);
            assert_eq!(names(base.as_ref().unwrap()), ["status"]);
            assert_eq!(
                serde_json::to_value(base).unwrap(),
                json!({"field":"status","op":"neq","value":"suggested"})
            );
        }
        let input = request(
            json!({"or":[{"field":"status","op":"in","value":["todo","suggested"]},{"field":"status","op":"eq","value":"done"}]}),
        );
        assert_eq!(
            apply(input.clone(), &Options::default()).unwrap(),
            (input, None)
        );
    }
    #[test]
    fn all_and_include_suggested_leave_the_clients_query_intact() {
        let input = request(json!({"field":"title","op":"contains","value":"billing"}));
        assert_eq!(
            apply(
                input.clone(),
                &Options {
                    completed_window: CompletedWindow::All,
                    include_suggested: true,
                    view: None
                }
            )
            .unwrap(),
            (input, None)
        );
    }

    #[test]
    fn defaults_and_the_view_are_separate_from_the_unchanged_client_request() {
        let input = request(json!({"field":"title","op":"eq","value":"Fictional"}));
        let defaults = json!({"and":[
            {"field":"status","op":"neq","value":"suggested"},
            {"or":[
                {"field":"status","op":"not_in","value":["done","canceled"]},
                {"and":[{"field":"status","op":"eq","value":"done"},{"field":"completed_at","op":"gte","value":{"relative":"-14d"}}]},
                {"and":[{"field":"status","op":"eq","value":"canceled"},{"field":"canceled_at","op":"gte","value":{"relative":"-14d"}}]}
            ]}
        ]});
        let actual = apply(input.clone(), &Options::default()).unwrap();
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            json!([input, defaults])
        );
        let mut base = defaults["and"].as_array().unwrap().clone();
        base.insert(0, json!({"field":"status","op":"in","value":["backlog","todo","in_progress","in_review"]}));
        base.insert(
            1,
            json!({"field":"due","op":"lt","value":{"relative":"today"}}),
        );
        let actual = apply(
            input.clone(),
            &Options {
                view: Some("overdue".into()),
                ..Options::default()
            },
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            json!([input, {"and":base}])
        );
    }
}
