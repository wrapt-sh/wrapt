//! `GET /campaigns/{key}/experiment` and `POST /campaigns/{key}:setExperiment`.

use axum::extract::{Path, State};
use axum::response::Response;
use utoipa_axum::routes;
use wrapt_campaigns_api::{CampaignExperiment, CampaignSetExperiment, CampaignsService};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, Json, precondition};

use super::{body, ok, problem, versioned_plain};
use crate::service::Service;

body!(SetExperimentBody, CampaignSetExperiment);

/// The campaign's holdout or linked A/B test, with the test's lift when it can be shown.
#[utoipa::path(get, path = "/campaigns/{key}/experiment", operation_id = "campaigns_experiment_get", tag = "campaigns",
    params(("key" = String, Path)),
    responses((status = 200, description = "The experiment", body = CampaignExperiment)))]
async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<CampaignExperiment>, ApiError> {
    CampaignsService::experiment(&s, &cx, &key)
        .await
        .map(Json)
        .map_err(problem)
}

/// Links an A/B test, sets a holdout, replaces either, or clears both (both fields null). At most
/// one of the two may be set.
#[utoipa::path(post, path = "/campaigns/{key}:setExperiment", operation_id = "campaigns_experiment_set", tag = "campaigns",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = SetExperimentBody,
    responses((status = 200, description = "The experiment after the change", body = CampaignExperiment, headers(("ETag" = String)))))]
async fn set(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<SetExperimentBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let (experiment, version) = CampaignsService::set_experiment(&s, &cx, &key, body.0, expected)
        .await
        .map_err(problem)?;
    Ok(ok(versioned_plain(version, experiment)))
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new().routes(routes!(get, set))
}
