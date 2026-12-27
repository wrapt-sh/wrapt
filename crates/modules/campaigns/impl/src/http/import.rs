//! The ad-spend import (CM6a, plan D12): `GET /campaigns/import/accounts`,
//! `PATCH /campaigns/import/accounts/{id}`, `POST /campaigns/import/accounts/{id}:resync`,
//! `GET /campaigns/import/objects`, `PATCH /campaigns/import/objects/{id}`,
//! `GET /campaigns/import/runs` and `GET /campaigns/import/unattributed`. People only: an agent
//! gets `403 campaigns.agent_unsupported` on every route. No answer carries a token or secret.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_campaigns_api::{
    AdAccount, AdAccountList, AdAccountPatch, AdConnectorList, AdImportRun, AdImportRunList,
    AdObject, AdObjectList, AdObjectPatch, AdResync, AdUnattributedList, CampaignImport,
    CampaignsError,
};
use wrapt_core::FieldError;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json, ProjectParam};

use super::{body, problem};
use crate::service::{Failure, Service};

body!(AdAccountPatchBody, AdAccountPatch);
body!(AdResyncBody, AdResync);
body!(AdObjectPatchBody, AdObjectPatch);

fn failed(f: Failure) -> ApiError {
    problem(CampaignsError::from(f))
}

#[derive(Debug, Deserialize)]
struct ObjectsQuery {
    state: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RunsQuery {
    account: Option<String>,
}

/// The ad accounts of the project, with their status. Administrators switch them on.
#[utoipa::path(get, path = "/campaigns/import/accounts", operation_id = "campaigns_import_accounts_list", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` reads every project the caller can see.")),
    responses((status = 200, description = "The accounts", body = AdAccountList)))]
async fn accounts(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
) -> Result<Json<AdAccountList>, ApiError> {
    s.in_project(project.0)
        .import_accounts_in(&cx)
        .await
        .map(Json)
        .map_err(failed)
}

/// Switches an account on or off; administrators only. Switching on starts the backfill from the
/// optional `backfill_from`; an account in another currency than the project's answers
/// `blocked_currency`.
#[utoipa::path(patch, path = "/campaigns/import/accounts/{id}", operation_id = "campaigns_import_accounts_update", tag = "campaigns",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = AdAccountPatchBody,
    responses((status = 200, description = "The account", body = AdAccount)))]
async fn patch_account(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    Json(body): Json<AdAccountPatchBody>,
) -> Result<Json<AdAccount>, ApiError> {
    s.import_patch_account_in(&cx, id, body.0)
        .await
        .map(Json)
        .map_err(failed)
}

/// Requests a re-read of a window of an active account (default: the last 90 days up to
/// yesterday). An administrator, or the owner of a campaign mapped to the account's objects.
/// Answers `202` with the requested run; `409 campaigns.import_run_open` while one is open.
#[utoipa::path(post, path = "/campaigns/import/accounts/{id}:resync", operation_id = "campaigns_import_accounts_resync", tag = "campaigns",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = AdResyncBody,
    responses((status = 202, description = "The requested run", body = AdImportRun)))]
async fn resync(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    Json(body): Json<AdResyncBody>,
) -> Result<Response, ApiError> {
    let run = s.import_resync_in(&cx, id, body.0).await.map_err(failed)?;
    Ok((StatusCode::ACCEPTED, axum::Json(run)).into_response())
}

/// The mapping queue: ad objects by state (`queue` by default: unmapped and ambiguous; also
/// `all`, `unmapped`, `ambiguous`, `mapped`, `ignored`), biggest 30-day spend first.
#[utoipa::path(get, path = "/campaigns/import/objects", operation_id = "campaigns_import_objects_list", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` reads every project the caller can see."),
        ("state" = Option<String>, Query, description = "`queue` (default), `all`, `unmapped`, `ambiguous`, `mapped` or `ignored`.")),
    responses((status = 200, description = "The objects", body = AdObjectList)))]
async fn objects(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(q): Query<ObjectsQuery>,
) -> Result<Json<AdObjectList>, ApiError> {
    s.in_project(project.0)
        .import_objects_in(&cx, q.state)
        .await
        .map(Json)
        .map_err(failed)
}

/// Maps an ad object to a campaign (`campaign: "MC-7"`), clears its mapping (`campaign: null`),
/// ignores it (`ignored: true` with `ignore_reason`) or takes it back (`ignored: false`). Needs
/// edit rights on every campaign it touches; a closed campaign answers `409 campaigns.closed`.
#[utoipa::path(patch, path = "/campaigns/import/objects/{id}", operation_id = "campaigns_import_objects_update", tag = "campaigns",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = AdObjectPatchBody,
    responses((status = 200, description = "The object", body = AdObject)))]
async fn patch_object(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    Json(body): Json<AdObjectPatchBody>,
) -> Result<Json<AdObject>, ApiError> {
    s.import_patch_object_in(&cx, id, body.0)
        .await
        .map(Json)
        .map_err(failed)
}

/// The newest import runs, optionally of one account.
#[utoipa::path(get, path = "/campaigns/import/runs", operation_id = "campaigns_import_runs_list", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` reads every project the caller can see."),
        ("account" = Option<Uuid>, Query, description = "Only the runs of this ad account.")),
    responses((status = 200, description = "The runs", body = AdImportRunList)))]
async fn runs(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(q): Query<RunsQuery>,
) -> Result<Json<AdImportRunList>, ApiError> {
    let account = match q.account.as_deref() {
        None => None,
        Some(a) => Some(Uuid::parse_str(a).map_err(|_| {
            problem(CampaignsError::Invalid(vec![FieldError::new(
                "/account",
                "invalid_value",
                "The account is an id.",
            )]))
        })?),
    };
    s.in_project(project.0)
        .import_runs_in(&cx, account)
        .await
        .map(Json)
        .map_err(failed)
}

/// Imported spend that no campaign owns, per platform, month and currency.
#[utoipa::path(get, path = "/campaigns/import/unattributed", operation_id = "campaigns_import_unattributed_list", tag = "campaigns",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` reads every project the caller can see.")),
    responses((status = 200, description = "The unattributed spend", body = AdUnattributedList)))]
async fn unattributed(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
) -> Result<Json<AdUnattributedList>, ApiError> {
    s.in_project(project.0)
        .import_unattributed_in(&cx)
        .await
        .map(Json)
        .map_err(failed)
}

/// What the ad import contributes to one campaign: imported spend, impressions and clicks per
/// platform with the day the import is complete through, platform-reported reach per object
/// (never summed) and hand entries that fall on imported days. Empty lists when nothing was
/// imported. People only.
#[utoipa::path(get, path = "/campaigns/{key}/import", operation_id = "campaigns_import_summary", tag = "campaigns",
    params(("key" = String, Path, description = "The campaign key, `MC-n`.")),
    responses((status = 200, description = "The campaign's import summary", body = CampaignImport)))]
async fn summary(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<CampaignImport>, ApiError> {
    s.import_summary_in(&cx, &key)
        .await
        .map(Json)
        .map_err(failed)
}

/// The ad connectors of this server: whether each is installed (its plugin is active) and
/// connected (an organization connection exists). People only; an unbound catalog answers an
/// empty list.
#[utoipa::path(get, path = "/campaigns/import/connectors", operation_id = "campaigns_import_connectors_list", tag = "campaigns",
    responses((status = 200, description = "The ad connectors", body = AdConnectorList)))]
async fn connectors(State(s): State<Service>, cx: Ctx) -> Result<Json<AdConnectorList>, ApiError> {
    s.import_connectors_in(&cx).await.map(Json).map_err(failed)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(accounts))
        .routes(routes!(patch_account))
        .routes(routes!(resync))
        .routes(routes!(objects))
        .routes(routes!(patch_object))
        .routes(routes!(runs))
        .routes(routes!(unattributed))
        .routes(routes!(connectors))
        .routes(routes!(summary))
}
