//! Partners (PRD-12 CMP-FR-28 to 33): `GET|POST /campaigns/{key}/partners`, one partner with
//! `PATCH` and `DELETE`, the custom methods `:move`, `:recordAccess` and `:createLink`, and the
//! partner's feedback with `:toTask` and `:sendToProduct`. Agents write directly here except for
//! recording access and deleting, which answer `403 campaigns.agent_unsupported`.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_campaigns_api::{
    AccessInput, CampaignsService, FeedbackToTask, MoveStage, NewFeedback, NewPartner,
    NewPartnerLink, Partner, PartnerDetail, PartnerFeedback, PartnerLinkResult, PartnerPatch,
    PartnerQuery, PartnerStage, PartnersService,
};
use wrapt_core::page::{Cursor, Page};
use wrapt_core::{ErrorCode, Problem};
use wrapt_http::{
    ApiError, ApiRouter, Auth, Ctx, IdempotencyKey, IfMatch, Json, ResponseResources, precondition,
};

use super::{Empty, body, ok, problem, versioned_plain};
use crate::service::Service;

body!(PartnerCreateBody, NewPartner);
body!(PartnerPatchBody, PartnerPatch);
body!(PartnerMoveBody, MoveStage);
body!(PartnerAccessBody, AccessInput);
body!(PartnerNewLinkBody, NewPartnerLink);
body!(PartnerNewFeedbackBody, NewFeedback);
body!(PartnerToTaskBody, FeedbackToTask);

#[derive(Debug, Deserialize)]
struct ListParams {
    stage: Option<String>,
    limit: Option<u32>,
    cursor: Option<String>,
}

fn bad_query(detail: &str) -> ApiError {
    ApiError::new(Problem::new(ErrorCode::InvalidQuery).detail(detail.to_owned()))
}

/// The campaign a partner write belongs to. A partner is not a graph entity: the response
/// declares its campaign, so an identical retry replays to whoever may still see it.
async fn campaign_id(s: &Service, cx: &Ctx, key: &str) -> Result<Uuid, ApiError> {
    let campaign = s.campaign(cx, key).await.map_err(problem)?;
    Ok(campaign.id.as_uuid())
}

fn declared(mut response: Response, campaign: Uuid) -> Response {
    response
        .extensions_mut()
        .insert(ResponseResources(vec![campaign]));
    response
}

fn entity(p: Partner, campaign: Uuid) -> Response {
    ok(versioned_plain(p.version, p).resource(campaign))
}

/// The partners of a campaign, oldest first. `stage` narrows the list; the page is 100 long by
/// default and 200 at most.
#[utoipa::path(get, path = "/campaigns/{key}/partners", operation_id = "campaigns_partners_list", tag = "campaigns",
    params(("key" = String, Path),
        ("stage" = Option<String>, Query, description = "One stage: researching, contacted, replied, access_granted, review_published, followed_up or declined."),
        ("limit" = Option<u32>, Query, description = "1 to 200; default 100."),
        ("cursor" = Option<String>, Query)),
    responses((status = 200, description = "A page of partners", body = Page<Partner>)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Query(params): Query<ListParams>,
) -> Result<Json<Page<Partner>>, ApiError> {
    let stage = match params.stage.as_deref() {
        None => None,
        Some(v) => Some(
            v.parse::<PartnerStage>()
                .map_err(|_| bad_query("The parameter `stage` is not a partner stage."))?,
        ),
    };
    if params.limit.is_some_and(|n| !(1..=200).contains(&n)) {
        return Err(bad_query("The parameter `limit` is 1 to 200."));
    }
    let after = match params.cursor.as_deref() {
        None => None,
        Some(c) => Some(
            c.parse::<Uuid>()
                .map_err(|_| bad_query("The parameter `cursor` is not one this list gave."))?,
        ),
    };
    let page = s
        .list_partners(
            &cx,
            &key,
            PartnerQuery {
                stage,
                limit: params.limit,
                after,
            },
        )
        .await
        .map_err(problem)?;
    Ok(Json(Page::new(
        page.items,
        page.next.map(|id| Cursor::new(id.to_string())),
    )))
}

/// Adds a partner: an existing CRM person or a new one, once per campaign. Everyone who can edit
/// the campaign may; a retry with the same `Idempotency-Key` returns the first answer.
#[utoipa::path(post, path = "/campaigns/{key}/partners", operation_id = "campaigns_partners_create", tag = "campaigns",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = PartnerCreateBody,
    responses((status = 201, description = "Created partner", body = Partner, headers(("Location" = String), ("ETag" = String)))))]
async fn create(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Auth(who): Auth,
    IdempotencyKey(request_key): IdempotencyKey,
    Json(body): Json<PartnerCreateBody>,
) -> Result<Response, ApiError> {
    let mut input = body.0;
    // The key is the caller's own (ADR-0004): the CRM sees it only with the credential in front,
    // so two credentials with the same key never meet, and a body value is never trusted.
    input.request_key = request_key.map(|k| format!("{}:{k}", who.credential_id));
    let p = s.create_partner(&cx, &key, input).await.map_err(problem)?;
    let location = format!("/api/v1/campaigns/{key}/partners/{}", p.id);
    // A partner is not a graph entity: a replay is allowed to whoever may still see the campaign.
    let campaign = s.campaign(&cx, &key).await.map_err(problem)?;
    Ok(versioned_plain(p.version, p)
        .resource(campaign.id.as_uuid())
        .created(location))
}

/// One partner with its history, its feedback and the people its link brought.
#[utoipa::path(get, path = "/campaigns/{key}/partners/{id}", operation_id = "campaigns_partners_get", tag = "campaigns",
    params(("key" = String, Path), ("id" = Uuid, Path)),
    responses((status = 200, description = "Partner detail", body = PartnerDetail, headers(("ETag" = String)))))]
async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
) -> Result<Response, ApiError> {
    let d = s.partner(&cx, &key, id).await.map_err(problem)?;
    Ok(ok(versioned_plain(d.partner.version, d)))
}

/// Merge patch; `deliverables` is the whole list. An agent must send `If-Match`.
#[utoipa::path(patch, path = "/campaigns/{key}/partners/{id}", operation_id = "campaigns_partners_update", tag = "campaigns",
    params(("key" = String, Path), ("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = PartnerPatchBody,
    responses((status = 200, description = "Updated partner", body = Partner, headers(("ETag" = String)))))]
async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    if_match: IfMatch,
    Json(body): Json<PartnerPatchBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let p = s
        .update_partner(&cx, &key, id, body.0, expected)
        .await
        .map_err(problem)?;
    Ok(entity(p, campaign_id(&s, &cx, &key).await?))
}

/// Removes a partner; people only (an agent gets `403 campaigns.agent_unsupported`).
#[utoipa::path(delete, path = "/campaigns/{key}/partners/{id}", operation_id = "campaigns_partners_delete", tag = "campaigns",
    params(("key" = String, Path), ("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Deleted")))]
async fn delete(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
) -> Result<Response, ApiError> {
    s.delete_partner(&cx, &key, id).await.map_err(problem)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Moves a partner to a stage with an optional note for the history. `access_granted` is reached
/// by recording access, never by moving.
#[utoipa::path(post, path = "/campaigns/{key}/partners/{id}:move", operation_id = "campaigns_partners_move", tag = "campaigns",
    params(("key" = String, Path), ("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = PartnerMoveBody,
    responses((status = 200, description = "The moved partner", body = Partner, headers(("ETag" = String)))))]
async fn move_stage(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    if_match: IfMatch,
    Json(body): Json<PartnerMoveBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let p = s
        .move_partner(&cx, &key, id, body.0, expected)
        .await
        .map_err(problem)?;
    Ok(entity(p, campaign_id(&s, &cx, &key).await?))
}

/// Records the access a person granted by hand and moves the partner to `access_granted`;
/// people only.
#[utoipa::path(post, path = "/campaigns/{key}/partners/{id}:recordAccess", operation_id = "campaigns_partners_record_access", tag = "campaigns",
    params(("key" = String, Path), ("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = PartnerAccessBody,
    responses((status = 200, description = "The partner with its access", body = Partner, headers(("ETag" = String)))))]
async fn record_access(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    if_match: IfMatch,
    Json(body): Json<PartnerAccessBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let p = s
        .record_access(&cx, &key, id, body.0, expected)
        .await
        .map_err(problem)?;
    Ok(entity(p, campaign_id(&s, &cx, &key).await?))
}

/// Makes the partner's tracked link; one per partner. `warnings` lists soft problems of the
/// destination.
#[utoipa::path(post, path = "/campaigns/{key}/partners/{id}:createLink", operation_id = "campaigns_partners_create_link", tag = "campaigns",
    params(("key" = String, Path), ("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = PartnerNewLinkBody,
    responses((status = 200, description = "The partner, its link and warnings", body = PartnerLinkResult, headers(("ETag" = String)))))]
async fn create_link(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    Json(body): Json<PartnerNewLinkBody>,
) -> Result<Response, ApiError> {
    let r = s
        .create_partner_link(&cx, &key, id, body.0)
        .await
        .map_err(problem)?;
    let campaign = campaign_id(&s, &cx, &key).await?;
    Ok(ok(versioned_plain(r.partner.version, r).resource(campaign)))
}

/// Records a quote of the partner.
#[utoipa::path(post, path = "/campaigns/{key}/partners/{id}/feedback", operation_id = "campaigns_partner_feedback_create", tag = "campaigns",
    params(("key" = String, Path), ("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = PartnerNewFeedbackBody,
    responses((status = 201, description = "Created feedback", body = PartnerFeedback, headers(("Location" = String)))))]
async fn add_feedback(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    Json(body): Json<PartnerNewFeedbackBody>,
) -> Result<Response, ApiError> {
    let f = s
        .add_feedback(&cx, &key, id, body.0)
        .await
        .map_err(problem)?;
    let location = format!("/api/v1/campaigns/{key}/partners/{id}/feedback/{}", f.id);
    let mut response = declared(
        (StatusCode::CREATED, axum::Json(f)).into_response(),
        campaign_id(&s, &cx, &key).await?,
    );
    if let Ok(v) = axum::http::HeaderValue::from_str(&location) {
        response
            .headers_mut()
            .insert(axum::http::header::LOCATION, v);
    }
    Ok(response)
}

/// Removes a quote; people only.
#[utoipa::path(delete, path = "/campaigns/{key}/partners/{id}/feedback/{fid}", operation_id = "campaigns_partner_feedback_delete", tag = "campaigns",
    params(("key" = String, Path), ("id" = Uuid, Path), ("fid" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Deleted")))]
async fn delete_feedback(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id, fid)): Path<(String, Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    s.delete_feedback(&cx, &key, id, fid)
        .await
        .map_err(problem)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Makes a task of the campaign from a quote; asking again returns the first task.
#[utoipa::path(post, path = "/campaigns/{key}/partners/{id}/feedback/{fid}:toTask", operation_id = "campaigns_partner_feedback_to_task", tag = "campaigns",
    params(("key" = String, Path), ("id" = Uuid, Path), ("fid" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = PartnerToTaskBody,
    responses((status = 200, description = "The feedback with its task", body = PartnerFeedback)))]
async fn to_task(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id, fid)): Path<(String, Uuid, Uuid)>,
    Json(body): Json<PartnerToTaskBody>,
) -> Result<Response, ApiError> {
    let f = s
        .feedback_to_task(&cx, &key, id, fid, body.0)
        .await
        .map_err(problem)?;
    let campaign = campaign_id(&s, &cx, &key).await?;
    Ok(declared(axum::Json(f).into_response(), campaign))
}

/// Sends a quote to the product feedback space as a page attached to the campaign; asking again
/// returns the first page.
#[utoipa::path(post, path = "/campaigns/{key}/partners/{id}/feedback/{fid}:sendToProduct", operation_id = "campaigns_partner_feedback_send_to_product", tag = "campaigns",
    params(("key" = String, Path), ("id" = Uuid, Path), ("fid" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = Empty,
    responses((status = 200, description = "The feedback with its page", body = PartnerFeedback)))]
async fn send_to_product(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id, fid)): Path<(String, Uuid, Uuid)>,
    Json(Empty {}): Json<Empty>,
) -> Result<Response, ApiError> {
    let f = s
        .feedback_to_product(&cx, &key, id, fid)
        .await
        .map_err(problem)?;
    let campaign = campaign_id(&s, &cx, &key).await?;
    Ok(declared(axum::Json(f).into_response(), campaign))
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(list, create))
        .routes(routes!(get, update, delete))
        .routes(routes!(move_stage))
        .routes(routes!(record_access))
        .routes(routes!(create_link))
        .routes(routes!(add_feedback))
        .routes(routes!(delete_feedback))
        .routes(routes!(to_task))
        .routes(routes!(send_to_product))
}
