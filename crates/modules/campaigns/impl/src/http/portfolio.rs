//! `GET /campaigns/portfolio`.

use axum::extract::{RawQuery, State};
use utoipa_axum::routes;
use wrapt_campaigns_api::{CampaignPortfolio, CampaignStatus, CampaignType, CampaignsService};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json, ProjectParam};

use super::calendar::parse_range;
use super::problem;
use crate::service::Service;

/// The figures of the campaigns the caller can read that are in the range (all of them without
/// one): per campaign, per type and in total. Persons are counted once across campaigns.
#[utoipa::path(get, path = "/campaigns/portfolio", operation_id = "campaigns_portfolio_get", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` reads every project the caller can see."),
        ("from" = Option<String>, Query, description = "First day, YYYY-MM-DD."),
        ("to" = Option<String>, Query, description = "Last day, YYYY-MM-DD; at most 800 days after `from`."),
        ("type" = Option<Vec<CampaignType>>, Query, description = "Repeatable type filter."),
        ("status" = Option<Vec<CampaignStatus>>, Query, description = "Repeatable status filter."),
        ("owner" = Option<Vec<String>>, Query, description = "Repeatable owner user id or `@me`.")),
    responses((status = 200, description = "The portfolio", body = CampaignPortfolio)))]
async fn get(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    RawQuery(raw): RawQuery,
) -> Result<Json<CampaignPortfolio>, ApiError> {
    let mut q = parse_range(raw.as_deref(), cx.principal().user_id)?;
    q.project = project.0;
    s.portfolio(&cx, q).await.map(Json).map_err(problem)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new().routes(routes!(get))
}
