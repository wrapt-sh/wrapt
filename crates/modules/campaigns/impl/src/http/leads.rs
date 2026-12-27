//! Leads, self-report aliases and the unmapped-answer queue.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use wrapt_campaigns_api::{
    Alias, CampaignsService, DismissAnswer, Lead, LeadsQuery, MapAnswer, NewAlias, NewLead,
    RetractLead, UnmappedAnswer,
};
use wrapt_core::page::Page;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};

use super::{body, problem};
use crate::service::Service;

body!(NewLeadBody, NewLead);
body!(RetractLeadBody, RetractLead);
body!(NewAliasBody, NewAlias);
body!(MapAnswerBody, MapAnswer);
body!(DismissAnswerBody, DismissAnswer);

/// The lead list of a campaign. Names need `dc:crm.pii`.
#[utoipa::path(get, path = "/campaigns/{key}/leads", operation_id = "campaigns_leads_list", tag = "campaigns",
    params(("key" = String, Path),
        ("basis" = Option<String>, Query, description = "Only this basis: code, self_reported, manual or crm_match."),
        ("model" = Option<String>, Query, description = "Only people this model credits to the campaign."),
        ("include_retracted" = Option<bool>, Query),
        ("cursor" = Option<String>, Query),
        ("limit" = Option<u32>, Query)),
    responses((status = 200, description = "A page of leads", body = Page<Lead>)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Query(query): Query<LeadsQuery>,
) -> Result<Json<Page<Lead>>, ApiError> {
    CampaignsService::leads(&s, &cx, &key, query)
        .await
        .map(Json)
        .map_err(problem)
}

/// Links a person to the campaign with evidence; an agent may, directly and logged.
#[utoipa::path(post, path = "/campaigns/{key}/leads", operation_id = "campaigns_leads_add", tag = "campaigns",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = NewLeadBody,
    responses((status = 201, description = "The linked lead", body = Lead)))]
async fn add(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<NewLeadBody>,
) -> Result<Response, ApiError> {
    let lead = CampaignsService::add_lead(&s, &cx, &key, body.0)
        .await
        .map_err(problem)?;
    Ok((StatusCode::CREATED, Json(lead)).into_response())
}

/// Retracts a link with a reason; retracting twice changes nothing.
#[utoipa::path(post, path = "/campaigns/{key}/leads:retract", operation_id = "campaigns_leads_retract", tag = "campaigns",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = RetractLeadBody,
    responses((status = 200, description = "The lead after the retraction", body = Lead)))]
async fn retract(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<RetractLeadBody>,
) -> Result<Json<Lead>, ApiError> {
    CampaignsService::retract_lead(&s, &cx, &key, body.0)
        .await
        .map(Json)
        .map_err(problem)
}

/// The self-report aliases of a campaign.
#[utoipa::path(get, path = "/campaigns/{key}/aliases", operation_id = "campaigns_aliases_list", tag = "campaigns",
    params(("key" = String, Path)),
    responses((status = 200, description = "Aliases", body = Vec<Alias>)))]
async fn aliases(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Vec<Alias>>, ApiError> {
    CampaignsService::aliases(&s, &cx, &key)
        .await
        .map(Json)
        .map_err(problem)
}

/// Adds an alias; the answer is normalised on write.
#[utoipa::path(post, path = "/campaigns/{key}/aliases", operation_id = "campaigns_aliases_add", tag = "campaigns",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = NewAliasBody,
    responses((status = 201, description = "The alias", body = Alias)))]
async fn add_alias(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<NewAliasBody>,
) -> Result<Response, ApiError> {
    let alias = CampaignsService::add_alias(&s, &cx, &key, body.0)
        .await
        .map_err(problem)?;
    Ok((StatusCode::CREATED, Json(alias)).into_response())
}

/// Removes an alias; an absent one is a no-op.
#[utoipa::path(delete, path = "/campaigns/{key}/aliases/{answer}", operation_id = "campaigns_aliases_remove", tag = "campaigns",
    params(("key" = String, Path), ("answer" = String, Path, description = "The normalised answer, URL-encoded."),
        ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Removed")))]
async fn remove_alias(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, answer)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    CampaignsService::remove_alias(&s, &cx, &key, &answer)
        .await
        .map_err(problem)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The answers that matched no alias or link code, most recent first. Needs `campaigns:write`.
#[utoipa::path(get, path = "/campaigns/unmapped-answers", operation_id = "campaigns_unmapped_list", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off.")),
    responses((status = 200, description = "Open answers", body = Vec<UnmappedAnswer>)))]
async fn unmapped(
    State(s): State<Service>,
    cx: Ctx,
    project: wrapt_http::ProjectParam,
) -> Result<Json<Vec<UnmappedAnswer>>, ApiError> {
    let s = s.in_project(project.0);
    CampaignsService::unmapped_answers(&s, &cx)
        .await
        .map(Json)
        .map_err(problem)
}

/// Maps a queued answer to a campaign as an alias and takes it off the queue.
#[utoipa::path(post, path = "/campaigns/unmapped-answers:map", operation_id = "campaigns_unmapped_map", tag = "campaigns",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = MapAnswerBody,
    responses((status = 200, description = "The new alias", body = Alias)))]
async fn map(
    State(s): State<Service>,
    cx: Ctx,
    Json(body): Json<MapAnswerBody>,
) -> Result<Json<Alias>, ApiError> {
    CampaignsService::map_unmapped(&s, &cx, body.0)
        .await
        .map(Json)
        .map_err(problem)
}

/// Dismisses a queued answer; it stays dismissed when it comes in again.
#[utoipa::path(post, path = "/campaigns/unmapped-answers:dismiss", operation_id = "campaigns_unmapped_dismiss", tag = "campaigns",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = DismissAnswerBody,
    responses((status = 204, description = "Dismissed")))]
async fn dismiss(
    State(s): State<Service>,
    cx: Ctx,
    Json(body): Json<DismissAnswerBody>,
) -> Result<Response, ApiError> {
    CampaignsService::dismiss_unmapped(&s, &cx, body.0)
        .await
        .map_err(problem)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(list, add))
        .routes(routes!(retract))
        .routes(routes!(aliases, add_alias))
        .routes(routes!(remove_alias))
        .routes(routes!(unmapped))
        .routes(routes!(map))
        .routes(routes!(dismiss))
}
