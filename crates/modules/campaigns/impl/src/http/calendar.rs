//! `GET /campaigns/calendar` and the range query shared with the portfolio.

use axum::extract::{RawQuery, State};
use utoipa_axum::routes;
use wrapt_campaigns_api::{
    CampaignCalendar, CampaignRangeQuery, CampaignStatus, CampaignType, CampaignsError,
    CampaignsService,
};
use wrapt_core::{Date, FieldError, id::UserId};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json, ProjectParam};

use super::problem;
use crate::service::Service;

fn bad(pointer: &str, message: &str) -> ApiError {
    problem(CampaignsError::Invalid(vec![FieldError::new(
        pointer,
        "invalid_value",
        message,
    )]))
}

/// Reads `from`, `to` and the repeatable `type`, `status` and `owner` filters. `owner` is a user
/// id or `@me`. An unknown parameter, a repeated `from` or `to`, or a bad value is a `422`.
pub(super) fn parse_range(raw: Option<&str>, me: UserId) -> Result<CampaignRangeQuery, ApiError> {
    let mut q = CampaignRangeQuery::default();
    for pair in raw.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        match name {
            "from" | "to" => {
                let day: Date = value
                    .parse()
                    .map_err(|_| bad(&format!("/{name}"), "Expected a date as YYYY-MM-DD."))?;
                let slot = if name == "from" {
                    &mut q.from
                } else {
                    &mut q.to
                };
                if slot.replace(day).is_some() {
                    return Err(bad(&format!("/{name}"), "Given more than once."));
                }
            }
            "type" => q.types.push(
                CampaignType::parse(value).ok_or_else(|| bad("/type", "Not a campaign type."))?,
            ),
            "status" => q.statuses.push(
                CampaignStatus::parse(value)
                    .ok_or_else(|| bad("/status", "Not a campaign status."))?,
            ),
            // Read by the `ProjectParam` extractor.
            "project" => {}
            "owner" => q.owners.push(if value == "@me" || value == "%40me" {
                me
            } else {
                value
                    .parse()
                    .map_err(|_| bad("/owner", "Expected a user id or @me."))?
            }),
            _ => return Err(bad(&format!("/{name}"), "Unknown parameter.")),
        }
    }
    Ok(q)
}

/// The campaigns the caller can read, with their bars, markers (launch, stop, the four readout
/// due dates, goal due date) and partner pins in a date range. A campaign is in the result when
/// its bar crosses the range or a marker or pin falls inside it.
#[utoipa::path(get, path = "/campaigns/calendar", operation_id = "campaigns_calendar_get", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` reads every project the caller can see."),
        ("from" = String, Query, description = "First day, YYYY-MM-DD."),
        ("to" = String, Query, description = "Last day, YYYY-MM-DD; at most 800 days after `from`."),
        ("type" = Option<Vec<CampaignType>>, Query, description = "Repeatable type filter."),
        ("status" = Option<Vec<CampaignStatus>>, Query, description = "Repeatable status filter."),
        ("owner" = Option<Vec<String>>, Query, description = "Repeatable owner user id or `@me`.")),
    responses((status = 200, description = "The calendar", body = CampaignCalendar)))]
async fn get(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    RawQuery(raw): RawQuery,
) -> Result<Json<CampaignCalendar>, ApiError> {
    let mut q = parse_range(raw.as_deref(), cx.principal().user_id)?;
    q.project = project.0;
    s.calendar(&cx, q).await.map(Json).map_err(problem)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new().routes(routes!(get))
}
