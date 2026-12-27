//! Flag routes (plan D17): `/ab/flags`, rules per environment, the kill switch, archive and the
//! change history.

use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde::Deserialize;
use utoipa_axum::routes;
use wrapt_ab_api::{
    CreateFlag, Flag, FlagChange, FlagState, KillFlag, ListFlags, RestoreFlag, SetFlagRules,
    UpdateFlag,
};
use wrapt_core::page::Page;
use wrapt_core::{ErrorCode, Problem};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, Json, ProjectParam, precondition};

use super::{body, ok, problem, versioned};
use crate::service::Service;

body!(CreateFlagBody, CreateFlag);
body!(UpdateFlagBody, UpdateFlag);
body!(RulesBody, SetFlagRules);
body!(KillBody, KillFlag);
body!(RestoreBody, RestoreFlag);

#[derive(Debug, Deserialize)]
struct FlagsQuery {
    state: Option<String>,
    q: Option<String>,
}

fn entity(f: Flag) -> Response {
    ok(versioned(f.version, f.id.as_uuid(), f))
}

/// Lists flags, newest first.
#[utoipa::path(get, path = "/ab/flags", operation_id = "ab_flags_list", tag = "ab",
    params(
        ("state" = Option<String>, Query, description = "active or archived; both when absent."),
        ("q" = Option<String>, Query, description = "A substring of the key or description."),
        ("project" = Option<String>, Query, description = "The project (slug or id); `all` lists every project the caller reaches. Ignored while project isolation is off.")),
    responses((status = 200, description = "Flags with their environments", body = Page<Flag>)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(query): Query<FlagsQuery>,
) -> Result<Json<Page<Flag>>, ApiError> {
    let state = match query.state.as_deref() {
        None => None,
        Some(v) => Some(FlagState::parse(v).ok_or_else(|| {
            ApiError::new(
                Problem::new(ErrorCode::InvalidQuery)
                    .detail("The parameter `state` is active or archived.".to_owned()),
            )
        })?),
    };
    s.list_flags_impl(&cx, ListFlags { state, q: query.q }, project.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// Creates a flag.
#[utoipa::path(post, path = "/ab/flags", operation_id = "ab_flags_create", tag = "ab",
    params(("Idempotency-Key" = Option<String>, Header),
        ("project" = Option<String>, Query, description = "The project (slug or id); the caller's only project, or the first while isolation is off, when absent.")),
    request_body = CreateFlagBody,
    responses((status = 201, description = "The flag", body = Flag, headers(("Location" = String), ("ETag" = String)))))]
async fn create(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Json(body): Json<CreateFlagBody>,
) -> Result<Response, ApiError> {
    let f = s
        .create_flag_impl(&cx, body.0, project.as_deref())
        .await
        .map_err(problem)?;
    let location = format!("/api/v1/ab/flags/{}", f.key);
    Ok(versioned(f.version, f.id.as_uuid(), f).created(location))
}

/// Reads a flag by `FF-n`, slug or id.
#[utoipa::path(get, path = "/ab/flags/{key}", operation_id = "ab_flags_get", tag = "ab",
    params(("key" = String, Path)),
    responses((status = 200, description = "The flag", body = Flag, headers(("ETag" = String)))))]
async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    s.get_flag_dto(&cx, &key).await.map(entity).map_err(problem)
}

/// Merge patch; the default and browser visibility need the production flag-write permission.
#[utoipa::path(patch, path = "/ab/flags/{key}", operation_id = "ab_flags_update", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = UpdateFlagBody,
    responses((status = 200, description = "The flag", body = Flag, headers(("ETag" = String)))))]
async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<UpdateFlagBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.update_flag_impl(&cx, &key, body.0, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// Replaces the force and rollout rules of one environment, in order.
#[utoipa::path(patch, path = "/ab/flags/{key}/rules/{environment}", operation_id = "ab_flags_rules", tag = "ab",
    params(("key" = String, Path), ("environment" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = RulesBody,
    responses((status = 200, description = "The flag", body = Flag, headers(("ETag" = String)))))]
async fn rules(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, environment)): Path<(String, String)>,
    if_match: IfMatch,
    Json(body): Json<RulesBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.set_rules_impl(&cx, &key, &environment, body.0, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// Kills a flag in one environment and stops the experiments bound there. Reviewers and admins.
#[utoipa::path(post, path = "/ab/flags/{key}:kill", operation_id = "ab_flags_kill", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    request_body = KillBody,
    responses((status = 200, description = "The flag", body = Flag, headers(("ETag" = String)))))]
async fn kill(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<KillBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.kill_impl(&cx, &key, body.0, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// Clears the kill switch of one environment. Reviewers and admins.
#[utoipa::path(post, path = "/ab/flags/{key}:restore", operation_id = "ab_flags_restore", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    request_body = RestoreBody,
    responses((status = 200, description = "The flag", body = Flag, headers(("ETag" = String)))))]
async fn restore(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<RestoreBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.restore_impl(&cx, &key, body.0, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// Archives a flag no running experiment uses. The owner, reviewers and admins.
#[utoipa::path(post, path = "/ab/flags/{key}:archive", operation_id = "ab_flags_archive", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    responses((status = 200, description = "The archived flag", body = Flag, headers(("ETag" = String)))))]
async fn archive(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.archive_impl(&cx, &key, expected)
        .await
        .map(entity)
        .map_err(problem)
}

/// The audited changes of a flag, newest first.
#[utoipa::path(get, path = "/ab/flags/{key}/changes", operation_id = "ab_flags_changes", tag = "ab",
    params(("key" = String, Path)),
    responses((status = 200, description = "Before and after of each audited change", body = Vec<FlagChange>)))]
async fn changes(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Vec<FlagChange>>, ApiError> {
    s.changes_impl(&cx, &key).await.map(Json).map_err(problem)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(list, create))
        .routes(routes!(get, update))
        .routes(routes!(rules))
        .routes(routes!(kill))
        .routes(routes!(restore))
        .routes(routes!(archive))
        .routes(routes!(changes))
}
