//! Matching routes (CC4 D6, D9): `GET /crm/resolve`, company suggestions and match overrides.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_crm_api::{
    AddSuggestion, Company, MatchOverride, Resolution, SetMatchOverride, Suggestion,
};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json, ProjectParam};

use super::{body, failure};
use crate::service::Service;

body!(AddSuggestionBody, AddSuggestion);
body!(SetOverrideBody, SetMatchOverride);

/// Exactly one of `domain` and `email`; an email needs `dc:crm.pii`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResolveParams {
    /// The project (ADR-0112), read by the `project` extractor.
    #[param(ignore)]
    #[allow(dead_code)]
    project: Option<String>,
    /// A domain or website to look up.
    domain: Option<String>,
    /// An email address to look up (`dc:crm.pii`).
    email: Option<String>,
}

/// Which company and person an address or a domain belongs to, with the rule that decided.
#[utoipa::path(get, path = "/crm/resolve", operation_id = "crm_resolve", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ResolveParams),
    responses((status = 200, description = "Resolution", body = Resolution)))]
async fn resolve(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(p): Query<ResolveParams>,
) -> Result<Json<Resolution>, ApiError> {
    let s = s.in_project(project.0);
    s.resolve_rest(&cx, p.email.as_deref(), p.domain.as_deref())
        .await
        .map(Json)
        .map_err(failure)
}

/// The company suggestions waiting for the caller (administrators see all).
#[utoipa::path(get, path = "/crm/suggestions", operation_id = "crm_suggestions_list", tag = "crm",
    responses((status = 200, description = "Open suggestions", body = Vec<Suggestion>)))]
async fn suggestions_list(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<Vec<Suggestion>>, ApiError> {
    s.enabled(&cx).map_err(super::problem)?;
    s.list_suggestions(&cx).await.map(Json).map_err(failure)
}

/// Creates the company for a suggested domain, the people met there, and optionally its Inbound
/// deal; resolves the Inbox item.
#[utoipa::path(post, path = "/crm/suggestions/{domain}:add", operation_id = "crm_suggestions_add", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("domain" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = AddSuggestionBody,
    responses((status = 201, description = "Created company", body = Company)))]
async fn suggestions_add(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(domain): Path<String>,
    Json(body): Json<AddSuggestionBody>,
) -> Result<(StatusCode, Json<Company>), ApiError> {
    let s = s.in_project(project.0);
    s.enabled(&cx).map_err(super::problem)?;
    s.add_suggestion_in(&cx, &domain, body.0)
        .await
        .map(|c| (StatusCode::CREATED, Json(c)))
        .map_err(failure)
}

/// Ignores a suggested domain for good and resolves the Inbox item.
#[utoipa::path(post, path = "/crm/suggestions/{domain}:ignore", operation_id = "crm_suggestions_ignore", tag = "crm",
    params(("domain" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Ignored")))]
async fn suggestions_ignore(
    State(s): State<Service>,
    cx: Ctx,
    Path(domain): Path<String>,
) -> Result<StatusCode, ApiError> {
    s.enabled(&cx).map_err(super::problem)?;
    s.ignore_suggestion_in(&cx, &domain)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(failure)
}

/// Makes a matching decision by hand; it is never reverted automatically. Not for agents.
#[utoipa::path(post, path = "/crm/match-overrides", operation_id = "crm_overrides_set", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("Idempotency-Key" = Option<String>, Header)),
    request_body = SetOverrideBody,
    responses((status = 201, description = "Override", body = MatchOverride)))]
async fn overrides_set(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Json(body): Json<SetOverrideBody>,
) -> Result<(StatusCode, Json<MatchOverride>), ApiError> {
    let s = s.in_project(project.0);
    s.enabled(&cx).map_err(super::problem)?;
    s.set_override_in(&cx, body.0)
        .await
        .map(|o| (StatusCode::CREATED, Json(o)))
        .map_err(failure)
}

/// Removes an override.
#[utoipa::path(delete, path = "/crm/match-overrides/{id}", operation_id = "crm_overrides_remove", tag = "crm",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Removed")))]
async fn overrides_remove(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    s.enabled(&cx).map_err(super::problem)?;
    s.remove_override_in(&cx, id)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(failure)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(resolve))
        .routes(routes!(suggestions_list))
        .routes(routes!(suggestions_add))
        .routes(routes!(suggestions_ignore))
        .routes(routes!(overrides_set))
        .routes(routes!(overrides_remove))
}
