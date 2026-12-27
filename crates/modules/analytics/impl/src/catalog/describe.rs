//! The one-sentence description and the YAML rendering of a metric (plan DT4 A3). The sentence
//! says what the metric computes in plain words; filters are left to the YAML.

use wrapt_analytics_api::{
    EventRef, EventSelector, Grain, Measure, MeasureKind, MetricSpec, MetricType, MetricUnit,
    Outcome, RevenueFact, SpecDuration,
};

const fn plural(unit: MetricUnit) -> &'static str {
    match unit {
        MetricUnit::Visitor => "visitors",
        MetricUnit::User => "users",
        MetricUnit::Account => "accounts",
        MetricUnit::Company => "companies",
        MetricUnit::Session => "sessions",
    }
}

const fn singular(unit: MetricUnit) -> &'static str {
    match unit {
        MetricUnit::Visitor => "visitor",
        MetricUnit::User => "user",
        MetricUnit::Account => "account",
        MetricUnit::Company => "company",
        MetricUnit::Session => "session",
    }
}

const fn adverb(grain: Grain) -> &'static str {
    match grain {
        Grain::Day => "daily",
        Grain::Week => "weekly",
        Grain::Month => "monthly",
    }
}

/// `a`, `a or b`, `a, b or c`.
fn or_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [init @ .., last] => format!("{} or {last}", init.join(", ")),
    }
}

fn events(selector: &EventSelector) -> String {
    or_list(&selector.names())
}

/// `7d` as `7 days`, `2w` as `2 weeks`, `90m` as `90 minutes`.
fn long(duration: SpecDuration) -> String {
    let text = duration.to_string();
    let (count, letter) = text.split_at(text.len() - 1);
    let unit = match letter {
        "m" => "minute",
        "h" => "hour",
        "d" => "day",
        _ => "week",
    };
    let plural = if count == "1" { "" } else { "s" };
    format!("{count} {unit}{plural}")
}

fn outcome(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Event(EventRef { event, .. }) => events(event),
        Outcome::RevenueFact { revenue_fact } => match revenue_fact.as_str() {
            "first_paid_at" => "a first payment".to_owned(),
            other => format!("a {other}"),
        },
    }
}

fn measure(measure: &Measure, unit: MetricUnit) -> String {
    let event = events(&measure.event);
    match measure.kind {
        MeasureKind::Count => format!("count of {event}"),
        MeasureKind::Unique => format!("{} with {event}", plural(unit)),
        MeasureKind::Sum | MeasureKind::Mean => format!(
            "{} of {} on {event}",
            measure.kind.as_str(),
            measure.property.as_deref().unwrap_or("a property")
        ),
    }
}

fn filter_text(filter: &wrapt_analytics_api::Filter) -> String {
    use wrapt_analytics_api::FilterOp;
    let value = match &filter.value {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
            .collect::<Vec<_>>()
            .join(", "),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    let op = match filter.op {
        FilterOp::Eq => "is",
        FilterOp::Neq => "is not",
        FilterOp::In => "is one of",
        FilterOp::NotIn => "is none of",
        FilterOp::Gt => "is above",
        FilterOp::Gte => "is at least",
        FilterOp::Lt => "is below",
        FilterOp::Lte => "is at most",
        FilterOp::Contains => "contains",
        FilterOp::NotContains => "does not contain",
        FilterOp::StartsWith => "starts with",
        FilterOp::IsSet => "is set",
        FilterOp::IsNotSet => "is not set",
    };
    format!("{} {op} {value}", filter.field).trim().to_owned()
}

fn fact_filters(fact: &RevenueFact) -> String {
    if fact.filters.is_empty() {
        String::new()
    } else {
        let filters: Vec<String> = fact.filters.iter().map(filter_text).collect();
        format!(" where {}", filters.join(" and "))
    }
}

fn fact_base(fact: &RevenueFact, kind: MetricType) -> String {
    match kind {
        MetricType::Count => format!("Count of revenue facts in the {} view", fact.view.as_str()),
        MetricType::Unique => format!(
            "Accounts with a revenue fact in the {} view",
            fact.view.as_str()
        ),
        MetricType::Mean => format!(
            "Mean of {} over revenue facts ({} view)",
            fact.column,
            fact.view.as_str()
        ),
        _ => format!(
            "Sum of {} over revenue facts ({} view)",
            fact.column,
            fact.view.as_str()
        ),
    }
}

/// The offset and the end of a retention window, as text.
fn span(window: &wrapt_analytics_api::Window) -> String {
    let offset = window.offset;
    let Some(offset) = offset else {
        return format!("within {}", long(window.length));
    };
    let end = offset.as_minutes() + window.length.as_minutes();
    let end = format!("{end}m").parse::<SpecDuration>().map_or_else(
        |_| format!("{} + {}", long(offset), long(window.length)),
        |d| long(d.canonical()),
    );
    format!("between {} and {end}", long(offset))
}

/// What the metric computes, in one sentence, for example "Share of accounts with
/// `import_started` within 7 days after `workspace_created`, weekly".
#[must_use]
pub(crate) fn sentence(spec: &MetricSpec) -> String {
    let unit = spec.unit;
    let grain = adverb(spec.grain);
    let body = match spec.metric_type {
        MetricType::Count | MetricType::Unique | MetricType::Sum | MetricType::Mean => {
            if let Some(f) = &spec.fact {
                format!(
                    "{} by {}{}",
                    fact_base(f, spec.metric_type),
                    singular(unit),
                    fact_filters(f)
                )
            } else {
                let event = spec.event.as_ref().map(events).unwrap_or_default();
                match spec.metric_type {
                    MetricType::Count => format!("Count of {event}"),
                    MetricType::Unique => format!("Unique {} with {event}", plural(unit)),
                    kind => format!(
                        "{} of {} on {event} by {}",
                        if kind == MetricType::Sum {
                            "Sum"
                        } else {
                            "Mean"
                        },
                        spec.property.as_deref().unwrap_or("a property"),
                        singular(unit)
                    ),
                }
            }
        }
        MetricType::Ratio => match (&spec.numerator, &spec.denominator) {
            (Some(n), Some(d)) => format!("Ratio of {} to {}", measure(n, unit), measure(d, unit)),
            _ => "Ratio".to_owned(),
        },
        MetricType::Conversion | MetricType::Retention => {
            let anchor = spec
                .population
                .as_ref()
                .map(|p| events(&p.anchor.event))
                .unwrap_or_default();
            let result = spec.outcome.as_ref().map(outcome).unwrap_or_default();
            let (span, after) = match &spec.window {
                Some(window) => (span(window), " after"),
                None => (String::new(), ""),
            };
            format!(
                "Share of {} with {result} {span}{after} {anchor}",
                plural(unit)
            )
        }
        MetricType::Quantile => "Quantile".to_owned(),
        MetricType::TimeToEvent => "Time to event".to_owned(),
    };
    format!("{body}, {grain}")
}

/// The definition as YAML.
#[must_use]
pub(crate) fn yaml(spec: &MetricSpec) -> String {
    spec.to_yaml().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(yaml: &str) -> MetricSpec {
        MetricSpec::from_yaml(yaml).unwrap()
    }

    #[test]
    fn the_adr_examples_have_pinned_sentences() {
        let examples = [
            (
                "conversion",
                include_str!("../../tests/yaml/conversion.yaml"),
            ),
            ("ratio", include_str!("../../tests/yaml/ratio.yaml")),
            ("unique", include_str!("../../tests/yaml/unique.yaml")),
            (
                "revenue_conversion",
                include_str!("../../tests/yaml/revenue_conversion.yaml"),
            ),
            ("new_mrr", include_str!("../../tests/yaml/new_mrr.yaml")),
            ("retention", include_str!("../../tests/yaml/retention.yaml")),
        ];
        let sentences: Vec<(&str, String)> = examples
            .iter()
            .map(|(name, text)| (*name, sentence(&parse(text))))
            .collect();
        insta::assert_json_snapshot!(sentences);
    }

    #[test]
    fn the_headline_sentence_reads_naturally() {
        let spec = parse(include_str!("../../tests/yaml/conversion.yaml"));
        assert_eq!(
            sentence(&spec),
            "Share of accounts with import_started within 7 days after workspace_created, weekly"
        );
    }

    #[test]
    fn yaml_round_trips() {
        let spec = parse(include_str!("../../tests/yaml/ratio.yaml"));
        assert_eq!(MetricSpec::from_yaml(&yaml(&spec)).unwrap(), spec);
    }
}
