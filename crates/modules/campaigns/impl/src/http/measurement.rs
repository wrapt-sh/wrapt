//! Measurement reads: `GET /campaigns/{key}/measurement|pacing|funnel`. Every figure the
//! analytics ports cannot give degrades to "unknown" inside the answer; the endpoints answer
//! `200` for a campaign that is not measured yet.

use axum::extract::{Path, State};
use utoipa_axum::routes;
use wrapt_campaigns_api::{CampaignsService, Funnel, Measurement, Pacing};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};

use super::problem;
use crate::service::Service;

/// Goal progress, pacing, the attribution figures, coverage, impact, secondary metrics and
/// guardrails.
#[utoipa::path(get, path = "/campaigns/{key}/measurement", operation_id = "campaigns_measurement", tag = "campaigns",
    params(("key" = String, Path)),
    responses((status = 200, description = "Measurement", body = Measurement)))]
async fn measurement(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Measurement>, ApiError> {
    CampaignsService::measurement(&s, &cx, &key)
        .await
        .map(Json)
        .map_err(problem)
}

/// Pacing of the goal against its curve; `null` without a measured, launched goal.
#[utoipa::path(get, path = "/campaigns/{key}/pacing", operation_id = "campaigns_pacing", tag = "campaigns",
    params(("key" = String, Path)),
    responses((status = 200, description = "Pacing, or null", body = Option<Pacing>)))]
async fn pacing(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Option<Pacing>>, ApiError> {
    CampaignsService::pacing(&s, &cx, &key)
        .await
        .map(Json)
        .map_err(problem)
}

/// The funnel from spend to won with cost per stage and pipeline per spend.
#[utoipa::path(get, path = "/campaigns/{key}/funnel", operation_id = "campaigns_funnel", tag = "campaigns",
    params(("key" = String, Path)),
    responses((status = 200, description = "Funnel", body = Funnel)))]
async fn funnel(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Funnel>, ApiError> {
    CampaignsService::funnel(&s, &cx, &key)
        .await
        .map(Json)
        .map_err(problem)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(measurement))
        .routes(routes!(pacing))
        .routes(routes!(funnel))
}
