//! Validation of a [`MetricSpec`] (plan DT4 D3, D9, task A3). Every failure carries a JSON
//! pointer into the spec as submitted, so a form or an agent can mark the field.

use wrapt_analytics_api::{
    AnalyticsError, EventRef, EventSelector, Filter, Measure, MeasureKind, MetricSource,
    MetricSpec, MetricType, MetricUnit, Outcome, Window, WindowFrom,
};
use wrapt_core::FieldError;

use crate::compile::filters::{OperandTarget, check_operand};
use crate::fields::{
    FieldKind, FieldResolver, REVENUE_OUTCOME_COLUMNS, RevenueView, revenue_view, valid_event_name,
    valid_property_path,
};

/// At most this many event names in a selector.
const MAX_EVENTS: usize = 100;
/// At most this many filters on one level.
const MAX_FILTERS: usize = 50;
/// At most this many tags.
pub(crate) const MAX_TAGS: usize = 20;

struct Errors(Vec<FieldError>);

impl Errors {
    fn add(&mut self, pointer: impl Into<String>, code: &str, message: impl Into<String>) {
        self.0
            .push(FieldError::new(pointer.into(), code, message.into()));
    }
}

/// Checks a slug: `^[a-z][a-z0-9_]{1,63}$`.
#[must_use]
pub(crate) fn valid_slug(slug: &str) -> bool {
    let mut chars = slug.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && (2..=64).contains(&slug.len())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Checks the display fields shared by specs and patches.
pub(crate) fn check_display(
    errors: &mut Vec<FieldError>,
    name: Option<&str>,
    description: Option<&str>,
    tags: Option<&[String]>,
    segments: Option<&[String]>,
) {
    let mut e = Errors(Vec::new());
    if let Some(name) = name
        && (name.trim().is_empty() || name.chars().count() > 200)
    {
        e.add("/name", "invalid_name", "a name is 1 to 200 characters");
    }
    if let Some(description) = description
        && description.chars().count() > 4000
    {
        e.add(
            "/description",
            "too_long",
            "a description is at most 4000 characters",
        );
    }
    if let Some(tags) = tags {
        if tags.len() > MAX_TAGS {
            e.add("/tags", "too_many", "a metric has at most 20 tags");
        }
        for (i, tag) in tags.iter().enumerate() {
            if tag.trim().is_empty() || tag.chars().count() > 64 {
                e.add(
                    format!("/tags/{i}"),
                    "invalid_tag",
                    "a tag is 1 to 64 characters",
                );
            }
        }
    }
    if let Some(segments) = segments {
        if segments.len() > 20 {
            e.add(
                "/precompute_segments",
                "too_many",
                "at most 20 precompute segments",
            );
        }
        for (i, field) in segments.iter().enumerate() {
            if let Err(issue) = FieldResolver::resolve(field) {
                e.add(
                    format!("/precompute_segments/{i}"),
                    issue.code,
                    issue.message,
                );
            }
        }
    }
    errors.extend(e.0);
}

/// Validates a definition.
///
/// # Errors
/// `UnsupportedMetricType` for `quantile` and `time_to_event`; otherwise `Invalid` with every
/// problem found.
pub(crate) fn validate(spec: &MetricSpec) -> Result<(), AnalyticsError> {
    if !spec.metric_type.is_supported() {
        return Err(AnalyticsError::UnsupportedMetricType(
            spec.metric_type.as_str().to_owned(),
        ));
    }
    let mut e = Errors(Vec::new());
    if !valid_slug(&spec.slug) {
        e.add(
            "/slug",
            "invalid_slug",
            "a slug is lower-case letters, digits and `_`, starting with a letter (2 to 64 characters)",
        );
    }
    if spec.namespace.trim().is_empty()
        || spec.namespace.chars().count() > 100
        || spec.namespace.chars().any(char::is_control)
    {
        e.add(
            "/namespace",
            "invalid_namespace",
            "a namespace is 1 to 100 characters",
        );
    }
    check_display(
        &mut e.0,
        Some(&spec.name),
        Some(&spec.description),
        Some(&spec.tags),
        None,
    );
    shape(&mut e, spec);
    filters(&mut e, &spec.filters, "/filters", &Ctx { view: None });
    window_rules(&mut e, spec);
    if e.0.is_empty() {
        Ok(())
    } else {
        Err(AnalyticsError::Invalid(e.0))
    }
}

/// What filters are checked against.
struct Ctx {
    view: Option<&'static RevenueView>,
}

fn not_applicable(e: &mut Errors, pointer: &str, kind: MetricType) {
    e.add(
        pointer,
        "not_applicable",
        format!("`{}` metrics do not take this field", kind.as_str()),
    );
}

/// Revenue filters, as an evaluation applies them (`compile/revenue.rs`, `compile/filters.rs`):
/// `count`, `sum` and `mean` filter through `fact.filters` only, and a `conversion` filters
/// accounts (`account.*` fields). Rejected here with the code the evaluation answers with.
fn revenue_filters(e: &mut Errors, spec: &MetricSpec) {
    if spec.metric_type == MetricType::Conversion {
        for (i, filter) in spec.filters.iter().enumerate() {
            let account = FieldResolver::resolve(&filter.field)
                .is_ok_and(|field| field.kind == FieldKind::Account);
            // An unknown field is reported by the ordinary filter check.
            if !account && FieldResolver::resolve(&filter.field).is_ok() {
                e.add(
                    format!("/filters/{i}/field"),
                    "not_applicable",
                    "revenue conversions filter accounts only (`account.*` fields) in an evaluation",
                );
            }
        }
    } else if matches!(
        spec.metric_type,
        MetricType::Count | MetricType::Sum | MetricType::Mean
    ) && !spec.filters.is_empty()
    {
        e.add(
            "/filters",
            "not_applicable",
            "revenue metrics filter their facts through `fact.filters`",
        );
    }
}

fn shape(e: &mut Errors, spec: &MetricSpec) {
    let kind = spec.metric_type;
    let revenue = spec.source == MetricSource::Revenue;
    if revenue && spec.unit != MetricUnit::Account {
        e.add(
            "/unit",
            "invalid_unit",
            "revenue metrics count accounts (`unit: account`)",
        );
    }
    if revenue {
        revenue_filters(e, spec);
    }
    // Fields that never belong to a type.
    let event_based = matches!(
        kind,
        MetricType::Count | MetricType::Unique | MetricType::Sum | MetricType::Mean
    );
    if !event_based && spec.event.is_some() {
        not_applicable(e, "/event", kind);
    }
    if !event_based && spec.property.is_some() {
        not_applicable(e, "/property", kind);
    }
    if !event_based && spec.fact.is_some() {
        not_applicable(e, "/fact", kind);
    }
    if kind != MetricType::Ratio {
        if spec.numerator.is_some() {
            not_applicable(e, "/numerator", kind);
        }
        if spec.denominator.is_some() {
            not_applicable(e, "/denominator", kind);
        }
    }
    let cohort = matches!(kind, MetricType::Conversion | MetricType::Retention);
    if !cohort {
        for (pointer, present) in [
            ("/population", spec.population.is_some()),
            ("/outcome", spec.outcome.is_some()),
            ("/window", spec.window.is_some()),
        ] {
            if present {
                not_applicable(e, pointer, kind);
            }
        }
    }
    if !revenue && spec.fact.is_some() {
        e.add(
            "/fact",
            "revenue_only",
            "`fact` is only for `source: revenue` metrics",
        );
    }
    match kind {
        MetricType::Count | MetricType::Unique | MetricType::Sum | MetricType::Mean => {
            event_based_shape(e, spec, revenue);
        }
        MetricType::Ratio => ratio_shape(e, spec, revenue),
        MetricType::Conversion | MetricType::Retention => cohort_shape(e, spec, revenue),
        MetricType::Quantile | MetricType::TimeToEvent => {}
    }
}

fn event_based_shape(e: &mut Errors, spec: &MetricSpec, revenue: bool) {
    let kind = spec.metric_type;
    let needs_property = matches!(kind, MetricType::Sum | MetricType::Mean);
    if revenue {
        // Revenue metrics read facts, not events.
        match &spec.fact {
            None => e.add(
                "/fact",
                "required",
                format!("`{}` revenue metrics need a `fact`", kind.as_str()),
            ),
            Some(fact) => fact_shape(e, spec, fact),
        }
        if spec.event.is_some() {
            e.add(
                "/event",
                "not_applicable",
                "revenue metrics read a `fact`, not events",
            );
        }
        if spec.property.is_some() {
            e.add(
                "/property",
                "not_applicable",
                "revenue metrics name a `fact.column`, not a property",
            );
        }
        return;
    }
    match &spec.event {
        None => e.add(
            "/event",
            "required",
            format!("`{}` metrics need an `event`", kind.as_str()),
        ),
        Some(selector) => selector_check(e, selector, "/event"),
    }
    match (&spec.property, needs_property) {
        (None, true) => e.add(
            "/property",
            "required",
            format!("`{}` metrics need a numeric `property`", kind.as_str()),
        ),
        (Some(property), true) => property_check(e, property, "/property"),
        (Some(_), false) => not_applicable(e, "/property", kind),
        (None, false) => {}
    }
}

fn fact_shape(e: &mut Errors, spec: &MetricSpec, fact: &wrapt_analytics_api::RevenueFact) {
    let Some(view) = revenue_view(fact.view.as_str()) else {
        // The view is an enum, so a spec cannot name another one; kept for a view added to the
        // enum before its allow-list entry.
        e.add("/fact/view", "unknown_view", "unknown revenue view");
        return;
    };
    if !view.time_columns.contains(&fact.time.as_str()) {
        e.add(
            "/fact/time",
            "invalid_time_column",
            format!(
                "the `{}` view's time column is one of: {}",
                view.name,
                view.time_columns.join(", ")
            ),
        );
    }
    let needs_column = matches!(spec.metric_type, MetricType::Sum | MetricType::Mean);
    if (needs_column || !fact.column.is_empty())
        && !view.numeric_columns.contains(&fact.column.as_str())
    {
        e.add(
            "/fact/column",
            "invalid_column",
            format!(
                "the `{}` view's numeric columns are: {}",
                view.name,
                view.numeric_columns.join(", ")
            ),
        );
    }
    filters(e, &fact.filters, "/fact/filters", &Ctx { view: Some(view) });
}

fn ratio_shape(e: &mut Errors, spec: &MetricSpec, revenue: bool) {
    if revenue {
        e.add(
            "/type",
            "unsupported_shape",
            "ratio metrics over revenue facts are not supported yet",
        );
        return;
    }
    for (pointer, measure) in [
        ("/numerator", &spec.numerator),
        ("/denominator", &spec.denominator),
    ] {
        match measure {
            None => e.add(
                pointer,
                "required",
                "ratio metrics need a numerator and a denominator",
            ),
            Some(measure) => measure_check(e, measure, pointer),
        }
    }
}

fn measure_check(e: &mut Errors, measure: &Measure, pointer: &str) {
    if measure.kind == MeasureKind::Mean {
        e.add(
            format!("{pointer}/type"),
            "invalid_measure",
            "a ratio measure is `count`, `unique` or `sum`",
        );
    }
    selector_check(e, &measure.event, &format!("{pointer}/event"));
    match (&measure.property, measure.kind) {
        (None, MeasureKind::Sum) => e.add(
            format!("{pointer}/property"),
            "required",
            "a `sum` measure needs a numeric `property`",
        ),
        (Some(property), MeasureKind::Sum) => {
            property_check(e, property, &format!("{pointer}/property"));
        }
        (Some(_), _) => e.add(
            format!("{pointer}/property"),
            "not_applicable",
            "only a `sum` measure takes a property",
        ),
        (None, _) => {}
    }
    filters(
        e,
        &measure.filters,
        &format!("{pointer}/filters"),
        &Ctx { view: None },
    );
}

fn cohort_shape(e: &mut Errors, spec: &MetricSpec, revenue: bool) {
    let kind = spec.metric_type;
    let ctx = Ctx { view: None };
    match &spec.population {
        None => e.add(
            "/population",
            "required",
            "conversion and retention metrics need `population.anchor`",
        ),
        Some(population) => event_ref(e, &population.anchor, "/population/anchor", &ctx),
    }
    match &spec.outcome {
        None => e.add(
            "/outcome",
            "required",
            "conversion and retention metrics need an `outcome`",
        ),
        Some(Outcome::Event(event)) => event_ref(e, event, "/outcome", &ctx),
        Some(Outcome::RevenueFact { revenue_fact }) => {
            if !revenue {
                e.add(
                    "/outcome/revenue_fact",
                    "revenue_only",
                    "`revenue_fact` outcomes are only for `source: revenue` metrics",
                );
            } else if !REVENUE_OUTCOME_COLUMNS.contains(&revenue_fact.as_str()) {
                e.add(
                    "/outcome/revenue_fact",
                    "invalid_column",
                    format!(
                        "the revenue outcome column is one of: {}",
                        REVENUE_OUTCOME_COLUMNS.join(", ")
                    ),
                );
            }
        }
    }
    match &spec.window {
        None => e.add(
            "/window",
            "required",
            "conversion and retention metrics need a `window`",
        ),
        Some(window) => {
            if window.from != WindowFrom::Anchor {
                e.add(
                    "/window/from",
                    "invalid_window",
                    "the window of a conversion or retention metric is `from: anchor`",
                );
            }
            match (kind, window.offset) {
                (MetricType::Retention, None) => e.add(
                    "/window/offset",
                    "required",
                    "a retention window needs an `offset`",
                ),
                (MetricType::Conversion, Some(_)) => e.add(
                    "/window/offset",
                    "not_applicable",
                    "only retention windows take an `offset`",
                ),
                _ => {}
            }
        }
    }
}

fn window_rules(e: &mut Errors, spec: &MetricSpec) {
    if let Some(experiment) = &spec.experiment {
        let Window { from, .. } = experiment.window;
        if from != WindowFrom::Exposure {
            e.add(
                "/experiment/window/from",
                "invalid_window",
                "an experiment window is `from: exposure`",
            );
        }
    }
}

fn event_ref(e: &mut Errors, event: &EventRef, pointer: &str, ctx: &Ctx) {
    selector_check(e, &event.event, &format!("{pointer}/event"));
    filters(e, &event.filters, &format!("{pointer}/filters"), ctx);
}

fn selector_check(e: &mut Errors, selector: &EventSelector, pointer: &str) {
    let names = selector.names();
    let item = |i: usize| match selector {
        EventSelector::Name(_) => pointer.to_owned(),
        EventSelector::List(_) => format!("{pointer}/{i}"),
        EventSelector::AnyOf { .. } => format!("{pointer}/any_of/{i}"),
    };
    if names.is_empty() {
        e.add(pointer, "required", "name at least one event");
    }
    if names.len() > MAX_EVENTS {
        e.add(pointer, "too_many", "a selector names at most 100 events");
    }
    for (i, name) in names.iter().enumerate() {
        if !valid_event_name(name) {
            e.add(
                item(i),
                "invalid_event",
                "an event name matches ^[a-z_$][a-z0-9_.]{0,63}$",
            );
        }
    }
}

fn property_check(e: &mut Errors, property: &str, pointer: &str) {
    match property.strip_prefix("properties.") {
        Some(path) if valid_property_path(path) => {}
        _ => e.add(
            pointer,
            "invalid_property",
            "a numeric property is `properties.<path>` with dot-separated lower-case segments",
        ),
    }
}

fn filters(e: &mut Errors, filters: &[Filter], pointer: &str, ctx: &Ctx) {
    if filters.len() > MAX_FILTERS {
        e.add(pointer, "too_many", "at most 50 filters");
    }
    for (i, filter) in filters.iter().enumerate() {
        filter_check(e, filter, &format!("{pointer}/{i}"), ctx);
    }
}

fn filter_check(e: &mut Errors, filter: &Filter, pointer: &str, ctx: &Ctx) {
    let target = match ctx.view {
        Some(view) => {
            if let Some((_, ty)) = view
                .filter_columns
                .iter()
                .find(|(name, _)| *name == filter.field)
            {
                Some(OperandTarget::Typed(*ty))
            } else {
                e.add(
                    format!("{pointer}/field"),
                    "unknown_field",
                    format!(
                        "the `{}` view's filterable columns are: {}",
                        view.name,
                        view.filter_columns
                            .iter()
                            .map(|(n, _)| *n)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                );
                None
            }
        }
        None => match FieldResolver::resolve(&filter.field) {
            Ok(field) => Some(OperandTarget::of(&field)),
            Err(issue) => {
                e.add(format!("{pointer}/field"), issue.code, issue.message);
                None
            }
        },
    };
    if let Some(target) = target
        && let Err(problem) = check_operand(target, filter.op, filter.value.as_ref(), pointer)
    {
        e.0.push(problem);
    }
}

#[cfg(test)]
#[allow(clippy::needless_pass_by_value)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn spec(value: Value) -> MetricSpec {
        let mut base = json!({
            "slug": "weekly_active", "name": "Weekly active", "source": "product",
            "namespace": "demo", "unit": "account",
        });
        base.as_object_mut()
            .unwrap()
            .extend(value.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    fn pointers(spec: &MetricSpec) -> Vec<(String, String)> {
        match validate(spec) {
            Ok(()) => Vec::new(),
            Err(AnalyticsError::Invalid(errors)) => {
                errors.into_iter().map(|e| (e.pointer, e.code)).collect()
            }
            Err(other) => panic!("{other}"),
        }
    }

    fn fails_at(spec: &MetricSpec, pointer: &str, code: &str) {
        let found = pointers(spec);
        assert!(
            found.iter().any(|(p, c)| p == pointer && c == code),
            "expected {pointer} {code} in {found:?}"
        );
    }

    fn passes(spec: &MetricSpec) {
        assert_eq!(pointers(spec), Vec::<(String, String)>::new());
    }

    #[test]
    fn the_adr_examples_validate() {
        for yaml in [
            include_str!("../../tests/yaml/conversion.yaml"),
            include_str!("../../tests/yaml/ratio.yaml"),
            include_str!("../../tests/yaml/unique.yaml"),
            include_str!("../../tests/yaml/revenue_conversion.yaml"),
            include_str!("../../tests/yaml/new_mrr.yaml"),
            include_str!("../../tests/yaml/retention.yaml"),
        ] {
            passes(&MetricSpec::from_yaml(yaml).unwrap());
        }
    }

    #[test]
    fn count_and_unique_need_an_event() {
        passes(&spec(json!({"type": "count", "event": "signup"})));
        passes(&spec(
            json!({"type": "unique", "event": {"any_of": ["a", "b"]}}),
        ));
        fails_at(&spec(json!({"type": "count"})), "/event", "required");
        fails_at(&spec(json!({"type": "unique"})), "/event", "required");
        fails_at(
            &spec(json!({"type": "count", "event": "signup", "property": "properties.n"})),
            "/property",
            "not_applicable",
        );
    }

    #[test]
    fn sum_and_mean_need_a_numeric_property_path() {
        passes(&spec(
            json!({"type": "sum", "event": "paid", "property": "properties.cart.total"}),
        ));
        passes(&spec(
            json!({"type": "mean", "event": "paid", "property": "properties.total"}),
        ));
        fails_at(
            &spec(json!({"type": "sum", "event": "paid"})),
            "/property",
            "required",
        );
        for bad in ["total", "properties.", "properties.Total", "account.name"] {
            fails_at(
                &spec(json!({"type": "mean", "event": "paid", "property": bad})),
                "/property",
                "invalid_property",
            );
        }
    }

    #[test]
    fn ratio_needs_two_flat_measures() {
        let ok = json!({
            "type": "ratio",
            "numerator": {"type": "count", "event": "passed"},
            "denominator": {"type": "unique", "event": ["passed", "failed"]},
        });
        passes(&spec(ok));
        fails_at(&spec(json!({"type": "ratio"})), "/numerator", "required");
        fails_at(
            &spec(json!({"type": "ratio",
                "numerator": {"type": "count", "event": "a"}})),
            "/denominator",
            "required",
        );
        fails_at(
            &spec(json!({"type": "ratio",
                "numerator": {"type": "mean", "event": "a", "property": "properties.x"},
                "denominator": {"type": "count", "event": "a"}})),
            "/numerator/type",
            "invalid_measure",
        );
        fails_at(
            &spec(json!({"type": "ratio",
                "numerator": {"type": "sum", "event": "a"},
                "denominator": {"type": "count", "event": "A b"}})),
            "/numerator/property",
            "required",
        );
        fails_at(
            &spec(json!({"type": "ratio",
                "numerator": {"type": "count", "event": "a"},
                "denominator": {"type": "count", "event": "A b"}})),
            "/denominator/event",
            "invalid_event",
        );
        // Nesting is not representable: a measure refuses a measure inside it.
        let nested = json!({
            "slug": "x1", "name": "x", "source": "product", "namespace": "t", "unit": "account",
            "type": "ratio",
            "numerator": {"type": "count", "event": "a", "numerator": {"type": "count", "event": "b"}},
            "denominator": {"type": "count", "event": "a"},
        });
        assert!(serde_json::from_value::<MetricSpec>(nested).is_err());
    }

    fn conversion(extra: Value) -> MetricSpec {
        let mut base = json!({
            "type": "conversion",
            "population": {"anchor": {"event": "workspace_created"}},
            "outcome": {"event": "import_started"},
            "window": {"from": "anchor", "length": "7d"},
        });
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        spec(base)
    }

    #[test]
    fn conversion_needs_anchor_outcome_and_an_anchored_window() {
        passes(&conversion(json!({})));
        fails_at(
            &spec(json!({"type": "conversion"})),
            "/population",
            "required",
        );
        fails_at(&spec(json!({"type": "conversion"})), "/outcome", "required");
        fails_at(&spec(json!({"type": "conversion"})), "/window", "required");
        fails_at(
            &conversion(json!({"window": {"from": "calendar", "length": "7d"}})),
            "/window/from",
            "invalid_window",
        );
        fails_at(
            &conversion(json!({"window": {"from": "anchor", "offset": "1d", "length": "7d"}})),
            "/window/offset",
            "not_applicable",
        );
        fails_at(
            &conversion(json!({"population": {"anchor": {"event": "Bad Name"}}})),
            "/population/anchor/event",
            "invalid_event",
        );
        fails_at(
            &conversion(json!({"outcome": {"revenue_fact": "first_paid_at"}})),
            "/outcome/revenue_fact",
            "revenue_only",
        );
    }

    #[test]
    fn retention_needs_a_window_offset() {
        let ok = json!({"type": "retention",
            "population": {"anchor": {"event": "signup"}},
            "outcome": {"event": "visit"},
            "window": {"from": "anchor", "offset": "7d", "length": "7d"}});
        passes(&spec(ok));
        fails_at(
            &spec(json!({"type": "retention",
                "population": {"anchor": {"event": "signup"}},
                "outcome": {"event": "visit"},
                "window": {"from": "anchor", "length": "7d"}})),
            "/window/offset",
            "required",
        );
    }

    #[test]
    fn experiment_windows_start_at_exposure() {
        passes(&conversion(json!({
            "experiment": {"window": {"from": "exposure", "length": "7d"}, "require_full_window": true}
        })));
        fails_at(
            &conversion(json!({"experiment": {"window": {"from": "anchor", "length": "7d"}}})),
            "/experiment/window/from",
            "invalid_window",
        );
    }

    fn revenue(extra: Value) -> MetricSpec {
        let mut base = json!({"source": "revenue", "unit": "account", "type": "sum"});
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        spec(base)
    }

    #[test]
    fn revenue_facts_use_the_allow_list() {
        passes(&revenue(json!({"fact": {
            "view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
            "filters": [{"field": "kind", "op": "eq", "value": "new"}]}})));
        passes(&revenue(json!({"type": "sum", "fact": {
            "view": "summary", "column": "initial_mrr_cents", "time": "first_paid_at",
            "filters": [{"field": "initial_interval", "op": "eq", "value": "month"}]}})));
        passes(&revenue(json!({"type": "count", "fact": {
            "view": "facts", "column": "", "time": "event_ts"}})));
        fails_at(&revenue(json!({})), "/fact", "required");
        fails_at(
            &revenue(
                json!({"fact": {"view": "facts", "column": "secret_cents", "time": "event_ts"}}),
            ),
            "/fact/column",
            "invalid_column",
        );
        fails_at(
            &revenue(
                json!({"fact": {"view": "facts", "column": "mrr_delta_cents", "time": "first_paid_at"}}),
            ),
            "/fact/time",
            "invalid_time_column",
        );
        fails_at(
            &revenue(
                json!({"fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
                "filters": [{"field": "customer_email", "op": "eq", "value": "x"}]}}),
            ),
            "/fact/filters/0/field",
            "unknown_field",
        );
        fails_at(
            &revenue(
                json!({"fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
                "filters": [{"field": "inferred", "op": "eq", "value": "yes"}]}}),
            ),
            "/fact/filters/0/value",
            "invalid_value",
        );
        fails_at(
            &revenue(
                json!({"unit": "user", "fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts"}}),
            ),
            "/unit",
            "invalid_unit",
        );
        fails_at(
            &spec(
                json!({"type": "sum", "event": "e", "property": "properties.x",
                "fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts"}}),
            ),
            "/fact",
            "revenue_only",
        );
        passes(&revenue(json!({
            "type": "conversion",
            "population": {"anchor": {"event": "workspace_created"}},
            "outcome": {"revenue_fact": "first_paid_at"},
            "window": {"from": "anchor", "length": "45d"}})));
        fails_at(
            &revenue(json!({
                "type": "conversion",
                "population": {"anchor": {"event": "workspace_created"}},
                "outcome": {"revenue_fact": "event_ts"},
                "window": {"from": "anchor", "length": "45d"}})),
            "/outcome/revenue_fact",
            "invalid_column",
        );
    }

    #[test]
    fn revenue_filters_follow_what_an_evaluation_accepts() {
        // DT7c J2: the create-time rules mirror the evaluator's `not_applicable` answers.
        let fact = json!({"view": "facts", "column": "mrr_delta_cents", "time": "event_ts"});
        for kind in ["count", "sum", "mean"] {
            fails_at(
                &revenue(json!({"type": kind, "fact": fact.clone(),
                    "filters": [{"field": "is_internal", "op": "eq", "value": false}]})),
                "/filters",
                "not_applicable",
            );
        }
        let conversion = |filters: Value| {
            revenue(json!({
                "type": "conversion",
                "population": {"anchor": {"event": "workspace_created"}},
                "outcome": {"revenue_fact": "first_paid_at"},
                "window": {"from": "anchor", "length": "45d"},
                "filters": filters}))
        };
        passes(&conversion(json!([
            {"field": "account.properties.plan", "op": "neq", "value": "internal"}
        ])));
        fails_at(
            &conversion(json!([
                {"field": "account.properties.plan", "op": "neq", "value": "internal"},
                {"field": "is_internal", "op": "eq", "value": false}
            ])),
            "/filters/1/field",
            "not_applicable",
        );
        // Fact filters stay allowed on count, sum and mean.
        passes(&revenue(
            json!({"fact": {"view": "facts", "column": "mrr_delta_cents",
            "time": "event_ts", "filters": [{"field": "kind", "op": "eq", "value": "new"}]}}),
        ));
    }

    #[test]
    fn quantile_and_time_to_event_are_unsupported() {
        for kind in ["quantile", "time_to_event"] {
            let result = validate(&spec(json!({"type": kind, "event": "x"})));
            assert_eq!(
                result,
                Err(AnalyticsError::UnsupportedMetricType(kind.to_owned()))
            );
        }
    }

    #[test]
    fn filters_check_fields_operators_and_values() {
        let with =
            |filter: Value| spec(json!({"type": "count", "event": "e", "filters": [filter]}));
        passes(&with(
            json!({"field": "country", "op": "eq", "value": "DE"}),
        ));
        passes(&with(
            json!({"field": "properties.plan", "op": "in", "value": ["a", "b"]}),
        ));
        passes(&with(
            json!({"field": "properties.tier", "op": "in", "value": [1, 2]}),
        ));
        // Mixed lists and lists on boolean columns cannot compile.
        fails_at(
            &with(json!({"field": "properties.plan", "op": "in", "value": ["a", 1]})),
            "/filters/0/value/1",
            "invalid_value",
        );
        fails_at(
            &with(json!({"field": "is_internal", "op": "in", "value": [true]})),
            "/filters/0/value",
            "invalid_value",
        );
        passes(&with(
            json!({"field": "screen_width", "op": "gte", "value": 600}),
        ));
        passes(&with(
            json!({"field": "account.created_at", "op": "lt", "value": "2026-01-01"}),
        ));
        passes(&with(
            json!({"field": "account.properties.plan", "op": "neq", "value": "internal"}),
        ));
        passes(&with(
            json!({"field": "company.industry", "op": "contains", "value": "soft"}),
        ));
        passes(&with(
            json!({"field": "person.email_domain", "op": "is_set"}),
        ));
        passes(&with(
            json!({"field": "is_internal", "op": "eq", "value": false}),
        ));
        fails_at(
            &with(json!({"field": "password", "op": "eq", "value": "x"})),
            "/filters/0/field",
            "unknown_field",
        );
        fails_at(
            &with(json!({"field": "properties.A", "op": "eq", "value": "x"})),
            "/filters/0/field",
            "invalid_field",
        );
        fails_at(
            &with(json!({"field": "country", "op": "eq", "value": 3})),
            "/filters/0/value",
            "invalid_value",
        );
        fails_at(
            &with(json!({"field": "country", "op": "in", "value": "DE"})),
            "/filters/0/value",
            "invalid_value",
        );
        fails_at(
            &with(json!({"field": "country", "op": "in", "value": ["DE", 3]})),
            "/filters/0/value/1",
            "invalid_value",
        );
        fails_at(
            &with(json!({"field": "country", "op": "is_set", "value": true})),
            "/filters/0/value",
            "unexpected_value",
        );
        fails_at(
            &with(json!({"field": "country", "op": "gt", "value": "DE"})),
            "/filters/0/value",
            "invalid_value",
        );
        fails_at(
            &with(json!({"field": "screen_width", "op": "contains", "value": "1"})),
            "/filters/0/value",
            "invalid_value",
        );
        let many: Vec<Value> = (0..101).map(|i| json!(format!("c{i}"))).collect();
        fails_at(
            &with(json!({"field": "country", "op": "not_in", "value": many})),
            "/filters/0/value",
            "invalid_value",
        );
        let hundred: Vec<Value> = (0..100).map(|i| json!(format!("c{i}"))).collect();
        passes(&with(
            json!({"field": "country", "op": "in", "value": hundred}),
        ));
    }

    #[test]
    fn identifiers_and_display_fields_are_bounded() {
        let base = json!({"type": "count", "event": "e"});
        let with = |k: &str, v: Value| {
            let mut b = base.clone();
            b[k] = v;
            spec(b)
        };
        fails_at(&with("slug", json!("A")), "/slug", "invalid_slug");
        fails_at(&with("slug", json!("a")), "/slug", "invalid_slug");
        fails_at(&with("slug", json!("9ab")), "/slug", "invalid_slug");
        fails_at(
            &with("slug", json!("a".repeat(65))),
            "/slug",
            "invalid_slug",
        );
        passes(&with("slug", json!("a".repeat(64))));
        fails_at(&with("name", json!("")), "/name", "invalid_name");
        fails_at(
            &with("name", json!("n".repeat(201))),
            "/name",
            "invalid_name",
        );
        fails_at(
            &with("event", json!("Bad Event")),
            "/event",
            "invalid_event",
        );
        fails_at(
            &with("event", json!(["ok", "bad-name"])),
            "/event/1",
            "invalid_event",
        );
        fails_at(
            &with("event", json!({"any_of": ["ok", "bad name"]})),
            "/event/any_of/1",
            "invalid_event",
        );
        let tags: Vec<String> = (0..21).map(|i| format!("t{i}")).collect();
        fails_at(&with("tags", json!(tags)), "/tags", "too_many");
        passes(&with(
            "tags",
            json!((0..20).map(|i| format!("t{i}")).collect::<Vec<_>>()),
        ));
        fails_at(
            &with("description", json!("d".repeat(4001))),
            "/description",
            "too_long",
        );
    }

    // DT4a review M6: validation accepts an operand exactly when the compiler does.
    #[test]
    fn validation_accepts_a_filter_exactly_when_the_compiler_does() {
        use crate::compile::metric::{MetricInput, compile_metric};
        use crate::compile::sql::Dbs;
        use std::collections::BTreeMap;
        use wrapt_analytics_api::Grain;

        let fields = [
            "country",
            "screen_width",
            "is_internal",
            "properties.plan",
            "account.created_at",
            "account.plan",
            "company.industry",
            "company.id",
            "person.email_domain",
            "property",
        ];
        let ops = [
            "eq",
            "neq",
            "in",
            "not_in",
            "gt",
            "gte",
            "lt",
            "lte",
            "contains",
            "not_contains",
            "starts_with",
            "is_set",
            "is_not_set",
        ];
        let values: [Option<Value>; 14] = [
            None,
            Some(json!("DE")),
            Some(json!("")),
            Some(json!(3)),
            Some(json!(true)),
            Some(json!("2026-01-01")),
            Some(json!("not a date")),
            Some(json!(["a", "b"])),
            Some(json!([1, 2])),
            Some(json!(["a", 1])),
            Some(json!([true])),
            Some(json!(["2026-01-01"])),
            Some(json!([])),
            Some(json!({"a": 1})),
        ];
        let dbs = Dbs::new("analytics", "dim").unwrap();
        let mut disagreements = Vec::new();
        for field in fields {
            for op in ops {
                for value in &values {
                    let mut filter = json!({"field": field, "op": op});
                    if let Some(value) = value {
                        filter["value"] = value.clone();
                    }
                    let spec = spec(json!({"type": "count", "event": "e", "filters": [filter]}));
                    let validated = validate(&spec).is_ok();
                    let compiled = compile_metric(&MetricInput {
                        spec: &spec,
                        dbs: &dbs,
                        property_ids: vec![1],
                        property_slugs: BTreeMap::new(),
                        segments: &[],
                        filters: &[],
                        grain: Grain::Week,
                        timezone: "UTC",
                        from: "2026-09-07T00:00:00Z".parse().unwrap(),
                        to: "2026-09-14T00:00:00Z".parse().unwrap(),
                    })
                    .is_ok();
                    if validated != compiled {
                        disagreements.push(format!(
                            "{field} {op} {value:?}: validate {validated}, compile {compiled}"
                        ));
                    }
                }
            }
        }
        assert!(disagreements.is_empty(), "{}", disagreements.join("\n"));
    }
}
