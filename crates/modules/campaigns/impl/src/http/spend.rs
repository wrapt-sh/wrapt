//! Manual spend: `GET|POST /campaigns/{key}/spend`, `PATCH|DELETE .../spend/{id}`.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_campaigns_api::{CampaignsService, NewSpend, SpendEntry, SpendPatch, SpendSummary};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, Json, precondition};

use super::{body, ok, problem, versioned_plain};
use crate::service::Service;

body!(NewSpendBody, NewSpend);
body!(SpendPatchBody, SpendPatch);

/// The entries with totals per currency and burn against the plan. No entries means no spend was
/// entered; it is never zero.
#[utoipa::path(get, path = "/campaigns/{key}/spend", operation_id = "campaigns_spend_list", tag = "campaigns",
    params(("key" = String, Path)),
    responses((status = 200, description = "Spend", body = SpendSummary)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<SpendSummary>, ApiError> {
    s.spend(&cx, &key).await.map(Json).map_err(problem)
}

/// Adds a spend entry. Agents may not.
#[utoipa::path(post, path = "/campaigns/{key}/spend", operation_id = "campaigns_spend_create", tag = "campaigns",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = NewSpendBody,
    responses((status = 201, description = "Created entry", body = SpendEntry, headers(("Location" = String), ("ETag" = String)))))]
async fn create(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<NewSpendBody>,
) -> Result<Response, ApiError> {
    let e = s.add_spend(&cx, &key, body.0).await.map_err(problem)?;
    let location = format!("/api/v1/campaigns/{key}/spend/{}", e.id);
    Ok(versioned_plain(e.version, e).created(location))
}

/// Edits an entry; the change is appended to its history.
#[utoipa::path(patch, path = "/campaigns/{key}/spend/{id}", operation_id = "campaigns_spend_update", tag = "campaigns",
    params(("key" = String, Path), ("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = SpendPatchBody,
    responses((status = 200, description = "Updated entry", body = SpendEntry, headers(("ETag" = String)))))]
async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    if_match: IfMatch,
    Json(body): Json<SpendPatchBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let e = s
        .edit_spend(&cx, &key, id, body.0, expected)
        .await
        .map_err(problem)?;
    Ok(ok(versioned_plain(e.version, e)))
}

/// Deletes an entry; people only, recorded in the activity feed.
#[utoipa::path(delete, path = "/campaigns/{key}/spend/{id}", operation_id = "campaigns_spend_delete", tag = "campaigns",
    params(("key" = String, Path), ("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Deleted")))]
async fn delete(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
) -> Result<Response, ApiError> {
    s.delete_spend(&cx, &key, id).await.map_err(problem)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(list, create))
        .routes(routes!(update, delete))
}
