//! The company list views (CC4 D5, CC5 D8): `relevant` (the default), `all`, `hidden` and
//! `customers`, as base filters over the companies registry.

use wrapt_core::query::{Condition, Filter, Op, Value};
use wrapt_crm_api::CompanyView;

/// `(key, name)` of every view; the first is the default.
const VIEWS: &[(&str, &str)] = &[
    ("relevant", "Relevant"),
    ("all", "All"),
    ("hidden", "Hidden"),
    ("customers", "Customers"),
];

fn eq(field: &str, value: Value) -> Filter {
    Filter::Condition(Condition {
        field: field.to_owned(),
        op: Op::Eq,
        value,
    })
}

/// The view list for `GET /companies/views`.
pub(crate) fn list() -> Vec<CompanyView> {
    VIEWS
        .iter()
        .enumerate()
        .map(|(i, (key, name))| CompanyView {
            key: (*key).to_owned(),
            name: (*name).to_owned(),
            default: i == 0,
        })
        .collect()
}

/// The filter of `view`, or `None` for an unknown key. Hidden companies are in neither
/// `relevant` nor `all`.
pub(crate) fn filter(view: &str) -> Option<Filter> {
    match view {
        "relevant" => Some(eq("relevant", Value::Bool(true))),
        "all" => Some(eq("status", Value::String("active".into()))),
        "hidden" => Some(eq("status", Value::String("hidden".into()))),
        "customers" => Some(eq("customer", Value::Bool(true))),
        _ => None,
    }
}

/// The keys of every view, for error messages.
pub(crate) fn keys() -> Vec<&'static str> {
    VIEWS.iter().map(|(k, _)| *k).collect()
}
