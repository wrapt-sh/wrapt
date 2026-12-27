//! The admin template editor: `POST /campaigns/templates` and `PATCH`, `DELETE`
//! `/campaigns/templates/{id}`. The list stays in `campaigns.rs`, readable by everyone.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_campaigns_api::{
    CampaignTemplateEditable, CampaignTemplateInput, CampaignTemplatePatch, CampaignsService,
};
use wrapt_core::Version;
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, precondition};

use super::{body, ok, problem, versioned};
use crate::service::Service;

body!(CampaignTemplateInputBody, CampaignTemplateInput);
body!(CampaignTemplatePatchBody, CampaignTemplatePatch);

fn entity(
    t: CampaignTemplateEditable,
) -> Result<wrapt_http::Versioned<CampaignTemplateEditable>, ApiError> {
    let version = Version::try_from(i64::from(t.version))
        .map_err(|_| ApiError::from_code(wrapt_core::ErrorCode::Internal))?;
    let id = t.id;
    Ok(versioned(version, id, t))
}

/// Creates a custom template; administrators only. The text is configuration: it must not hold
/// personal data.
#[utoipa::path(post, path = "/campaigns/templates", operation_id = "campaigns_template_create", tag = "campaigns",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = CampaignTemplateInputBody,
    responses((status = 201, description = "Created template", body = CampaignTemplateEditable, headers(("Location" = String), ("ETag" = String)))))]
async fn create(
    State(s): State<Service>,
    cx: Ctx,
    wrapt_http::Json(body): wrapt_http::Json<CampaignTemplateInputBody>,
) -> Result<Response, ApiError> {
    let t = CampaignsService::create_template(&s, &cx, body.0)
        .await
        .map_err(problem)?;
    let location = format!("/api/v1/campaigns/templates/{}", t.id);
    Ok(entity(t)?.created(location))
}

/// Edits a template; administrators only. The type cannot change, and campaigns already made are
/// not touched.
#[utoipa::path(patch, path = "/campaigns/templates/{id}", operation_id = "campaigns_template_update", tag = "campaigns",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = CampaignTemplatePatchBody,
    responses((status = 200, description = "Updated template", body = CampaignTemplateEditable, headers(("ETag" = String)))))]
async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
    wrapt_http::Json(body): wrapt_http::Json<CampaignTemplatePatchBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let t = CampaignsService::update_template(&s, &cx, id, body.0, expected)
        .await
        .map_err(problem)?;
    Ok(ok(entity(t)?))
}

/// Deletes a custom template no campaign uses; administrators only. A built-in template answers
/// `409 campaigns.template_built_in`, one in use `409 campaigns.template_in_use`.
#[utoipa::path(delete, path = "/campaigns/templates/{id}", operation_id = "campaigns_template_delete", tag = "campaigns",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Deleted")))]
async fn delete(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    CampaignsService::delete_template(&s, &cx, id, expected)
        .await
        .map_err(problem)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(create))
        .routes(routes!(update, delete))
}
