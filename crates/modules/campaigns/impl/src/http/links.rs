//! Tracked links: `GET|POST /campaigns/{key}/links` and `POST .../links/{code}:archive`.

use axum::extract::{Path, State};
use axum::response::Response;
use utoipa_axum::routes;
use wrapt_campaigns_api::{CampaignsService, NewLinkResult, NewTrackedLink, TrackedLink};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};

use super::{body, problem};
use crate::service::Service;

body!(NewLinkBody, NewTrackedLink);

/// The tracked links of a campaign, oldest first.
#[utoipa::path(get, path = "/campaigns/{key}/links", operation_id = "campaigns_links_list", tag = "campaigns",
    params(("key" = String, Path)),
    responses((status = 200, description = "Tracked links", body = Vec<TrackedLink>)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Vec<TrackedLink>>, ApiError> {
    s.links(&cx, &key).await.map(Json).map_err(problem)
}

/// Creates a tracked link; the code is generated unless given and free, and is the link's
/// `utm_content`. `warnings` lists soft problems such as an unset host allow-list.
#[utoipa::path(post, path = "/campaigns/{key}/links", operation_id = "campaigns_links_create", tag = "campaigns",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = NewLinkBody,
    responses((status = 201, description = "Created link", body = NewLinkResult, headers(("Location" = String)))))]
async fn create(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<NewLinkBody>,
) -> Result<Response, ApiError> {
    let done = s.add_link(&cx, &key, body.0).await.map_err(problem)?;
    let location = format!("/api/v1/campaigns/{key}/links");
    Ok(created(&location, done))
}

fn created(location: &str, body: NewLinkResult) -> Response {
    use axum::response::IntoResponse;
    let mut response = (axum::http::StatusCode::CREATED, axum::Json(body)).into_response();
    if let Ok(v) = axum::http::HeaderValue::from_str(location) {
        response
            .headers_mut()
            .insert(axum::http::header::LOCATION, v);
    }
    response
}

/// Archives a tracked link; archiving twice changes nothing.
#[utoipa::path(post, path = "/campaigns/{key}/links/{code}:archive", operation_id = "campaigns_links_archive", tag = "campaigns",
    params(("key" = String, Path), ("code" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 200, description = "The archived link", body = TrackedLink)))]
async fn archive(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, code)): Path<(String, String)>,
) -> Result<Json<TrackedLink>, ApiError> {
    s.archive_link(&cx, &key, &code)
        .await
        .map(Json)
        .map_err(problem)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(list, create))
        .routes(routes!(archive))
}
