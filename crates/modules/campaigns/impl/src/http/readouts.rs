//! Readout windows: `GET .../readouts` and `POST .../readouts/{window}:take|waive`.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use wrapt_campaigns_api::{
    CampaignsError, CampaignsService, DraftReadout, Readout, ReadoutWindow, TakeReadout,
    WaiveReadout, WindowKey,
};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};

use super::{body, problem};
use crate::service::Service;

body!(TakeBody, TakeReadout);
body!(WaiveBody, WaiveReadout);
body!(DraftBody, DraftReadout);

fn window(raw: &str) -> Result<WindowKey, ApiError> {
    WindowKey::parse(raw).ok_or_else(|| problem(CampaignsError::NotFound))
}

/// The four readout windows with their state.
#[utoipa::path(get, path = "/campaigns/{key}/readouts", operation_id = "campaigns_readouts_list", tag = "campaigns",
    params(("key" = String, Path)),
    responses((status = 200, description = "Windows", body = Vec<ReadoutWindow>)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Vec<ReadoutWindow>>, ApiError> {
    s.readouts(&cx, &key).await.map(Json).map_err(problem)
}

/// Marks a ready window as taken, with optional text.
#[utoipa::path(post, path = "/campaigns/{key}/readouts/{window}:take", operation_id = "campaigns_readouts_take", tag = "campaigns",
    params(("key" = String, Path), ("window" = String, Path, description = "launch_30, launch_90, stop_30 or stop_90."), ("Idempotency-Key" = Option<String>, Header)),
    request_body = TakeBody,
    responses((status = 200, description = "The readout", body = Readout)))]
async fn take(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, w)): Path<(String, String)>,
    Json(body): Json<TakeBody>,
) -> Result<Json<Readout>, ApiError> {
    s.take_readout(&cx, &key, window(&w)?, body.0)
        .await
        .map(Json)
        .map_err(problem)
}

/// Waives a ready window with a reason.
#[utoipa::path(post, path = "/campaigns/{key}/readouts/{window}:waive", operation_id = "campaigns_readouts_waive", tag = "campaigns",
    params(("key" = String, Path), ("window" = String, Path, description = "launch_30, launch_90, stop_30 or stop_90."), ("Idempotency-Key" = Option<String>, Header)),
    request_body = WaiveBody,
    responses((status = 200, description = "The waiver", body = Readout)))]
async fn waive(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, w)): Path<(String, String)>,
    Json(body): Json<WaiveBody>,
) -> Result<Json<Readout>, ApiError> {
    s.waive_readout(&cx, &key, window(&w)?, body.0)
        .await
        .map(Json)
        .map_err(problem)
}

/// Stores a draft readout with the numbers as they stand; it never takes the window. An agent
/// may draft directly; a person adopts the draft with `:take` and `from_draft`.
#[utoipa::path(post, path = "/campaigns/{key}/readouts:draft", operation_id = "campaigns_readouts_draft", tag = "campaigns",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = DraftBody,
    responses((status = 201, description = "The draft", body = Readout)))]
async fn draft(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<DraftBody>,
) -> Result<Response, ApiError> {
    let r = CampaignsService::draft_readout(&s, &cx, &key, body.0)
        .await
        .map_err(problem)?;
    Ok((StatusCode::CREATED, Json(r)).into_response())
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(list))
        .routes(routes!(take))
        .routes(routes!(waive))
        .routes(routes!(draft))
}
