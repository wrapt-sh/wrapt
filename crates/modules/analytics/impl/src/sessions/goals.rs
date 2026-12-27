//! Goals in the session SQL (plan DT5 D6): the slugs whose event match holds for an event.
//!
//! `goal_hits` = `arrayFilter(x -> x != '', [if(<match>, '<slug>', ''), ...])`. Slugs, event
//! names and property keys are emitted only after their regex check; every value goes through
//! [`ch_string_literal`]. A goal that fails a check is skipped with a warning (its stored data
//! was validated on the way in, so this is a guard, not a code path).

use wrapt_analytics_api::{EventMatch, MatchFilter, MatchOp, SessionGoal};

use super::sql::ch_string_literal;

fn slug_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

fn event_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0] == b'$' || b[0].is_ascii_lowercase())
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

fn key_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0] == b'$' || b[0] == b'_' || b[0].is_ascii_lowercase())
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// One filter as a boolean expression, or `None` when its field or key fails the check.
fn filter_sql(f: &MatchFilter) -> Option<String> {
    let value = ch_string_literal(&f.value);
    let (text, present) = match f.field.as_str() {
        "path" | "host" => (f.field.clone(), None),
        other => {
            let key = other.strip_prefix("properties.")?;
            if !key_ok(key) {
                return None;
            }
            let column = format!("properties.`{key}`");
            (
                format!("ifNull(CAST({column}, 'Nullable(String)'), '')"),
                Some(column),
            )
        }
    };
    let positive = match f.op {
        MatchOp::Eq => format!("{text} = {value}"),
        MatchOp::Contains => format!("position({text}, {value}) > 0"),
        MatchOp::StartsWith => format!("startsWith({text}, {value})"),
        MatchOp::Neq => format!("{text} != {value}"),
        MatchOp::NotContains => format!("position({text}, {value}) = 0"),
    };
    let negative = matches!(f.op, MatchOp::Neq | MatchOp::NotContains);
    Some(match (present, negative) {
        (None, _) => format!("({positive})"),
        // A missing key never matches a positive comparison and always matches a negative one.
        (Some(column), false) => format!("({column} IS NOT NULL AND {positive})"),
        (Some(column), true) => format!("({column} IS NULL OR {positive})"),
    })
}

fn match_sql(m: &EventMatch) -> Option<String> {
    if !event_ok(&m.event) {
        return None;
    }
    let mut parts = vec![format!("event = {}", ch_string_literal(&m.event))];
    for f in &m.filters {
        parts.push(filter_sql(f)?);
    }
    Some(parts.join(" AND "))
}

/// The `goal_hits` column expression for a property's goals.
#[must_use]
pub(crate) fn goal_hits_expression(goals: &[SessionGoal]) -> String {
    let mut items = Vec::new();
    for goal in goals {
        if !slug_ok(&goal.slug) {
            tracing::warn!("a goal slug failed its check; the goal is skipped");
            continue;
        }
        let Some(cond) = match_sql(&goal.matches) else {
            tracing::warn!(goal = %goal.slug, "a goal match failed its check; the goal is skipped");
            continue;
        };
        items.push(format!("if({cond}, {}, '')", ch_string_literal(&goal.slug)));
    }
    if items.is_empty() {
        "CAST([] AS Array(String))".to_owned()
    } else {
        format!("arrayFilter(x -> x != '', [{}])", items.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goal(slug: &str, event: &str, filters: Vec<(&str, MatchOp, &str)>) -> SessionGoal {
        SessionGoal {
            slug: slug.to_owned(),
            matches: EventMatch {
                event: event.to_owned(),
                filters: filters
                    .into_iter()
                    .map(|(field, op, value)| MatchFilter {
                        field: field.to_owned(),
                        op,
                        value: value.to_owned(),
                    })
                    .collect(),
            },
        }
    }

    #[test]
    fn no_goals_is_an_empty_string_array() {
        assert_eq!(goal_hits_expression(&[]), "CAST([] AS Array(String))");
    }

    #[test]
    fn path_and_host_filters_render_per_operator() {
        let g = goal(
            "docs_visit",
            "$pageview",
            vec![
                ("path", MatchOp::StartsWith, "/docs/"),
                ("path", MatchOp::Eq, "/pricing"),
                ("host", MatchOp::Neq, "staging.example"),
                ("path", MatchOp::Contains, "guide"),
                ("host", MatchOp::NotContains, "test"),
            ],
        );
        assert_eq!(
            goal_hits_expression(&[g]),
            "arrayFilter(x -> x != '', [if(event = '$pageview' AND (startsWith(path, '/docs/')) \
AND (path = '/pricing') AND (host != 'staging.example') AND (position(path, 'guide') > 0) \
AND (position(host, 'test') = 0), 'docs_visit', '')])"
        );
    }

    #[test]
    fn property_filters_guard_a_missing_key() {
        let c = "properties.`data_track`";
        let t = "ifNull(CAST(properties.`data_track`, 'Nullable(String)'), '')";
        for (op, want) in [
            (MatchOp::Eq, format!("({c} IS NOT NULL AND {t} = 'v')")),
            (MatchOp::Neq, format!("({c} IS NULL OR {t} != 'v')")),
            (
                MatchOp::Contains,
                format!("({c} IS NOT NULL AND position({t}, 'v') > 0)"),
            ),
            (
                MatchOp::NotContains,
                format!("({c} IS NULL OR position({t}, 'v') = 0)"),
            ),
            (
                MatchOp::StartsWith,
                format!("({c} IS NOT NULL AND startsWith({t}, 'v'))"),
            ),
        ] {
            let g = goal("g", "$click", vec![("properties.data_track", op, "v")]);
            assert_eq!(
                goal_hits_expression(&[g]),
                format!("arrayFilter(x -> x != '', [if(event = '$click' AND {want}, 'g', '')])"),
                "{op:?}"
            );
        }
    }

    #[test]
    fn two_goals_are_two_items_in_order() {
        let a = goal("a", "signup", vec![]);
        let b = goal("b", "$pageview", vec![]);
        assert_eq!(
            goal_hits_expression(&[a, b]),
            "arrayFilter(x -> x != '', [if(event = 'signup', 'a', ''), \
if(event = '$pageview', 'b', '')])"
        );
    }

    #[test]
    fn hostile_values_appear_only_escaped() {
        let g = goal(
            "g",
            "$click",
            vec![
                ("path", MatchOp::Eq, "/a' OR 1=1 --"),
                ("properties.x", MatchOp::Contains, r"100%_\"),
            ],
        );
        let sql = goal_hits_expression(&[g]);
        assert!(sql.contains(r"'/a\' OR 1=1 --'"), "{sql}");
        assert!(sql.contains(r"'100%_\\'"), "{sql}");
    }

    #[test]
    fn unchecked_identifiers_never_reach_the_sql() {
        let bad = [
            goal("Bad Slug", "$pageview", vec![]),
            goal("g", "evil'; --", vec![]),
            goal("g", "$pageview", vec![("properties.a`b", MatchOp::Eq, "v")]),
            goal("g", "$pageview", vec![("referrer", MatchOp::Eq, "v")]),
        ];
        for g in bad {
            assert_eq!(goal_hits_expression(&[g]), "CAST([] AS Array(String))");
        }
    }
}
