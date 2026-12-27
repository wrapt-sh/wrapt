//! The read behind `web.attribution` (DT5c D14, WEB-FR-33): conversions of a goal or an event by
//! the touch of the converting person, through the C3 kind `attribution` scoped to one property.

use jiff::tz::TimeZone;
use serde_json::Value;
use wrapt_analytics_api::{
    AdHocQuery, AdHocResult, AttributionDimension, AttributionModel, AttributionQuery, EventRef,
    EventSelector, Filter,
};
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_web_api::{ReportRange, WebError};

use crate::goal_metrics::filter_op;
use crate::reports::{OverviewRequest, ask, between, bounds, civil, plan, wrong_kind};
use crate::service::{Service, unavailable};

/// What an attribution read was asked.
#[derive(Debug, Clone)]
pub struct AttributionRequest {
    /// A goal slug of the property, else an event name.
    pub conversion: String,
    /// Which touch gets the credit.
    pub model: AttributionModel,
    /// What the credit is split by.
    pub dimension: AttributionDimension,
    /// How far before the conversion a session still counts (1 to 180, default 90).
    pub lookback_days: Option<u32>,
}

/// The answer of an attribution read.
#[derive(Debug, Clone)]
pub struct AttributionAnswer {
    /// The range of conversions.
    pub range: ReportRange,
    /// The goal slug when `conversion` named one.
    pub goal: Option<String>,
    /// The event that counted.
    pub event: String,
    /// The rows, most conversions first.
    pub rows: Vec<wrapt_analytics_api::AttributionRow>,
    /// All conversions counted.
    pub total: u64,
}

impl Service {
    /// Conversions by touch for a property: `conversion` is a goal's slug (its event match counts)
    /// or an event name.
    ///
    /// # Errors
    /// Disabled, not found, an invalid request or a failed query.
    pub async fn attribution(
        &self,
        cx: &Ctx,
        property: &str,
        request: &OverviewRequest,
        ask_for: &AttributionRequest,
    ) -> Result<AttributionAnswer, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let tz = TimeZone::get(&prop.timezone).map_err(unavailable)?;
        let today = cx.now().as_jiff().to_zoned(tz.clone()).date();
        let plan = plan(request, today)?;
        let b = bounds(&tz, civil(plan.range.from), civil(plan.range.to))?;
        let (goal, event, filters) = match self.get_goal(cx, property, &ask_for.conversion).await {
            Ok(g) => (
                Some(g.slug),
                g.matches.event,
                g.matches
                    .filters
                    .iter()
                    .map(|f| Filter {
                        field: f.field.clone(),
                        op: filter_op(f.op),
                        value: Some(Value::String(f.value.clone())),
                    })
                    .collect(),
            ),
            Err(WebError::NotFound) => (None, ask_for.conversion.clone(), Vec::new()),
            Err(other) => return Err(other),
        };
        let query = AttributionQuery {
            properties: vec![prop.slug.clone()],
            conversion: Some(EventRef {
                event: EventSelector::Name(event.clone()),
                filters,
            }),
            metric: None,
            filters: Vec::new(),
            campaign: None,
            model: ask_for.model,
            dimension: ask_for.dimension,
            range: between(b),
            lookback_days: ask_for.lookback_days,
            explain: false,
            namespace: Some(prop.namespace.clone()),
        };
        match ask(self.deps.query.as_ref(), cx, AdHocQuery::Attribution(query)).await? {
            AdHocResult::Attribution { rows, total, .. } => Ok(AttributionAnswer {
                range: plan.range,
                goal,
                event,
                rows,
                total,
            }),
            _ => Err(wrong_kind("attribution")),
        }
    }
}
