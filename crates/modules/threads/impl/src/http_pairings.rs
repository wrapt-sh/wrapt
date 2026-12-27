//! Runner pairing admin REST handlers (OV4b, plan D11, ADR-0004): administrators only; every
//! change also needs a recent sign-in. The routes live outside `/admin/runners/...`, because
//! `pairings` and `pairing-tokens` are valid profile names that `/admin/runners/{name}` keeps
//! serving.
//!
//! `GET /runner/install.sh` serves the embedded installer, public and without secrets.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_http::{ApiError, Ctx, IdempotencyKey, Json};
use wrapt_threads_api::{
    ConfirmPairingInput, HelmTokenInput, PairMachineInput, PairingTokenInput, RunnerDiscovery,
    RunnerHelmToken, RunnerPairing, RunnerPairingInstaller, RunnerPairingList, RunnerPairingToken,
    ThreadsRunnerPairing,
};

use crate::http::{Valid, problem};
use crate::runner::chart_tgz::chart_tgz;
use crate::runner::cloud::aws::TEMPLATE;
use crate::runner::pairing::INSTALLER;
use crate::service::Service;

fn pairing(state: &Service) -> Arc<dyn ThreadsRunnerPairing> {
    Arc::new(state.clone())
}

/// Looks for machines that advertise `_wrapt-runner._tcp` on the local network for three
/// seconds (administrators). It changes nothing, so it needs no recent sign-in. A Wrapt that
/// cannot see multicast (a container) finds none.
#[utoipa::path(post, path = "/admin/runner-pairings:discover", operation_id = "admin_runner_pairings_discover", tag = "threads",
    responses((status = 200, description = "The machines found", body = RunnerDiscovery)))]
pub(crate) async fn discover(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<RunnerDiscovery>, ApiError> {
    pairing(&s)
        .discover_machines(&cx)
        .await
        .map(Json)
        .map_err(problem)
}

/// Pairs the machine at `address` with the one-time code it shows (administrators, with a
/// sign-in from the last 15 minutes). Creates a **disabled** runner profile and a control-plane
/// account for the machine, and a pending pairing: nothing is delivered to the machine until an
/// administrator confirms its key fingerprint. `422 pairing_code_invalid` for a wrong or expired
/// code, `429` after five attempts a minute, `502 machine_unreachable`, `422 paired_host_refused`
/// and `422 paired_kind_refused` for a machine that would run threads on its host or is not
/// Docker, `409 runner_identity_changed` when an adopted profile points at another backend,
/// `409 conflict` for a name that is taken, `503 pairing_unavailable` without `core_url`.
#[utoipa::path(post, path = "/admin/runner-pairings", operation_id = "admin_runner_pairings_create", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = PairMachineInput,
    responses((status = 201, description = "The pending pairing", body = RunnerPairing)))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<PairMachineInput>>,
) -> Result<(StatusCode, Json<RunnerPairing>), ApiError> {
    pairing(&s)
        .pair_machine(&cx, body)
        .await
        .map(|p| (StatusCode::CREATED, Json(p)))
        .map_err(problem)
}

/// The command that installs the runner on a machine for the code flow (administrators). It
/// changes nothing and holds no secret, so it needs no recent sign-in. `install_command` is
/// `null` while the instance has no runner binary, checksum or thread image configured.
#[utoipa::path(get, path = "/admin/runner-pairing-installer", operation_id = "admin_runner_pairings_installer", tag = "threads",
    responses((status = 200, description = "The installer command", body = RunnerPairingInstaller)))]
pub(crate) async fn installer(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<RunnerPairingInstaller>, ApiError> {
    pairing(&s)
        .pairing_installer(&cx)
        .await
        .map(Json)
        .map_err(problem)
}

/// Creates a one-time pairing token for a server the administrator creates (administrators,
/// with a sign-in from the last 15 minutes): valid 60 minutes, used once. The answer carries the
/// token, a cloud-init block for the server's user data and the command for a running server. It
/// is shown once: `Cache-Control: no-store`, and neither the token nor the block is kept by the
/// idempotency layer, so a retry with the same key answers `409` without them.
/// `503 pairing_unavailable` while the installer's settings are missing.
#[utoipa::path(post, path = "/admin/runner-pairing-tokens", operation_id = "admin_runner_pairings_token_create", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = PairingTokenInput,
    responses((status = 201, description = "The token, shown once", body = RunnerPairingToken,
        headers(("Cache-Control" = String))),
        (status = 409, description = "A retry with the same Idempotency-Key: the original completed (`completed_status` 201) and the token is never kept, so the response is not replayed (ADR-0004)",
            body = wrapt_core::Problem, content_type = "application/problem+json")))]
pub(crate) async fn token_create(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<PairingTokenInput>>,
) -> Result<Response, ApiError> {
    let token = pairing(&s)
        .create_pairing_token(&cx, body)
        .await
        .map_err(problem)?;
    let mut response = (StatusCode::CREATED, Json(token)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.extensions_mut().insert(OmitStoredBody);
    Ok(response)
}

/// Creates a one-time pairing token for a Kubernetes cluster and the Helm line that installs the
/// runner there (administrators, with a sign-in from the last 15 minutes): valid 60 minutes, used
/// once. The line never contains the token: it reads it from a file (`--set-file`). The answer is
/// shown once: `Cache-Control: no-store`, and neither the token nor the line is kept by the
/// idempotency layer, so a retry with the same key answers `409` without them.
/// `503 pairing_unavailable` while the address, the runner image or the thread image is not set;
/// it needs no runner binary.
#[utoipa::path(post, path = "/admin/runner-pairing-tokens:helm", operation_id = "admin_runner_pairings_helm_create", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = HelmTokenInput,
    responses((status = 201, description = "The token and the Helm line, shown once", body = RunnerHelmToken,
        headers(("Cache-Control" = String))),
        (status = 409, description = "A retry with the same Idempotency-Key: the original completed (`completed_status` 201) and the token is never kept, so the response is not replayed (ADR-0004)",
            body = wrapt_core::Problem, content_type = "application/problem+json")))]
pub(crate) async fn helm_create(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<HelmTokenInput>>,
) -> Result<Response, ApiError> {
    let token = pairing(&s)
        .create_helm_token(&cx, body)
        .await
        .map_err(problem)?;
    let mut response = (StatusCode::CREATED, Json(token)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.extensions_mut().insert(OmitStoredBody);
    Ok(response)
}

/// The pairings: pending first, then the 50 most recent others (administrators).
#[utoipa::path(get, path = "/admin/runner-pairings", operation_id = "admin_runner_pairings_list", tag = "threads",
    responses((status = 200, description = "The pairings", body = RunnerPairingList)))]
pub(crate) async fn list(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<RunnerPairingList>, ApiError> {
    pairing(&s)
        .list_pairings(&cx)
        .await
        .map(Json)
        .map_err(problem)
}

/// Confirms a pending pairing (administrators, with a sign-in from the last 15 minutes): the
/// body names the key fingerprint the administrator compared with the machine's own display
/// (`409 fingerprint_mismatch` otherwise). Only then does the machine receive its account token.
/// For an adoption the profile moves to the machine in the same transaction
/// (`409 runner_identity_changed` when its backend changed). It never enables the profile.
/// `409 pairing_not_pending` for a pairing that is already confirmed or ended.
#[utoipa::path(post, path = "/admin/runner-pairings/{id}:confirm", operation_id = "admin_runner_pairings_confirm", tag = "threads",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = ConfirmPairingInput,
    responses((status = 200, description = "The confirmed pairing", body = RunnerPairing)))]
pub(crate) async fn confirm(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<ConfirmPairingInput>>,
) -> Result<Json<RunnerPairing>, ApiError> {
    pairing(&s)
        .confirm_pairing(&cx, id, body)
        .await
        .map(Json)
        .map_err(problem)
}

/// Cancels a pending pairing (administrators, with a sign-in from the last 15 minutes): its
/// account is revoked, and a new profile nothing refers to is deleted.
/// `409 pairing_not_pending` for a pairing that is already confirmed or ended.
#[utoipa::path(post, path = "/admin/runner-pairings/{id}:cancel", operation_id = "admin_runner_pairings_cancel", tag = "threads",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    responses((status = 200, description = "The cancelled pairing", body = RunnerPairing)))]
pub(crate) async fn cancel(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    _key: IdempotencyKey,
) -> Result<Json<RunnerPairing>, ApiError> {
    pairing(&s)
        .cancel_pairing(&cx, id)
        .await
        .map(Json)
        .map_err(problem)
}

/// The runner installer, a shell script (public, no secrets). The pairing screen shows the
/// command that downloads it.
#[utoipa::path(get, path = "/runner/install.sh", operation_id = "runner_install_script", tag = "threads",
    responses((status = 200, description = "The installer script", body = String, content_type = "text/x-shellscript")))]
pub(crate) async fn install_script() -> Response {
    let mut response = (StatusCode::OK, INSTALLER).into_response();
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/x-shellscript; charset=utf-8"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    response
}

/// The CloudFormation template of the AWS runner (public, no secrets): the operator uploads it
/// to an S3 bucket of their own and sets its address, because a quick-create link only accepts a
/// template stored in Amazon S3.
#[utoipa::path(get, path = "/runner/aws-runner.yaml", operation_id = "runner_aws_template", tag = "threads",
    responses((status = 200, description = "The CloudFormation template", body = String, content_type = "application/yaml")))]
pub(crate) async fn aws_template() -> Response {
    let mut response = (StatusCode::OK, TEMPLATE).into_response();
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/yaml; charset=utf-8"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    response
}

/// The Helm chart of the Kubernetes runner as a gzip tar (public, no secrets), identical on
/// every call: `helm install NAME https://<wrapt>/runner/chart.tgz`.
#[utoipa::path(get, path = "/runner/chart.tgz", operation_id = "runner_chart", tag = "threads",
    responses((status = 200, description = "The chart", body = Vec<u8>, content_type = "application/gzip")))]
pub(crate) async fn chart() -> Response {
    let mut response = (StatusCode::OK, chart_tgz()).into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/gzip"));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    response
}

pub(crate) fn add(api: wrapt_http::ApiRouter<Service>) -> wrapt_http::ApiRouter<Service> {
    api.routes(routes!(discover))
        .routes(routes!(create, list))
        .routes(routes!(token_create))
        .routes(routes!(helm_create))
        .routes(routes!(installer))
        .routes(routes!(confirm))
        .routes(routes!(cancel))
}

/// The installer, the AWS template and the chart are served at `/runner/...`, outside `/api/v1`.
pub(crate) fn public() -> wrapt_http::ApiRouter<Service> {
    wrapt_http::ApiRouter::<Service>::new()
        .routes(routes!(install_script))
        .routes(routes!(aws_template))
        .routes(routes!(chart))
}
