//! The lifecycle custom methods (ADR-0004, plan D17): `/ab/{key}:submit|approve|reject|start|
//! stop|extend|replan|archive|qa`, `GET /ab/{key}/checklist` and the A/A state of a property.

use axum::extract::{Path, State};
use axum::response::Response;
use utoipa_axum::routes;
use wrapt_ab_api::{
    ArchiveExperiment, Checklist, Experiment, ExtendExperiment, PropertyAa, QaCheck,
    RejectExperiment, ReplanExperiment, SetPropertyAa, StopExperiment,
};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, Json, precondition};

use super::{body, ok, problem, versioned};
use crate::service::Service;

body!(ExperimentRejectBody, RejectExperiment);
body!(StopBody, StopExperiment);
body!(ExtendBody, ExtendExperiment);
body!(ReplanBody, ReplanExperiment);
body!(ArchiveBody, ArchiveExperiment);
body!(QaBody, QaCheck);
body!(AaBody, SetPropertyAa);

fn entity(e: Experiment) -> Response {
    ok(versioned(e.version, e.id.as_uuid(), e))
}

/// The launch checklist, computed now.
#[utoipa::path(get, path = "/ab/{key}/checklist", operation_id = "ab_checklist", tag = "ab",
    params(("key" = String, Path)),
    responses((status = 200, description = "The launch checklist", body = Checklist)))]
async fn checklist(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Checklist>, ApiError> {
    s.checklist_of(&cx, &key).await.map(Json).map_err(problem)
}

/// Sends a draft to review; `422` lists the checklist items that are missing.
#[utoipa::path(post, path = "/ab/{key}:submit", operation_id = "ab_submit", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    responses((status = 200, description = "The experiment in review", body = Experiment, headers(("ETag" = String)))))]
async fn submit(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.submit_experiment(&cx, &key, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// Approves an experiment in review. Only a person approves.
#[utoipa::path(post, path = "/ab/{key}:approve", operation_id = "ab_approve", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    responses((status = 200, description = "The approved experiment", body = Experiment, headers(("ETag" = String)))))]
async fn approve(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.approve_experiment(&cx, &key, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// Sends an experiment in review back to draft with a reason.
#[utoipa::path(post, path = "/ab/{key}:reject", operation_id = "ab_reject", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    request_body = ExperimentRejectBody,
    responses((status = 200, description = "The draft", body = Experiment, headers(("ETag" = String)))))]
async fn reject(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<ExperimentRejectBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.reject_experiment(&cx, &key, body.0, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// Starts an approved experiment, or schedules it when `start_at` is in the future. Never an
/// agent.
#[utoipa::path(post, path = "/ab/{key}:start", operation_id = "ab_start", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    responses((status = 200, description = "The running (or scheduled) experiment", body = Experiment, headers(("ETag" = String)))))]
async fn start(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.start_experiment(&cx, &key, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// Stops a running experiment for one of the PRD's reasons.
#[utoipa::path(post, path = "/ab/{key}:stop", operation_id = "ab_stop", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    request_body = StopBody,
    responses((status = 200, description = "The stopped experiment", body = Experiment, headers(("ETag" = String)))))]
async fn stop(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<StopBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.stop_experiment(&cx, &key, body.0, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// Moves the planned end date of a running experiment.
#[utoipa::path(post, path = "/ab/{key}:extend", operation_id = "ab_extend", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    request_body = ExtendBody,
    responses((status = 200, description = "The extended experiment", body = Experiment, headers(("ETag" = String)))))]
async fn extend(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<ExtendBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.extend_experiment(&cx, &key, body.0, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// Declares a new planned sample size on the record; closed once a decision-grade result exists.
#[utoipa::path(post, path = "/ab/{key}:replan", operation_id = "ab_replan", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    request_body = ReplanBody,
    responses((status = 200, description = "The re-planned experiment", body = Experiment, headers(("ETag" = String)))))]
async fn replan(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<ReplanBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.replan_experiment(&cx, &key, body.0, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// Archives a decided experiment whose flag-removal task is closed or waived.
#[utoipa::path(post, path = "/ab/{key}:archive", operation_id = "ab_archive", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    request_body = ArchiveBody,
    responses((status = 200, description = "The archived experiment", body = Experiment, headers(("ETag" = String)))))]
async fn archive(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<ArchiveBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.archive_experiment(&cx, &key, body.0, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// Marks a variant QA-checked, or clears the mark; every variant carries its preview link.
#[utoipa::path(post, path = "/ab/{key}:qa", operation_id = "ab_qa", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    request_body = QaBody,
    responses((status = 200, description = "The experiment", body = Experiment, headers(("ETag" = String)))))]
async fn qa(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<QaBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.qa_experiment(&cx, &key, body.0, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// The A/A test state of a property.
#[utoipa::path(get, path = "/ab/properties/{property}/aa", operation_id = "ab_property_aa", tag = "ab",
    params(("property" = String, Path, description = "The property slug or numeric id.")),
    responses((status = 200, description = "The A/A state", body = PropertyAa)))]
async fn property_aa(
    State(s): State<Service>,
    cx: Ctx,
    Path(property): Path<String>,
) -> Result<Json<PropertyAa>, ApiError> {
    s.get_property_aa(&cx, &property)
        .await
        .map(Json)
        .map_err(problem)
}

/// Records or clears the A/A state of a property; a waiver needs a reason. Reviewers and admins.
#[utoipa::path(patch, path = "/ab/properties/{property}/aa", operation_id = "ab_property_aa_set", tag = "ab",
    params(("property" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = AaBody,
    responses((status = 200, description = "The A/A state", body = PropertyAa)))]
async fn set_property_aa(
    State(s): State<Service>,
    cx: Ctx,
    Path(property): Path<String>,
    Json(body): Json<AaBody>,
) -> Result<Json<PropertyAa>, ApiError> {
    s.put_property_aa(&cx, &property, body.0)
        .await
        .map(Json)
        .map_err(problem)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(checklist))
        .routes(routes!(submit))
        .routes(routes!(approve))
        .routes(routes!(reject))
        .routes(routes!(start))
        .routes(routes!(stop))
        .routes(routes!(extend))
        .routes(routes!(replan))
        .routes(routes!(archive))
        .routes(routes!(qa))
        .routes(routes!(property_aa, set_property_aa))
}
