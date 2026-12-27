//! Reads the agent tools need beyond the Overview (DT5b B9): sessions by one dimension and a
//! visitor funnel over web events, both through C3 and scoped to one property.

use jiff::tz::TimeZone;
use serde_json::{Value, json};
use wrapt_analytics_api::{AdHocQuery, AdHocResult, FunnelQuery, SessionsQuery};
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_web_api::{ReportRange, WebError};

use crate::reports::{OverviewRequest, Scope, ask, between, bounds, civil, plan, wrong_kind};
use crate::service::{Service, unavailable};

/// One step of a web funnel: an event name, optionally on a path (exact or a prefix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunnelStepInput {
    /// The event name, such as `$pageview` or `signup_completed`.
    pub event: String,
    /// A page path the event must be on.
    pub path: Option<String>,
    /// Whether `path` is a prefix.
    pub starts_with: bool,
}

fn invalid(pointer: &str, message: &str) -> WebError {
    WebError::Validation(vec![wrapt_core::FieldError::new(
        pointer,
        "invalid_value",
        message,
    )])
}

impl Service {
    /// Sessions of the range by one dimension (`channel`, `page`, `country`, `referrer`,
    /// `device`, `browser`, `os`, `utm_*`, `goals`, `consent_analytics`).
    ///
    /// # Errors
    /// Disabled, not found, an invalid request, an unsupported filter or a failed query.
    pub async fn sessions_breakdown(
        &self,
        cx: &Ctx,
        property: &str,
        request: &OverviewRequest,
        dimension: &str,
        limit: Option<u32>,
    ) -> Result<(ReportRange, AdHocResult), WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let tz = TimeZone::get(&prop.timezone).map_err(unavailable)?;
        let today = cx.now().as_jiff().to_zoned(tz.clone()).date();
        let plan = plan(request, today)?;
        let b = bounds(&tz, civil(plan.range.from), civil(plan.range.to))?;
        let sc = Scope {
            prop: &prop,
            filters: &plan.filters,
        };
        let query = AdHocQuery::Sessions(SessionsQuery {
            range: between(b),
            dimension: dimension.to_owned(),
            limit: Some(limit.unwrap_or(20).clamp(1, 1000)),
            filters: sc.property_filters(),
            include_internal: false,
            include_bots: false,
            explain: false,
            namespace: None,
        });
        let result = ask(self.deps.query.as_ref(), cx, query).await?;
        if !matches!(result, AdHocResult::Sessions { .. }) {
            return Err(wrong_kind("sessions"));
        }
        Ok((plan.range, result))
    }

    /// A funnel of visitors through two to ten web event steps within `window` of the first,
    /// entering in the request's range.
    ///
    /// # Errors
    /// Disabled, not found, an invalid request or step, or a failed query.
    pub async fn web_funnel(
        &self,
        cx: &Ctx,
        property: &str,
        request: &OverviewRequest,
        window: &str,
        steps: &[FunnelStepInput],
    ) -> Result<(ReportRange, AdHocResult), WebError> {
        self.gate(cx, Action::Read)?;
        if !(2..=10).contains(&steps.len()) {
            return Err(invalid("/steps", "a funnel has 2 to 10 steps"));
        }
        let prop = self.property(cx, property).await?;
        let tz = TimeZone::get(&prop.timezone).map_err(unavailable)?;
        let today = cx.now().as_jiff().to_zoned(tz.clone()).date();
        let plan = plan(request, today)?;
        let b = bounds(&tz, civil(plan.range.from), civil(plan.range.to))?;
        let sc = Scope {
            prop: &prop,
            filters: &plan.filters,
        };
        let query = funnel_query(&sc, steps, window, between(b))?;
        let result = ask(self.deps.query.as_ref(), cx, AdHocQuery::Funnel(query)).await?;
        if !matches!(result, AdHocResult::Funnel { .. }) {
            return Err(wrong_kind("funnel"));
        }
        Ok((plan.range, result))
    }
}

/// The C3 funnel of `web.funnel` (WEB-FR-31).
///
/// A funnel may mix website and app events of one namespace
/// (`/pricing -> signup_started -> signup_completed`), so the query is scoped to the property's
/// namespace, not to the property. The property constrains only the website steps, the ones
/// with a `path` and the `$pageview` steps: an app property writes `signup_completed` under its
/// own property id, which a global property filter would exclude. The caller's filters stay
/// global.
fn funnel_query(
    sc: &Scope<'_>,
    steps: &[FunnelStepInput],
    window: &str,
    range: wrapt_analytics_api::TimeRange,
) -> Result<FunnelQuery, WebError> {
    let property = serde_json::to_value(sc.property_filter()).map_err(unavailable)?;
    let step_values: Vec<Value> = steps
        .iter()
        .map(|s| {
            let mut filters: Vec<Value> = s
                .path
                .iter()
                .map(|p| {
                    json!({"field": "path",
                           "op": if s.starts_with { "starts_with" } else { "eq" },
                           "value": p})
                })
                .collect();
            if s.path.is_some() || s.event == crate::reports::PAGEVIEW {
                filters.insert(0, property.clone());
            }
            json!({"event": s.event, "filters": filters})
        })
        .collect();
    let filters: Vec<Value> = sc
        .filters
        .iter()
        .map(|f| serde_json::to_value(f).map_err(unavailable))
        .collect::<Result<_, _>>()?;
    let body = json!({
        "steps": step_values, "window": window, "unit": "visitor", "order": "ordered",
        "range": serde_json::to_value(range).map_err(unavailable)?,
        "timezone": sc.prop.timezone, "filters": filters, "namespace": sc.prop.namespace,
    });
    serde_json::from_value(body)
        .map_err(|e| invalid("/window", &format!("the funnel is not valid: {e}")))
}

#[cfg(test)]
mod tests {
    use wrapt_analytics_api::{EventSelector, Filter, FilterOp, TimeRange};

    use super::*;
    use crate::service::Prop;

    fn step(event: &str, path: Option<&str>) -> FunnelStepInput {
        FunnelStepInput {
            event: event.into(),
            path: path.map(Into::into),
            starts_with: false,
        }
    }

    fn property_filter() -> Filter {
        Filter {
            field: "property".into(),
            op: FilterOp::Eq,
            value: Some(Value::String("acme-web".into())),
        }
    }

    /// Review M4 (WEB-FR-31): the funnel is scoped to the namespace and only the website steps
    /// carry the property, so an app event of the same namespace counts as a later step.
    #[test]
    fn the_property_constrains_only_the_website_steps_of_a_namespace_funnel() {
        let prop = Prop {
            id: 1,
            slug: "acme-web".into(),
            timezone: "Europe/Berlin".into(),
            namespace: "acme".into(),
            project: None,
        };
        let user = Filter {
            field: "country".into(),
            op: FilterOp::Eq,
            value: Some(json!("DE")),
        };
        let sc = Scope {
            prop: &prop,
            filters: std::slice::from_ref(&user),
        };
        let steps = [
            step("$pageview", Some("/pricing")),
            step("signup_started", None),
            step("signup_completed", None),
            step("$pageview", None),
        ];
        let range = TimeRange::Between {
            from: "2026-10-20T00:00:00Z".parse().unwrap(),
            to: "2026-10-27T00:00:00Z".parse().unwrap(),
        };
        let q = funnel_query(&sc, &steps, "1d", range).unwrap();
        assert_eq!(q.namespace.as_deref(), Some("acme"));
        assert_eq!(
            q.filters,
            vec![user],
            "the namespace scope plus the caller's filters"
        );
        let property_on = |i: usize| q.steps[i].filters.contains(&property_filter());
        assert!(property_on(0), "a path step is a website step");
        assert!(
            !property_on(1) && !property_on(2),
            "app events stay namespace-wide"
        );
        assert!(property_on(3), "a $pageview step is a website step");
        assert!(matches!(&q.steps[2].event, EventSelector::Name(n) if n == "signup_completed"));
    }
}
