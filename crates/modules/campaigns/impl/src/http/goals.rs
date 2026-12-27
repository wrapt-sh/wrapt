//! Goal history and the primary goal: `GET|POST /campaigns/{key}/goals`.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use wrapt_campaigns_api::{CampaignsService, Goal, SetGoal};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, Json, precondition};

use super::{body, outcome, problem};
use crate::service::Service;

body!(SetGoalBody, SetGoal);

/// The goal history, newest first.
#[utoipa::path(get, path = "/campaigns/{key}/goals", operation_id = "campaigns_goals_list", tag = "campaigns",
    params(("key" = String, Path)),
    responses((status = 200, description = "Goal versions", body = Vec<Goal>)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Vec<Goal>>, ApiError> {
    s.goals(&cx, &key).await.map(Json).map_err(problem)
}

/// Sets or changes the primary goal; every call adds a version. A reason is required once the
/// campaign has left draft and planned. An agent's goal is held for review.
#[utoipa::path(post, path = "/campaigns/{key}/goals", operation_id = "campaigns_goals_set", tag = "campaigns",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = SetGoalBody,
    responses(
        (status = 200, description = "The new goal version", body = Goal),
        (status = 202, description = "An agent's goal waits for review", body = super::Proposed),
    ))]
async fn set(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<SetGoalBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let done = s
        .set_goal(&cx, &key, body.0, expected)
        .await
        .map_err(problem)?;
    Ok(outcome(done, |g| Json(g).into_response()))
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new().routes(routes!(list, set))
}
