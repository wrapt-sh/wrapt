//! Deal routes.

use axum::{
    extract::{Path, State},
    response::Response,
};
use utoipa_axum::routes;
use wrapt_crm_api::{CloseDeal, CreateDeal, Deal, DealPatch, MoveDeal, ReopenDeal, SetNextAction};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IdempotencyKey, IfMatch, Json, ProjectParam, precondition,
};

use super::{body, failure, meta, ok, proposed, versioned_with};
use crate::service::{Service, is_agent};

body!(CreateDealBody, CreateDeal);
body!(DealPatchBody, DealPatch);
body!(MoveDealBody, MoveDeal);
body!(CloseDealBody, CloseDeal);
body!(ReopenDealBody, ReopenDeal);
body!(SetNextActionBody, SetNextAction);

/// The deal as a response. It carries the next action's task key, kind and due date, so the task
/// is declared too: an idempotent replay re-authorizes it (ADR-0004).
async fn entity(s: &Service, cx: &Ctx, d: Deal) -> Result<Response, ApiError> {
    Ok(ok(with_tasks(s, cx, d).await?))
}

async fn with_tasks(
    s: &Service,
    cx: &Ctx,
    d: Deal,
) -> Result<wrapt_http::Versioned<Deal>, ApiError> {
    let keys: Vec<String> = d.next_action.iter().map(|n| n.task_key.clone()).collect();
    let tasks = s.task_ids(cx, &keys).await.map_err(failure)?;
    Ok(versioned_with(d.version, d.id.as_uuid(), tasks, d))
}

/// Creates a deal for a company that has no open deal in the pipeline.
#[utoipa::path(post, path = "/deals", operation_id = "deals_create", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("Idempotency-Key" = Option<String>, Header)),
    request_body = CreateDealBody,
    responses((status = 201, description = "Created deal", body = Deal, headers(("Location" = String), ("ETag" = String)))))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Json(body): Json<CreateDealBody>,
) -> Result<Response, ApiError> {
    let s = s.in_project(project.0);
    let d = s.create_deal_in(&cx, body.0).await.map_err(failure)?;
    let location = format!("/api/v1/deals/{}", d.key);
    Ok(with_tasks(&s, &cx, d).await?.created(location))
}

/// Reads a deal.
#[utoipa::path(get, path = "/deals/{key}", operation_id = "deals_get", tag = "crm",
    params(("key" = String, Path)),
    responses((status = 200, description = "Deal", body = Deal, headers(("ETag" = String)))))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    entity(&s, &cx, s.get_deal(&cx, &key).await.map_err(failure)?).await
}

/// Merge patch; a `stage` moves the deal to the top of that open column.
#[utoipa::path(patch, path = "/deals/{key}", operation_id = "deals_update", tag = "crm",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = DealPatchBody,
    responses(
        (status = 200, description = "Updated deal", body = Deal, headers(("ETag" = String))),
        (status = 202, description = "An agent's change waits for review", body = super::Proposed),
    ))]
pub(crate) async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idem: IdempotencyKey,
    Json(body): Json<DealPatchBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    if is_agent(&cx) {
        let changes = serde_json::to_value(&body.0)
            .map_err(|_| failure(crate::service::unavailable("patch").into()))?;
        let gated = s
            .propose_field(&cx, &key, changes, expected, meta(idem), false)
            .await
            .map_err(failure)?;
        if let Some(response) = proposed(&gated) {
            return Ok(response);
        }
        return entity(&s, &cx, s.get_deal(&cx, &key).await.map_err(failure)?).await;
    }
    entity(
        &s,
        &cx,
        s.update_deal_in(&cx, &key, body.0, expected)
            .await
            .map_err(failure)?,
    )
    .await
}

/// Moves a deal between open stages or reorders it within a column.
#[utoipa::path(post, path = "/deals/{key}:move", operation_id = "deals_move", tag = "crm",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = MoveDealBody,
    responses(
        (status = 200, description = "Moved deal", body = Deal, headers(("ETag" = String))),
        (status = 202, description = "An agent's move waits for review", body = super::Proposed),
    ))]
pub(crate) async fn move_deal(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idem: IdempotencyKey,
    Json(body): Json<MoveDealBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    if is_agent(&cx) {
        // An agent changes the stage only; the card lands on top of the column.
        let Some(stage) = body.0.stage.clone() else {
            return Err(failure(
                crate::service::invalid("/stage", "An agent moves a deal to a stage.").into(),
            ));
        };
        let gated = s
            .propose_field(
                &cx,
                &key,
                serde_json::json!({"stage": stage}),
                expected,
                meta(idem),
                false,
            )
            .await
            .map_err(failure)?;
        if let Some(response) = proposed(&gated) {
            return Ok(response);
        }
        return entity(&s, &cx, s.get_deal(&cx, &key).await.map_err(failure)?).await;
    }
    entity(
        &s,
        &cx,
        s.move_deal_in(&cx, &key, body.0, expected)
            .await
            .map_err(failure)?,
    )
    .await
}

/// Closes a deal won or lost; closing a closed deal changes its outcome.
#[utoipa::path(post, path = "/deals/{key}:close", operation_id = "deals_close", tag = "crm",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = CloseDealBody,
    responses(
        (status = 200, description = "Closed deal", body = Deal, headers(("ETag" = String))),
        (status = 202, description = "An agent's close waits for review", body = super::Proposed),
    ))]
pub(crate) async fn close(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idem: IdempotencyKey,
    Json(body): Json<CloseDealBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    if is_agent(&cx) {
        // Won and Lost are always reviewed, whatever the grant says.
        let gated = s
            .propose_close(&cx, &key, &body.0, expected, meta(idem))
            .await
            .map_err(failure)?;
        if let Some(response) = proposed(&gated) {
            return Ok(response);
        }
        return entity(&s, &cx, s.get_deal(&cx, &key).await.map_err(failure)?).await;
    }
    entity(
        &s,
        &cx,
        s.close_deal_in(&cx, &key, body.0, expected)
            .await
            .map_err(failure)?,
    )
    .await
}

/// Returns a won or lost deal to an open stage; `409` with `existing` when the company has another open deal.
#[utoipa::path(post, path = "/deals/{key}:reopen", operation_id = "deals_reopen", tag = "crm",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = ReopenDealBody,
    responses((status = 200, description = "Reopened deal", body = Deal, headers(("ETag" = String)))))]
pub(crate) async fn reopen(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<ReopenDealBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    entity(
        &s,
        &cx,
        s.reopen_deal_in(&cx, &key, body.0, expected)
            .await
            .map_err(failure)?,
    )
    .await
}

/// Sets the deal's next action as a Tasks `sales` task (agents only suggest). A retried
/// `request_id` creates one task.
#[utoipa::path(post, path = "/deals/{key}:setNextAction", operation_id = "deals_set_next_action", tag = "crm",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = SetNextActionBody,
    responses((status = 200, description = "Deal with its next action", body = Deal, headers(("ETag" = String)))))]
pub(crate) async fn set_next_action(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<SetNextActionBody>,
) -> Result<Response, ApiError> {
    entity(
        &s,
        &cx,
        s.set_next_action_in(&cx, &key, body.0)
            .await
            .map_err(failure)?,
    )
    .await
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(create))
        .routes(routes!(get, update))
        .routes(routes!(move_deal))
        .routes(routes!(close))
        .routes(routes!(reopen))
        .routes(routes!(set_next_action))
}
