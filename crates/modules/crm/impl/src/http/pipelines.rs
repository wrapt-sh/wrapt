//! Pipeline, stage and field-definition routes.

use axum::{
    extract::{Path, Query, State},
    response::Response,
};
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::routes;
use wrapt_crm_api::{
    CustomFieldDefinition, FieldEntity, LinkDeals, LinkDealsResult, Pipeline, PipelinePatch,
    PreviewPricing, PricingPreview, RenameStage, StageHints,
};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, Json, ProjectParam, precondition};

use super::{body, failure, ok, versioned};
use crate::service::Service;

body!(PipelinePatchBody, PipelinePatch);
body!(RenameStageBody, RenameStage);
body!(PreviewPricingBody, PreviewPricing);
body!(LinkDealsBody, LinkDeals);

/// Lists the pipelines with their stages.
#[utoipa::path(get, path = "/crm/pipelines", operation_id = "crm_pipelines_list", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` lists every project the caller can see.")),
    responses((status = 200, description = "Pipelines", body = Vec<Pipeline>)))]
pub(crate) async fn list(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
) -> Result<Json<Vec<Pipeline>>, ApiError> {
    let s = s.in_project(project.0);
    s.list_pipelines(&cx).await.map(Json).map_err(failure)
}

/// Reads one pipeline by slug.
#[utoipa::path(get, path = "/crm/pipelines/{slug}", operation_id = "crm_pipelines_get", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("slug" = String, Path)),
    responses((status = 200, description = "Pipeline", body = Pipeline, headers(("ETag" = String)))))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(slug): Path<String>,
) -> Result<Response, ApiError> {
    let s = s.in_project(project.0);
    let p = s.get_pipeline(&cx, &slug).await.map_err(failure)?;
    Ok(ok(versioned(p.version, p.id.as_uuid(), p)))
}

/// Sets the pipeline lead and lost reasons (administrators; audited).
#[utoipa::path(patch, path = "/crm/pipelines/{slug}", operation_id = "crm_pipelines_update", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("slug" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = PipelinePatchBody,
    responses((status = 200, description = "Pipeline", body = Pipeline, headers(("ETag" = String)))))]
pub(crate) async fn update(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(slug): Path<String>,
    if_match: IfMatch,
    Json(body): Json<PipelinePatchBody>,
) -> Result<Response, ApiError> {
    let s = s.in_project(project.0);
    let expected = precondition(&if_match, None)?.expected();
    let p = s
        .patch_pipeline(&cx, &slug, body.0, expected)
        .await
        .map_err(failure)?;
    Ok(ok(versioned(p.version, p.id.as_uuid(), p)))
}

/// What saving a pricing rule would change over the open deals the caller can read (administrators).
#[utoipa::path(post, path = "/crm/pipelines/{slug}:previewPricing", operation_id = "crm_pipelines_preview_pricing", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("slug" = String, Path)),
    request_body = PreviewPricingBody,
    responses((status = 200, description = "The preview", body = PricingPreview)))]
pub(crate) async fn preview_pricing(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(slug): Path<String>,
    Json(body): Json<PreviewPricingBody>,
) -> Result<Json<PricingPreview>, ApiError> {
    let s = s.in_project(project.0);
    s.preview_pricing_in(&cx, &slug, body.0.pricing)
        .await
        .map(Json)
        .map_err(failure)
}

/// Links deals to a Stripe price the pipeline offers without changing any value (administrators; audited).
#[utoipa::path(post, path = "/crm/pipelines/{slug}:linkDeals", operation_id = "crm_pipelines_link_deals", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("slug" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = LinkDealsBody,
    responses((status = 200, description = "Linked and skipped deals", body = LinkDealsResult)))]
pub(crate) async fn link_deals(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(slug): Path<String>,
    Json(body): Json<LinkDealsBody>,
) -> Result<Json<LinkDealsResult>, ApiError> {
    let s = s.in_project(project.0);
    s.link_deals_in(&cx, &slug, body.0)
        .await
        .map(Json)
        .map_err(failure)
}

/// The history hint of each open stage over the deals the caller can read (counts only).
#[utoipa::path(get, path = "/crm/pipelines/{slug}/stage-hints", operation_id = "crm_pipelines_stage_hints", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("slug" = String, Path)),
    responses((status = 200, description = "One hint per open stage", body = StageHints)))]
pub(crate) async fn stage_hints(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(slug): Path<String>,
) -> Result<Json<StageHints>, ApiError> {
    let s = s.in_project(project.0);
    s.stage_hints_in(&cx, &slug)
        .await
        .map(Json)
        .map_err(failure)
}

/// Renames a stage (members; audited). The stage key stays.
#[utoipa::path(patch, path = "/crm/pipelines/{slug}/stages/{key}", operation_id = "crm_stages_update", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("slug" = String, Path), ("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = RenameStageBody,
    responses((status = 200, description = "Pipeline", body = Pipeline, headers(("ETag" = String)))))]
pub(crate) async fn rename_stage(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path((slug, key)): Path<(String, String)>,
    Json(body): Json<RenameStageBody>,
) -> Result<Response, ApiError> {
    let s = s.in_project(project.0);
    let p = s
        .rename_stage_in(&cx, &slug, &key, body.0)
        .await
        .map_err(failure)?;
    Ok(ok(versioned(p.version, p.id.as_uuid(), p)))
}

/// The entity whose custom fields to list.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct FieldsQuery {
    /// `company`, `deal` or `person`; all when absent.
    entity: Option<FieldEntity>,
}

/// Lists custom field definitions.
#[utoipa::path(get, path = "/crm/fields", operation_id = "crm_fields_list", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), FieldsQuery),
    responses((status = 200, description = "Definitions", body = Vec<CustomFieldDefinition>)))]
pub(crate) async fn fields(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(q): Query<FieldsQuery>,
) -> Result<Json<Vec<CustomFieldDefinition>>, ApiError> {
    let s = s.in_project(project.0);
    s.list_fields(&cx, q.entity)
        .await
        .map(Json)
        .map_err(failure)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(list))
        .routes(routes!(get, update))
        .routes(routes!(preview_pricing))
        .routes(routes!(link_deals))
        .routes(routes!(stage_hints))
        .routes(routes!(rename_stage))
        .routes(routes!(fields))
}
