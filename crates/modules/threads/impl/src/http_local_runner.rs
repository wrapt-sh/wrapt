//! The managed local runner's admin routes (OV2 F3, ADR-0123 section 3): their own namespace, so
//! `/admin/runners/{name}` keeps working for every profile name. Administrators only; a member
//! sees no such route (404); enable and disable need a session with a recent sign-in.

use axum::extract::State;
use axum::http::StatusCode;
use utoipa_axum::routes;
use wrapt_http::{ApiError, Ctx, IdempotencyKey, Json};
use wrapt_threads_api::{EnableLocalRunner, LocalRunnerAdminView, LocalRunnerState};

use crate::http::{Valid, problem};
use crate::runner::local::LocalFailure;
use crate::service::Service;

fn failure(f: LocalFailure) -> ApiError {
    match f {
        LocalFailure::Threads(e) => problem(e),
        LocalFailure::Refused(reasons) => {
            let first = reasons.first().cloned();
            let detail = first.as_ref().map_or_else(
                || "The local runner was refused.".to_owned(),
                |r| r.message.clone(),
            );
            let api = ApiError::from_code(wrapt_core::ErrorCode::Conflict).with_detail(detail);
            let api = match first {
                Some(r) => api.with_extension(wrapt_threads_api::REASON_EXTENSION, r.code),
                None => api,
            };
            api.with_extension(
                "reasons",
                serde_json::to_value(&reasons).unwrap_or(serde_json::Value::Null),
            )
        }
    }
}

/// Whether the managed local runner can be switched on here, whether it is, and where it is.
/// `reasons` carries the stable code of every rule and doctor check that refuses. Administrators
/// only (a member gets 404).
#[utoipa::path(get, path = "/admin/local-runner", operation_id = "admin_local_runner_get", tag = "threads",
    responses((status = 200, description = "The managed local runner", body = LocalRunnerAdminView)))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<LocalRunnerAdminView>, ApiError> {
    s.local_runner_get(&cx).await.map(Json).map_err(failure)
}

/// Switches the managed local runner on: agents then run on this computer as the account this
/// server runs as. Needs `acknowledge: true` and a sign-in from the last 15 minutes; refused with
/// `409` and every `reasons[]` code when a rule or the doctor refuses, and then nothing is
/// written. Enabling twice does nothing.
#[utoipa::path(post, path = "/admin/local-runner:enable", operation_id = "admin_local_runner_enable", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = EnableLocalRunner,
    responses((status = 200, description = "The managed local runner, with `default_set`", body = LocalRunnerAdminView)))]
pub(crate) async fn enable(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<EnableLocalRunner>>,
) -> Result<Json<LocalRunnerAdminView>, ApiError> {
    s.local_runner_enable(&cx, body.acknowledge)
        .await
        .map(Json)
        .map_err(failure)
}

/// Asks for the managed local runner to be switched off. The profile stops taking starts and the
/// answer is `202` with `state: stopping` at once; the process that holds the runner then stops
/// the sandboxes, drains them (up to a minute), stops the controller and only then turns the
/// setting off. Poll `GET /admin/local-runner` until `enabled` is false. Asking again while it
/// stops answers `202` too; asking when it is off answers `200`. Needs a sign-in from the last
/// 15 minutes.
#[utoipa::path(post, path = "/admin/local-runner:disable", operation_id = "admin_local_runner_disable", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header)),
    responses(
        (status = 202, description = "The disable is requested; the runner is stopping", body = LocalRunnerAdminView),
        (status = 200, description = "The runner was already off", body = LocalRunnerAdminView),
    ))]
pub(crate) async fn disable(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
) -> Result<(StatusCode, Json<LocalRunnerAdminView>), ApiError> {
    let view = s.local_runner_disable(&cx).await.map_err(failure)?;
    let status = if view.state == LocalRunnerState::Off {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((status, Json(view)))
}

pub(crate) fn add(api: wrapt_http::ApiRouter<Service>) -> wrapt_http::ApiRouter<Service> {
    api.routes(routes!(get))
        .routes(routes!(enable))
        .routes(routes!(disable))
}
