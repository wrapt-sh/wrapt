//! The campaign's tasks: `GET|POST /campaigns/{key}/tasks`.

use axum::extract::{Path, State};
use utoipa_axum::routes;
use wrapt_campaigns_api::{CampaignTaskCreated, CampaignsService, NewCampaignTask, TaskIndexRow};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};

use super::{body, problem};
use crate::service::Service;

body!(NewTaskBody, NewCampaignTask);

/// The tasks that name the campaign as their source, limited to what the caller can read.
#[utoipa::path(get, path = "/campaigns/{key}/tasks", operation_id = "campaigns_tasks_list", tag = "campaigns",
    params(("key" = String, Path)),
    responses((status = 200, description = "Task index rows", body = Vec<TaskIndexRow>)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Vec<TaskIndexRow>>, ApiError> {
    s.tasks(&cx, &key).await.map(Json).map_err(problem)
}

/// Creates a task through Tasks with the campaign as its source.
#[utoipa::path(post, path = "/campaigns/{key}/tasks", operation_id = "campaigns_tasks_create", tag = "campaigns",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = NewTaskBody,
    responses((status = 200, description = "The new task's key", body = CampaignTaskCreated)))]
async fn create(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<NewTaskBody>,
) -> Result<Json<CampaignTaskCreated>, ApiError> {
    s.add_task(&cx, &key, body.0)
        .await
        .map(Json)
        .map_err(problem)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new().routes(routes!(list, create))
}
