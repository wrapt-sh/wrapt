//! Cloud server admin REST handlers (OV4d, plan D9, ADR-0004): administrators only; creating
//! also needs a recent sign-in. The routes live under `/admin/runner-servers`, outside
//! `/admin/runners/...`, because `runner-servers` is a valid profile name that
//! `/admin/runners/{name}` keeps serving.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_http::{ApiError, Ctx, IdempotencyKey, Json};
use wrapt_threads_api::{
    CreateRunnerServer, DestroyRunnerServer, DigitalOceanChoices, RunnerServer, RunnerServerList,
    RunnerServerOptions, ServerDestroyCheck, ServerState, ThreadsRunnerServers,
};

use crate::http::{Valid, problem};
use crate::service::{Service, invalid};

fn servers(state: &Service) -> Arc<dyn ThreadsRunnerServers> {
    Arc::new(state.clone())
}

/// The choices in "Add a machine" with whether each can be used now and why not, and the
/// DigitalOcean accounts the caller may use: the company's, and the caller's own, never another
/// admin's (administrators).
#[utoipa::path(get, path = "/admin/runner-servers/options", operation_id = "admin_runner_servers_options", tag = "threads",
    responses((status = 200, description = "The choices", body = RunnerServerOptions)))]
pub(crate) async fn options(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<RunnerServerOptions>, ApiError> {
    servers(&s)
        .server_options(&cx)
        .await
        .map(Json)
        .map_err(problem)
}

/// The query of `GET /api/v1/admin/runner-servers/digitalocean/choices`.
#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ChoicesQuery {
    /// The DigitalOcean account (a connection id).
    connection: Option<Uuid>,
}

/// The regions and sizes the account offers: sizes with at least 2 vCPUs and 4 GB and their
/// prices (administrators). `403 cloud_connection_not_yours` for another person's own account.
#[utoipa::path(get, path = "/admin/runner-servers/digitalocean/choices", operation_id = "admin_runner_servers_digitalocean_choices", tag = "threads",
    params(ChoicesQuery),
    responses((status = 200, description = "The regions and sizes", body = DigitalOceanChoices)))]
pub(crate) async fn digitalocean_choices(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<ChoicesQuery>,
) -> Result<Json<DigitalOceanChoices>, ApiError> {
    let Some(connection) = q.connection else {
        return Err(problem(invalid(
            "/connection",
            "Choose the DigitalOcean account to use.",
        )));
    };
    servers(&s)
        .digitalocean_choices(&cx, connection)
        .await
        .map(Json)
        .map_err(problem)
}

/// Creates a server (administrators, with a sign-in from the last 15 minutes). The server is
/// recorded and its name reserved before the provider is called; its user data carries a
/// one-time pairing token, so the droplet installs the runner and pairs, and an admin confirms
/// its fingerprint. `201` once the provider accepted it; `202` while the provider has not
/// answered (the server is `requested` and settles by itself). `409 conflict` for a name that is
/// taken or reserved, `422 cloud_refused` with the provider's own message,
/// `403 cloud_connection_not_yours`, `409 cloud_reauth_needed`, `409 cloud_connection_missing`,
/// `409 stable_address_needed`, `503 cloud_unavailable`. For AWS (`provider: "aws"`, a region and
/// an `instance_type`) nothing is called: the answer is `201` with `aws_link`, a filled-in
/// CloudFormation quick-create link for the admin to open. The link holds the one-time pairing
/// token, so that answer is `Cache-Control: no-store` and is not kept by the idempotency layer (a
/// retry with the same key answers `409` without it).
#[utoipa::path(post, path = "/admin/runner-servers", operation_id = "admin_runner_servers_create", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = CreateRunnerServer,
    responses(
        (status = 201, description = "The server", body = RunnerServer),
        (status = 202, description = "Recorded; the provider has not answered yet", body = RunnerServer),
        (status = 409, description = "A retry with the same Idempotency-Key of an AWS creation: the original completed and its link is never kept, so the response is not replayed (ADR-0004)",
            body = wrapt_core::Problem, content_type = "application/problem+json")))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<CreateRunnerServer>>,
) -> Result<Response, ApiError> {
    let server = servers(&s)
        .create_server(&cx, body)
        .await
        .map_err(problem)?;
    // An AWS server carries its quick-create link, which holds the one-time token: shown once.
    let link = server.aws_link.is_some();
    let status = if server.state == ServerState::Requested && !link {
        StatusCode::ACCEPTED
    } else {
        StatusCode::CREATED
    };
    let mut response = (status, Json(server)).into_response();
    if link {
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response.extensions_mut().insert(OmitStoredBody);
    }
    Ok(response)
}

/// The servers: the ones not destroyed or released first, then the 50 most recent others
/// (administrators).
#[utoipa::path(get, path = "/admin/runner-servers", operation_id = "admin_runner_servers_list", tag = "threads",
    responses((status = 200, description = "The servers", body = RunnerServerList)))]
pub(crate) async fn list(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<RunnerServerList>, ApiError> {
    servers(&s)
        .list_servers(&cx)
        .await
        .map(Json)
        .map_err(problem)
}

/// One server (administrators).
#[utoipa::path(get, path = "/admin/runner-servers/{id}", operation_id = "admin_runner_servers_get", tag = "threads",
    params(("id" = Uuid, Path)),
    responses((status = 200, description = "The server", body = RunnerServer)))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<RunnerServer>, ApiError> {
    servers(&s)
        .get_server(&cx, id)
        .await
        .map(Json)
        .map_err(problem)
}

/// What remains on the profiles the server serves, and whether it can be destroyed
/// (administrators). Threads the caller may not open are counted by kind, with no key, title or
/// owner, and still block destroying.
#[utoipa::path(get, path = "/admin/runner-servers/{id}/destroy-check", operation_id = "admin_runner_servers_destroy_check", tag = "threads",
    params(("id" = Uuid, Path)),
    responses((status = 200, description = "What remains", body = ServerDestroyCheck)))]
pub(crate) async fn destroy_check(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<ServerDestroyCheck>, ApiError> {
    servers(&s)
        .destroy_check(&cx, id)
        .await
        .map(Json)
        .map_err(problem)
}

/// Releases the kept workspaces and snapshots of finished threads on the server's profiles
/// (administrators, with a sign-in from the last 15 minutes). Only threads the caller may open
/// and that are not under legal hold; running and paused threads are never touched. Answers
/// the new check.
#[utoipa::path(post, path = "/admin/runner-servers/{id}:purge", operation_id = "admin_runner_servers_purge", tag = "threads",
    params(("id" = Uuid, Path)),
    responses((status = 200, description = "What remains now", body = ServerDestroyCheck)))]
pub(crate) async fn purge(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<ServerDestroyCheck>, ApiError> {
    servers(&s)
        .purge_server(&cx, id)
        .await
        .map(Json)
        .map_err(problem)
}

/// Destroys the server when nothing remains on it (administrators, with a sign-in from the last
/// 15 minutes): every profile it serves is retired and kept, then the server is deleted at the
/// provider (`provider`, with the account it was created with) or left to the admin (`manual`,
/// always for AWS). `409 server_in_use` carries the check; `403 cloud_connection_not_yours`,
/// `409 cloud_reauth_needed` and `409 cloud_connection_missing` change nothing. A delete the
/// provider did not accept leaves the server `destroying`, and Wrapt keeps trying. Repeating the
/// request is harmless.
#[utoipa::path(post, path = "/admin/runner-servers/{id}:destroy", operation_id = "admin_runner_servers_destroy", tag = "threads",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = DestroyRunnerServer,
    responses((status = 200, description = "The server", body = RunnerServer)))]
pub(crate) async fn destroy(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Path(id): Path<Uuid>,
    Json(Valid(body)): Json<Valid<DestroyRunnerServer>>,
) -> Result<Json<RunnerServer>, ApiError> {
    servers(&s)
        .destroy_server(&cx, id, body)
        .await
        .map(Json)
        .map_err(problem)
}

pub(crate) fn add(api: wrapt_http::ApiRouter<Service>) -> wrapt_http::ApiRouter<Service> {
    api.routes(routes!(options))
        .routes(routes!(digitalocean_choices))
        .routes(routes!(create, list))
        .routes(routes!(get))
        .routes(routes!(destroy_check))
        .routes(routes!(purge))
        .routes(routes!(destroy))
}
