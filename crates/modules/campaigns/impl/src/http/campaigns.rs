//! Campaign collection, item, headline, template and UTM routes.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use wrapt_campaigns_api::{
    Campaign, CampaignPatch, CampaignTemplateEditable, CampaignsService, CreateCampaign, Headline,
    UtmRequest, UtmResult,
};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IfMatch, Json, ProjectParam, QueryBody, precondition,
    query::QueryResult,
};

use super::{Listed, body, ok, outcome, problem, versioned};
use crate::service::{Service, list};

body!(CreateCampaignBody, CreateCampaign);
body!(CampaignPatchBody, CampaignPatch);
body!(UtmBody, UtmRequest);

fn entity(c: Campaign) -> Response {
    ok(versioned(c.version, c.id.as_uuid(), c))
}

/// Lists the campaigns the caller can read with the text DSL.
#[utoipa::path(get, path = "/campaigns", operation_id = "campaigns_list", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` lists every project the caller can see."), ("q" = Option<String>, Query, description = "Text expression over key, name, type, status, owner, team, start, end, channels, slug, visibility and launched_at, for example `status:live owner:@me`."),
        ("sort" = Option<String>, Query, description = "Comma-separated fields; `-` means descending."),
        ("limit" = Option<u16>, Query, description = "1 to 200; default 50."),
        ("cursor" = Option<String>, Query),
        ("include_total" = Option<bool>, Query)),
    responses((status = 200, description = "A page of campaigns", body = QueryResult<Campaign>)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Listed(list_query): Listed,
) -> Result<Json<QueryResult<Campaign>>, ApiError> {
    let s = s.in_project(project.0);
    let request = list_query.into_request(list::campaigns())?;
    s.list_in(&cx, request).await.map(Json)
}

/// Runs a structured campaign query, flat or grouped (`group_by` status or type). A read.
#[utoipa::path(post, path = "/campaigns:query", operation_id = "campaigns_query", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` lists every project the caller can see.")), request_body = wrapt_core::query::QueryRequest,
    responses((status = 200, description = "A page of campaigns, or groups of them", body = QueryResult<Campaign>)))]
async fn query(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    QueryBody(request): QueryBody,
) -> Result<Json<QueryResult<Campaign>>, ApiError> {
    let s = s.in_project(project.0);
    s.list_in(&cx, request).await.map(Json)
}

/// Creates a draft campaign; everyone may. A template fills only the fields not sent.
#[utoipa::path(post, path = "/campaigns", operation_id = "campaigns_create", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("Idempotency-Key" = Option<String>, Header)),
    request_body = CreateCampaignBody,
    responses((status = 201, description = "Created campaign", body = Campaign, headers(("Location" = String), ("ETag" = String)))))]
async fn create(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Json(body): Json<CreateCampaignBody>,
) -> Result<Response, ApiError> {
    let s = s.in_project(project.0);
    let c = CampaignsService::create(&s, &cx, body.0)
        .await
        .map_err(problem)?;
    let location = format!("/api/v1/campaigns/{}", c.key);
    Ok(versioned(c.version, c.id.as_uuid(), c).created(location))
}

/// Reads one campaign by key (`MC-12`) or id.
#[utoipa::path(get, path = "/campaigns/{key}", operation_id = "campaigns_get", tag = "campaigns",
    params(("key" = String, Path)),
    responses((status = 200, description = "Campaign", body = Campaign, headers(("ETag" = String)))))]
async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let c = s.campaign(&cx, &key).await.map_err(problem)?;
    Ok(entity(c))
}

/// Merge patch. `type` changes only in draft; an agent's commitment edit is held for review.
#[utoipa::path(patch, path = "/campaigns/{key}", operation_id = "campaigns_update", tag = "campaigns",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = CampaignPatchBody,
    responses(
        (status = 200, description = "Updated campaign", body = Campaign, headers(("ETag" = String))),
        (status = 202, description = "An agent's change waits for review", body = super::Proposed),
    ))]
async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<CampaignPatchBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let done = s
        .update(&cx, &key, body.0, expected)
        .await
        .map_err(problem)?;
    Ok(outcome(done, entity))
}

/// Deletes a campaign; administrators only, never agents.
#[utoipa::path(delete, path = "/campaigns/{key}", operation_id = "campaigns_delete", tag = "campaigns",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Deleted")))]
async fn delete(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    CampaignsService::delete(&s, &cx, &key, expected)
        .await
        .map_err(problem)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The headline: goal and target, spend per currency, leads and cost per lead.
#[utoipa::path(get, path = "/campaigns/{key}:headline", operation_id = "campaigns_headline", tag = "campaigns",
    params(("key" = String, Path)),
    responses((status = 200, description = "Headline", body = Headline)))]
async fn headline(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Headline>, ApiError> {
    s.headline_in(&cx, &key)
        .await
        .map(Json)
        .map_err(|e| problem(e.into()))
}

/// The templates, the built-in one of a type first; any signed-in user may read them.
#[utoipa::path(get, path = "/campaigns/templates", operation_id = "campaigns_templates", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off.")),
    responses((status = 200, description = "Templates", body = Vec<CampaignTemplateEditable>)))]
async fn templates(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
) -> Result<Json<Vec<CampaignTemplateEditable>>, ApiError> {
    let s = s.in_project(project.0);
    s.templates(&cx).await.map(Json).map_err(problem)
}

/// The stateless UTM builder; `utm_campaign` defaults to the slug.
#[utoipa::path(post, path = "/campaigns:utm", operation_id = "campaigns_utm", tag = "campaigns",
    request_body = UtmBody,
    responses((status = 200, description = "The built address", body = UtmResult)))]
async fn utm(
    State(s): State<Service>,
    cx: Ctx,
    Json(body): Json<UtmBody>,
) -> Result<Json<UtmResult>, ApiError> {
    s.utm(&cx, body.0).await.map(Json).map_err(problem)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(list, create))
        .routes(routes!(query))
        .routes(routes!(utm))
        .routes(routes!(templates))
        .routes(routes!(get, update, delete))
        .routes(routes!(headline))
}
