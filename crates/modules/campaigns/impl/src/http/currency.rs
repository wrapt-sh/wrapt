//! The company currency: `GET /campaigns/currency` and `POST /campaigns/currency:change`.

use axum::extract::{Query, State};
use utoipa_axum::routes;
use wrapt_campaigns_api::{CampaignChangeCurrency, CampaignCurrency, CampaignsService};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json, ProjectParam};

use super::{body, problem};
use crate::service::Service;

#[derive(Debug, serde::Deserialize)]
struct Preview {
    currency: Option<String>,
}

body!(CampaignChangeCurrencyBody, CampaignChangeCurrency);

/// The currency of campaign budgets and spend: the project's currency. An administrator also gets
/// the budgets and spend rows still in another currency (at most 200 of each); everyone else gets
/// `null`. Deprecated: read the project's currency from `GET /projects/{slug}`.
#[utoipa::path(get, path = "/campaigns/currency", operation_id = "campaigns_currency_get", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("currency" = Option<String>, Query, description = "A currency to preview: the other rows are listed against it. Default the current setting.")),
    responses((status = 200, description = "The company currency", body = CampaignCurrency)))]
#[deprecated(note = "read the project's currency from the projects registry")]
async fn get(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(q): Query<Preview>,
) -> Result<Json<CampaignCurrency>, ApiError> {
    let s = s.in_project(project.0);
    s.currency(&cx, q.currency).await.map(Json).map_err(problem)
}

/// Changes the project's currency. Administrators only. Deprecated: forwards to
/// `POST /projects/{slug}:changeCurrency`, so its guards apply; refused with `409
/// campaigns.currency_rows_differ` while a module holds amounts in the project.
#[utoipa::path(post, path = "/campaigns/currency:change", operation_id = "campaigns_currency_change", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("Idempotency-Key" = Option<String>, Header)),
    request_body = CampaignChangeCurrencyBody,
    responses((status = 200, description = "The company currency", body = CampaignCurrency)))]
#[deprecated(note = "use POST /projects/{slug}:changeCurrency")]
async fn change(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Json(body): Json<CampaignChangeCurrencyBody>,
) -> Result<Json<CampaignCurrency>, ApiError> {
    let s = s.in_project(project.0);
    s.change_currency(&cx, body.0)
        .await
        .map(Json)
        .map_err(problem)
}

#[allow(deprecated)] // the routes stay one release (PJ6 B3)
pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(get))
        .routes(routes!(change))
}
