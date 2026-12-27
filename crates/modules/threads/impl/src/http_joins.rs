//! The address routes of a join (OV4d2, ADR-0004): administrators only;
//! setting an address also needs a sign-in from the last 15 minutes. The path style follows
//! `http_servers.rs` (`{id}:destroy`).

use std::sync::Arc;

use axum::extract::{Path, State};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_http::{ApiError, Ctx, IdempotencyKey, Json};
use wrapt_threads_api::{RunnerJoin, SetJoinAddress, ThreadsRunnerJoins};

use crate::http::{Valid, problem};
use crate::service::Service;

fn joins(state: &Service) -> Arc<dyn ThreadsRunnerJoins> {
    Arc::new(state.clone())
}

/// Sets or replaces the address Wrapt dials for a server that waits for it (administrators, with
/// a sign-in from the last 15 minutes): an AWS stack's `PublicIp` or a Kubernetes load balancer's
/// address, `host[:port]` with port 8097 when none. Only a join token that is unused and
/// unexpired, and that belongs to Kubernetes or to an AWS server: `404 not_found` for an unknown
/// token or one that is not a join token, `409 conflict` for a used or expired token and for a
/// DigitalOcean server (Wrapt reads that address itself), `422 validation_failed` for the
/// address. Setting it again replaces it and the state goes back to `waiting`.
#[utoipa::path(post, path = "/admin/runner-pairing-tokens/{id}:address", operation_id = "admin_runner_pairing_tokens_address", tag = "threads",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = SetJoinAddress,
    responses((status = 200, description = "The join", body = RunnerJoin)))]
pub(crate) async fn address(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Path(id): Path<Uuid>,
    Json(Valid(body)): Json<Valid<SetJoinAddress>>,
) -> Result<Json<RunnerJoin>, ApiError> {
    joins(&s)
        .set_join_address(&cx, id, body)
        .await
        .map(Json)
        .map_err(problem)
}

/// The address Wrapt dials for a one-time token and how the join goes (administrators): the
/// dialog polls it. `404 not_found` for an unknown token or one that is not a join token.
#[utoipa::path(get, path = "/admin/runner-pairing-tokens/{id}/join", operation_id = "admin_runner_pairing_tokens_join", tag = "threads",
    params(("id" = Uuid, Path)),
    responses((status = 200, description = "The join", body = RunnerJoin)))]
pub(crate) async fn join(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<RunnerJoin>, ApiError> {
    joins(&s).get_join(&cx, id).await.map(Json).map_err(problem)
}

pub(crate) fn add(api: wrapt_http::ApiRouter<Service>) -> wrapt_http::ApiRouter<Service> {
    api.routes(routes!(address)).routes(routes!(join))
}
