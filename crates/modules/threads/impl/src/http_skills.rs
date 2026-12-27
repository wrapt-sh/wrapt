//! Skills library REST handlers (ADR-0094 decision 12): members read, administrators write.
//! `PATCH` and `:restore` take `If-Match`; creates, imports and custom methods take
//! `Idempotency-Key`. The static segment `skills` wins over the `{key}` of a thread. The zip
//! import is a bounded JSON body (`zip_base64`): cookie-authenticated bodies are JSON only.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State, rejection::QueryRejection},
    http::StatusCode,
    response::Response,
};
use serde::Deserialize;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_http::{
    ApiError, Ctx, IdempotencyKey, IfMatch, IfNoneMatch, Json, Versioned, precondition,
};
use wrapt_threads_api::{
    CreateSkill, ImportSkill, Skill, SkillId, SkillSummary, SkillVersion, SkillVersionSummary,
    SkillsService, UpdateSkill,
};

use crate::http::{Valid, invalid_query, problem};
use crate::service::Service;

fn skills(state: &Service) -> Arc<dyn SkillsService> {
    Arc::new(state.clone())
}

fn versioned(skill: &Skill) -> Versioned<Skill> {
    Versioned::new(skill.version, skill.clone())
        .resource(skill.id.as_uuid())
        .varies_with_access()
}

fn ok(skill: &Skill) -> Response {
    versioned(skill).respond(&IfNoneMatch::default())
}

/// The query of `GET /api/v1/threads/skills`.
#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct SkillParams {
    /// `true` adds deleted library skills (administrators); `false` or absent lists live ones.
    deleted: Option<bool>,
}

/// Lists the built-in skills and the live library skills, by name.
#[utoipa::path(get, path = "/threads/skills", operation_id = "threads_skills_list", tag = "threads",
    params(SkillParams),
    responses((status = 200, description = "The skills", body = Vec<SkillSummary>)))]
pub(crate) async fn list(
    State(s): State<Service>,
    cx: Ctx,
    params: Result<Query<SkillParams>, QueryRejection>,
) -> Result<Json<Vec<SkillSummary>>, ApiError> {
    let Query(p) = params.map_err(|e| invalid_query("query", &e.body_text()))?;
    skills(&s)
        .list(&cx, p.deleted.unwrap_or(false))
        .await
        .map(Json)
        .map_err(problem)
}

/// Creates a library skill (administrators).
#[utoipa::path(post, path = "/threads/skills", operation_id = "threads_skill_create", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = CreateSkill,
    responses((status = 201, description = "The skill", body = Skill,
        headers(("Location" = String), ("ETag" = String)))))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<CreateSkill>>,
) -> Result<Response, ApiError> {
    let skill = skills(&s).create(&cx, body).await.map_err(problem)?;
    let location = format!("/api/v1/threads/skills/{}", skill.id.as_uuid());
    Ok(versioned(&skill).created(location))
}

/// Creates a library skill from a zip of a skill folder, sent as base64 in JSON (administrators).
#[utoipa::path(post, path = "/threads/skills:import", operation_id = "threads_skill_import", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = ImportSkill,
    responses((status = 201, description = "The skill", body = Skill,
        headers(("Location" = String), ("ETag" = String)))))]
pub(crate) async fn import(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<ImportSkill>>,
) -> Result<Response, ApiError> {
    let skill = skills(&s).import(&cx, body).await.map_err(problem)?;
    let location = format!("/api/v1/threads/skills/{}", skill.id.as_uuid());
    Ok(versioned(&skill).created(location))
}

/// Reads one library skill with the files of its latest version; members cannot see a deleted one.
#[utoipa::path(get, path = "/threads/skills/{id}", operation_id = "threads_skill_get", tag = "threads",
    params(("id" = Uuid, Path)),
    responses((status = 200, description = "The skill", body = Skill, headers(("ETag" = String)))))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    skills(&s)
        .get(&cx, SkillId::from_uuid(id))
        .await
        .map(|v| ok(&v))
        .map_err(problem)
}

/// Saves new files as the next version of a skill (administrators).
#[utoipa::path(patch, path = "/threads/skills/{id}", operation_id = "threads_skill_update", tag = "threads",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header),
        ("Idempotency-Key" = Option<String>, Header)),
    request_body = UpdateSkill,
    responses((status = 200, description = "The skill", body = Skill, headers(("ETag" = String)))))]
pub(crate) async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<UpdateSkill>>,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, None)?;
    skills(&s)
        .update(&cx, SkillId::from_uuid(id), body, pre.expected())
        .await
        .map(|v| ok(&v))
        .map_err(problem)
}

/// Deletes a skill softly; threads that pinned its versions keep working (administrators).
#[utoipa::path(delete, path = "/threads/skills/{id}", operation_id = "threads_skill_delete", tag = "threads",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header),
        ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Deleted")))]
pub(crate) async fn delete(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
    _key: IdempotencyKey,
) -> Result<StatusCode, ApiError> {
    let pre = precondition(&if_match, None)?;
    skills(&s)
        .delete(&cx, SkillId::from_uuid(id), pre.expected())
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// The history of a skill, newest first.
#[utoipa::path(get, path = "/threads/skills/{id}/versions", operation_id = "threads_skill_versions", tag = "threads",
    params(("id" = Uuid, Path)),
    responses((status = 200, description = "The versions", body = Vec<SkillVersionSummary>)))]
pub(crate) async fn versions(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<SkillVersionSummary>>, ApiError> {
    skills(&s)
        .versions(&cx, SkillId::from_uuid(id))
        .await
        .map(Json)
        .map_err(problem)
}

/// One version of a skill with its files.
#[utoipa::path(get, path = "/threads/skills/{id}/versions/{version}", operation_id = "threads_skill_version", tag = "threads",
    params(("id" = Uuid, Path), ("version" = i32, Path)),
    responses((status = 200, description = "The version", body = SkillVersion)))]
pub(crate) async fn version(
    State(s): State<Service>,
    cx: Ctx,
    Path((id, version)): Path<(Uuid, i32)>,
) -> Result<Json<SkillVersion>, ApiError> {
    skills(&s)
        .version(&cx, SkillId::from_uuid(id), version)
        .await
        .map(Json)
        .map_err(problem)
}

/// Saves the files of an old version as a new version (administrators).
#[utoipa::path(post, path = "/threads/skills/{id}/versions/{version}:restore", operation_id = "threads_skill_restore", tag = "threads",
    params(("id" = Uuid, Path), ("version" = i32, Path), ("If-Match" = Option<String>, Header),
        ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 200, description = "The skill", body = Skill, headers(("ETag" = String)))))]
pub(crate) async fn restore(
    State(s): State<Service>,
    cx: Ctx,
    Path((id, version)): Path<(Uuid, i32)>,
    if_match: IfMatch,
    _key: IdempotencyKey,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, None)?;
    skills(&s)
        .restore_version(&cx, SkillId::from_uuid(id), version, pre.expected())
        .await
        .map(|v| ok(&v))
        .map_err(problem)
}

pub(crate) fn add(api: wrapt_http::ApiRouter<Service>) -> wrapt_http::ApiRouter<Service> {
    api.routes(routes!(list, create))
        .routes(routes!(import))
        .routes(routes!(get, update, delete))
        .routes(routes!(versions))
        .routes(routes!(version))
        .routes(routes!(restore))
}
