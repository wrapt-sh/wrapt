//! The run routes. They are wired to the service with their final request and response schemas;
//! until the run engine exists the service answers `not_implemented`.

use axum::{
    Extension,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json, ResponseResources};
use wrapt_loops_api::{
    ListRuns, LoopsService, ReviewItem, Run, RunDetail, RunLogEntry, RunLoop, RunPage,
};

use super::{Params, number, problem};
use crate::service::Service;

/// Starts a manual or test run.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(transparent)]
pub(crate) struct RunLoopBody(#[garde(skip)] pub(crate) RunLoop);

/// A run's log after a sequence number.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct EventsParams {
    after_seq: Option<i64>,
    limit: Option<u32>,
}

/// A run's log entries, oldest first.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct LoopRunEventList {
    /// The entries after the requested sequence number.
    pub(crate) items: Vec<RunLogEntry>,
}

/// The loop's outputs waiting for review, newest first.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct LoopReviewList {
    /// The items the reader may see.
    pub(crate) items: Vec<ReviewItem>,
}

/// The loop's id, which a replay of a run command is authorized against.
async fn loop_resource(s: &Service, cx: &Ctx, key: &str) -> Result<uuid::Uuid, ApiError> {
    s.get(cx, key)
        .await
        .map(|d| d.loop_.id.as_uuid())
        .map_err(problem)
}

/// Starts a manual or test run: `202` with the run.
#[utoipa::path(post,path="/loops/{key}:run",operation_id="loops_run",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),("Idempotency-Key"=Option<String>,Header)),
    request_body=RunLoopBody,
    responses((status=202,description="The queued run",body=Run)))]
async fn run(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<RunLoopBody>,
) -> Result<Response, ApiError> {
    let run = s.run(&cx, &key, body.0).await.map_err(problem)?;
    let id = loop_resource(&s, &cx, &key).await?;
    Ok((
        StatusCode::ACCEPTED,
        Extension(ResponseResources(vec![id])),
        Json(run),
    )
        .into_response())
}

/// Lists a loop's runs, newest first. The metadata follows the loop's visibility.
#[utoipa::path(get,path="/loops/{key}/runs",operation_id="loops_runs_list",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),
        ("status"=Option<String>,Query,description="Only this run status."),
        ("limit"=Option<u32>,Query,description="1 to 100."),
        ("cursor"=Option<String>,Query,description="The `next_cursor` of the previous page.")),
    responses((status=200,description="A page of runs",body=RunPage)))]
async fn runs_list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Params(query): Params<ListRuns>,
) -> Result<Json<RunPage>, ApiError> {
    s.list_runs(&cx, &key, query)
        .await
        .map(Json)
        .map_err(problem)
}

/// Reads a run with its outputs. Content is left out (`content_restricted`) for a reader who
/// may not see it.
#[utoipa::path(get,path="/loops/{key}/runs/{n}",operation_id="loops_runs_get",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),("n"=i64,Path,description="The run number.")),
    responses((status=200,description="The run",body=RunDetail)))]
async fn runs_get(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, n)): Path<(String, String)>,
) -> Result<Json<RunDetail>, ApiError> {
    s.get_run(&cx, &key, number(&n)?)
        .await
        .map(Json)
        .map_err(problem)
}

/// A run's log. `404` for a reader who may not see the run's content.
#[utoipa::path(get,path="/loops/{key}/runs/{n}/events",operation_id="loops_runs_events",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),("n"=i64,Path,description="The run number."),
        ("after_seq"=Option<i64>,Query,description="Only entries after this sequence number."),
        ("limit"=Option<u32>,Query,description="At most this many entries.")),
    responses((status=200,description="The log entries",body=LoopRunEventList)))]
async fn runs_events(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, n)): Path<(String, String)>,
    Params(params): Params<EventsParams>,
) -> Result<Json<LoopRunEventList>, ApiError> {
    s.run_events(&cx, &key, number(&n)?, params.after_seq, params.limit)
        .await
        .map(|items| Json(LoopRunEventList { items }))
        .map_err(problem)
}

/// Cancels a queued or running run.
#[utoipa::path(post,path="/loops/{key}/runs/{n}:cancel",operation_id="loops_runs_cancel",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),("n"=i64,Path,description="The run number."),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The run",body=Run)))]
async fn runs_cancel(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, n)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let run = s
        .cancel_run(&cx, &key, number(&n)?)
        .await
        .map_err(problem)?;
    let id = loop_resource(&s, &cx, &key).await?;
    Ok((Extension(ResponseResources(vec![id])), Json(run)).into_response())
}

/// The loop's outputs waiting for review, each resolved with the reader's own view of its
/// proposal; proposals the reader cannot see are left out.
#[utoipa::path(get,path="/loops/{key}/reviews",operation_id="loops_reviews_list",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id.")),
    responses((status=200,description="Items waiting for review",body=LoopReviewList)))]
async fn reviews_list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<LoopReviewList>, ApiError> {
    s.list_reviews(&cx, &key)
        .await
        .map(|items| Json(LoopReviewList { items }))
        .map_err(problem)
}

pub(super) fn routes() -> ApiRouter<Service> {
    ApiRouter::new()
        .routes(routes!(run))
        .routes(routes!(runs_list))
        .routes(routes!(runs_get))
        .routes(routes!(runs_events))
        .routes(routes!(runs_cancel))
        .routes(routes!(reviews_list))
}
