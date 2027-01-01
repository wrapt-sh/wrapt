//! Runner profile admin REST handlers (OS4b G4, ADR-0117 section 5, ADR-0004): administrators
//! only; setting the default and enabling a shared profile also need a recent sign-in. No `PUT`;
//! a patch honours `If-Match`; a secret is only ever a reference name.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use utoipa_axum::routes;
use wrapt_http::{
    ApiError, Ctx, IdempotencyKey, IfMatch, IfNoneMatch, Json, Versioned, precondition,
};
use wrapt_threads_api::{
    EnableRunner, ProjectRunnerDefault, RunnerDefault, RunnerInput, RunnerList, RunnerPatch,
    RunnerProfile, RunnerSecretNames, SetDefaultRunner, SetProjectDefaultRunner, SetRunnerSecret,
    ThreadsRunnerAdmin,
};

use crate::http::{Valid, problem};
use crate::service::Service;

fn admin(state: &Service) -> Arc<dyn ThreadsRunnerAdmin> {
    Arc::new(state.clone())
}

fn versioned(profile: &RunnerProfile) -> Versioned<RunnerProfile> {
    Versioned::new(profile.version, profile.clone())
}

fn ok(profile: &RunnerProfile) -> Response {
    versioned(profile).respond(&IfNoneMatch::default())
}

/// Every runner profile and the instance default. Administrators only.
#[utoipa::path(get, path = "/admin/runners", operation_id = "admin_runners_list", tag = "threads",
    responses((status = 200, description = "The profiles, by name", body = RunnerList)))]
pub(crate) async fn list(State(s): State<Service>, cx: Ctx) -> Result<Json<RunnerList>, ApiError> {
    admin(&s).list_runners(&cx).await.map(Json).map_err(problem)
}

/// Creates an explicit runner profile (administrators). Created disabled unless `enabled`;
/// `host` and sandbox-service kinds are `422 not available in this release`; a secret value is
/// `422`, only `env:NAME` or `file:NAME` references are taken.
#[utoipa::path(post, path = "/admin/runners", operation_id = "admin_runners_create", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = RunnerInput,
    responses((status = 201, description = "The profile", body = RunnerProfile,
        headers(("Location" = String), ("ETag" = String)))))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<RunnerInput>>,
) -> Result<Response, ApiError> {
    let profile = admin(&s).create_runner(&cx, body).await.map_err(problem)?;
    let location = format!("/api/v1/admin/runners/{}", profile.name);
    Ok(versioned(&profile).created(location))
}

/// One runner profile (administrators).
#[utoipa::path(get, path = "/admin/runners/{name}", operation_id = "admin_runners_get", tag = "threads",
    params(("name" = String, Path)),
    responses((status = 200, description = "The profile", body = RunnerProfile, headers(("ETag" = String)))))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(name): Path<String>,
) -> Result<Response, ApiError> {
    admin(&s)
        .get_runner(&cx, &name)
        .await
        .map(|p| ok(&p))
        .map_err(problem)
}

/// Changes a profile's config, reference names or `allowed_for` (administrators). A merge patch:
/// a `null` member removes the key. The settings that decide which backend the profile points at
/// cannot change while a sandbox is pinned to it (`409 runner_identity_changed`).
#[utoipa::path(patch, path = "/admin/runners/{name}", operation_id = "admin_runners_update", tag = "threads",
    params(("name" = String, Path), ("If-Match" = Option<String>, Header),
        ("Idempotency-Key" = Option<String>, Header)),
    request_body = RunnerPatch,
    responses((status = 200, description = "The profile", body = RunnerProfile, headers(("ETag" = String)))))]
pub(crate) async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(name): Path<String>,
    if_match: IfMatch,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<RunnerPatch>>,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, body.expected_version)?;
    admin(&s)
        .update_runner(&cx, &name, body, pre.expected())
        .await
        .map(|p| ok(&p))
        .map_err(problem)
}

/// Stops new starts on a profile (administrators); sandboxes already pinned to it keep being
/// served.
#[utoipa::path(post, path = "/admin/runners/{name}:disable", operation_id = "admin_runners_disable", tag = "threads",
    params(("name" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 200, description = "The profile", body = RunnerProfile, headers(("ETag" = String)))))]
pub(crate) async fn disable(
    State(s): State<Service>,
    cx: Ctx,
    Path(name): Path<String>,
    _key: IdempotencyKey,
) -> Result<Response, ApiError> {
    admin(&s)
        .disable_runner(&cx, &name)
        .await
        .map(|p| ok(&p))
        .map_err(problem)
}

/// Allows new starts on a profile (administrators). A recent sign-in is required (ending a drain included). A
/// `shared` profile also needs, on an instance with more than one person, `acknowledge: true`
/// (`409 acknowledgement_required` without it). The profile becomes the instance default while there
/// is none and nobody ever chose one; a chosen "none" stays, and a temporary runner never does.
#[utoipa::path(post, path = "/admin/runners/{name}:enable", operation_id = "admin_runners_enable", tag = "threads",
    params(("name" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = EnableRunner,
    responses((status = 200, description = "The profile", body = RunnerProfile, headers(("ETag" = String)))))]
pub(crate) async fn enable(
    State(s): State<Service>,
    cx: Ctx,
    Path(name): Path<String>,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<EnableRunner>>,
) -> Result<Response, ApiError> {
    admin(&s)
        .enable_runner(&cx, &name, body)
        .await
        .map(|p| ok(&p))
        .map_err(problem)
}

/// Stops new threads from choosing a profile (administrators, with a sign-in from the last 15
/// minutes; idempotent). Threads already pinned to it keep running and resume there.
/// `409 runner_not_enabled` for a disabled profile, `409 runner_retired` for an unpaired one.
#[utoipa::path(post, path = "/admin/runners/{name}:drain", operation_id = "admin_runners_drain", tag = "threads",
    params(("name" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 200, description = "The profile", body = RunnerProfile, headers(("ETag" = String)))))]
pub(crate) async fn drain(
    State(s): State<Service>,
    cx: Ctx,
    Path(name): Path<String>,
    _key: IdempotencyKey,
) -> Result<Response, ApiError> {
    admin(&s)
        .drain_runner(&cx, &name)
        .await
        .map(|p| ok(&p))
        .map_err(problem)
}

/// Unpairs a runner for good (administrators, with a sign-in from the last 15 minutes): it is
/// retired, its control-plane accounts are signed out and it can never serve a thread again.
/// `409 runner_managed` for the managed local runner (it has its own switch), `409 runner_in_use`
/// while threads run on it (drain it first). On an already unpaired runner it only retries a
/// sign-out that failed (idempotent).
#[utoipa::path(post, path = "/admin/runners/{name}:unpair", operation_id = "admin_runners_unpair", tag = "threads",
    params(("name" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 200, description = "The profile", body = RunnerProfile, headers(("ETag" = String)))))]
pub(crate) async fn unpair(
    State(s): State<Service>,
    cx: Ctx,
    Path(name): Path<String>,
    _key: IdempotencyKey,
) -> Result<Response, ApiError> {
    admin(&s)
        .unpair_runner(&cx, &name)
        .await
        .map(|p| ok(&p))
        .map_err(problem)
}

/// Sets the instance default runner (administrators, with a sign-in from the last 15 minutes).
/// `{"name": null}` stores an explicit "none": threads cannot start until one is chosen.
#[utoipa::path(post, path = "/admin/runners:setDefault", operation_id = "admin_runners_set_default", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = SetDefaultRunner,
    responses((status = 200, description = "The default now", body = RunnerDefault)))]
pub(crate) async fn set_default(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<SetDefaultRunner>>,
) -> Result<Json<RunnerDefault>, ApiError> {
    admin(&s)
        .set_default_runner(&cx, body)
        .await
        .map(Json)
        .map_err(problem)
}

/// Sets or removes a project's default runner (administrators).
#[utoipa::path(post, path = "/admin/runners:setProjectDefault", operation_id = "admin_runners_set_project_default", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = SetProjectDefaultRunner,
    responses((status = 200, description = "The project's default now", body = ProjectRunnerDefault)))]
pub(crate) async fn set_project_default(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<SetProjectDefaultRunner>>,
) -> Result<Json<ProjectRunnerDefault>, ApiError> {
    admin(&s)
        .set_project_default_runner(&cx, body)
        .await
        .map(Json)
        .map_err(problem)
}

/// Stores or rotates a secret a profile names as `store:{secret}` (administrators, with a
/// sign-in from the last 15 minutes). Write only: the value is never returned, listed, audited or
/// logged; `404` for an unknown profile.
#[utoipa::path(patch, path = "/admin/runners/{name}/secrets/{secret}", operation_id = "admin_runners_secret_set", tag = "threads",
    params(("name" = String, Path), ("secret" = String, Path),
        ("Idempotency-Key" = Option<String>, Header)),
    request_body(content((SetRunnerSecret = "application/merge-patch+json"), (SetRunnerSecret = "application/json"))),
    responses((status = 204, description = "Stored")))]
pub(crate) async fn secret_set(
    State(s): State<Service>,
    cx: Ctx,
    Path((name, secret)): Path<(String, String)>,
    Json(Valid(body)): Json<Valid<SetRunnerSecret>>,
) -> Result<StatusCode, ApiError> {
    admin(&s)
        .set_runner_secret(&cx, &name, &secret, body)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// Removes a secret of a profile (administrators, with a sign-in from the last 15 minutes); also
/// `204` when none was set.
#[utoipa::path(delete, path = "/admin/runners/{name}/secrets/{secret}", operation_id = "admin_runners_secret_delete", tag = "threads",
    params(("name" = String, Path), ("secret" = String, Path)),
    responses((status = 204, description = "Removed")))]
pub(crate) async fn secret_delete(
    State(s): State<Service>,
    cx: Ctx,
    Path((name, secret)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    admin(&s)
        .delete_runner_secret(&cx, &name, &secret)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// The names of the secrets set for a profile (administrators); never a value.
#[utoipa::path(get, path = "/admin/runners/{name}/secrets", operation_id = "admin_runners_secrets_list", tag = "threads",
    params(("name" = String, Path)),
    responses((status = 200, description = "The secret names, sorted", body = RunnerSecretNames)))]
pub(crate) async fn secrets_list(
    State(s): State<Service>,
    cx: Ctx,
    Path(name): Path<String>,
) -> Result<Json<RunnerSecretNames>, ApiError> {
    admin(&s)
        .list_runner_secrets(&cx, &name)
        .await
        .map(Json)
        .map_err(problem)
}

pub(crate) fn add(api: wrapt_http::ApiRouter<Service>) -> wrapt_http::ApiRouter<Service> {
    api.routes(routes!(list, create))
        .routes(routes!(get, update))
        .routes(routes!(secrets_list))
        .routes(routes!(secret_set, secret_delete))
        .routes(routes!(disable))
        .routes(routes!(enable))
        .routes(routes!(drain))
        .routes(routes!(unpair))
        .routes(routes!(set_default))
        .routes(routes!(set_project_default))
}
