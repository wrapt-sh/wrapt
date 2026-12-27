//! The Lima runner's admin routes (OV4i, ADR-0125 section 3): their own namespace, like the
//! managed local runner's. Administrators only; a member sees no such route (404); setup and
//! disable need a session with a recent sign-in.

use axum::extract::State;
use axum::http::StatusCode;
use utoipa_axum::routes;
use wrapt_http::{ApiError, Ctx, IdempotencyKey, Json};
use wrapt_threads_api::{LimaRunnerState, LimaRunnerStatus, LimaSetupBody};

use crate::http::{Valid, problem};
use crate::runner::lima::LimaFailure;
use crate::service::Service;

fn failure(f: LimaFailure) -> ApiError {
    match f {
        LimaFailure::Threads(e) => problem(e),
        LimaFailure::Refused(reasons) => {
            let first = reasons.first().cloned();
            let detail = first.as_ref().map_or_else(
                || "The Lima runner was refused.".to_owned(),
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

/// Whether a Lima VM can be set up on this computer, whether it is, and where it is: the state,
/// the six setup steps with their times, the last error and the sizes. `reasons` carries the
/// stable code of every check that refuses. Administrators only (a member gets 404).
#[utoipa::path(get, path = "/admin/lima-runner", operation_id = "admin_lima_runner_get", tag = "threads",
    responses((status = 200, description = "The Lima runner", body = LimaRunnerStatus)))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<LimaRunnerStatus>, ApiError> {
    s.lima_runner_get(&cx).await.map(Json).map_err(failure)
}

/// Sets up the Lima VM on this computer and adds it as a runner. The answer is `202` at once;
/// the server runs the steps (poll `GET /admin/lima-runner`). Needs `acknowledge: true` and a
/// sign-in from the last 15 minutes. Refused with `409` and every `reasons[]` code when the
/// machine cannot do it, `409 lima_runner_busy` while a setup or a turn-off runs and
/// `409 lima_runner_on` while the runner is on (turn it off first); `422` for bad sizes.
#[utoipa::path(post, path = "/admin/lima-runner:setup", operation_id = "admin_lima_runner_setup", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = LimaSetupBody,
    responses((status = 202, description = "The setup is requested", body = LimaRunnerStatus)))]
pub(crate) async fn setup(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<LimaSetupBody>>,
) -> Result<(StatusCode, Json<LimaRunnerStatus>), ApiError> {
    let status = s.lima_runner_setup(&cx, body).await.map_err(failure)?;
    Ok((StatusCode::ACCEPTED, Json(status)))
}

/// Turns the Lima runner off. The profile stops taking starts and the answer is `202` with
/// `state: stopping`; the process that holds the runner then stops the threads, drains them (up
/// to a minute) and stops the controller. The VM is kept. Asking again while it stops answers
/// `202`; asking when it is off answers `200`. Needs a sign-in from the last 15 minutes.
#[utoipa::path(post, path = "/admin/lima-runner:disable", operation_id = "admin_lima_runner_disable", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header)),
    responses(
        (status = 202, description = "The disable is requested; the runner is stopping", body = LimaRunnerStatus),
        (status = 200, description = "The runner was already off", body = LimaRunnerStatus),
    ))]
pub(crate) async fn disable(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
) -> Result<(StatusCode, Json<LimaRunnerStatus>), ApiError> {
    let status = s.lima_runner_disable(&cx).await.map_err(failure)?;
    let code = if matches!(status.state, LimaRunnerState::Off | LimaRunnerState::Failed) {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((code, Json(status)))
}

pub(crate) fn add(api: wrapt_http::ApiRouter<Service>) -> wrapt_http::ApiRouter<Service> {
    api.routes(routes!(get))
        .routes(routes!(setup))
        .routes(routes!(disable))
}
