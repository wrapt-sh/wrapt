//! The move's control routes on the source (OV4f Group E, plan D3, D10, D11, D14, D15):
//! connect, release, start, retry, cancel, the one-time links and the switch. The contract is
//! `_orchestration/ov4f-move-bundle/api-spec.md`; the checks routes are in `move_checks.rs`.
//!
//! Administrators only; every write also needs a recent sign-in (the freeze outlives the request,
//! so the step-up is needed at `start`, plan D2); an agent or a personal access token never
//! reaches these routes. Every route answers 409 `conflict` with `reason: "wrong_state"` and the
//! `state` the attempt is in when it is called in the wrong state.

use axum::extract::State;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::{ErrorCode, Problem};
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_http::{ApiError, Ctx, Json};
use wrapt_relocation::source::{EventRow, MovedMarker};
use wrapt_relocation_api::{AttemptState, Mode, Step, Via};

use crate::Platform;
use crate::relocation::reverse::AwaitData;
use crate::relocation::source::{AttemptData, MoveData, MoveError, NamedLink};
use wrapt_relocation::reverse::WaitState;

pub(super) fn routes(platform: Platform) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<Platform>::new()
        .routes(routes!(admin_move_get))
        .routes(routes!(admin_move_target_connect))
        .routes(routes!(admin_move_target_release))
        .routes(routes!(
            admin_move_target_await_get,
            admin_move_target_await
        ))
        .routes(routes!(admin_move_start))
        .routes(routes!(admin_move_retry))
        .routes(routes!(admin_move_cancel))
        .routes(routes!(admin_move_links))
        .routes(routes!(admin_move_links_refresh))
        .routes(routes!(admin_move_switch));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(platform)
}

// ------------------------------------------------------------------ shapes

/// The instance mode.
#[derive(Serialize, ToSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum MoveMode {
    Normal,
    Moving,
    Moved,
}

/// Where an attempt is.
#[derive(Serialize, ToSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum MoveAttemptState {
    Draft,
    Freezing,
    Exporting,
    Uploading,
    Restoring,
    Ready,
    Moved,
    Failed,
    Cancelled,
}

/// One of the six steps of a move.
#[derive(Serialize, ToSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum MoveStep {
    Freeze,
    Export,
    Upload,
    Restore,
    Verify,
    Ready,
}

/// How a step is going.
#[derive(Serialize, ToSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum MoveStepStatus {
    Pending,
    Running,
    Done,
    Failed,
}

/// Bytes done of bytes total, for the steps that copy.
#[derive(Serialize, ToSchema)]
struct MoveProgressView {
    done: u64,
    total: u64,
}

/// One step of the move.
#[derive(Serialize, ToSchema)]
struct MoveStepView {
    step: MoveStep,
    status: MoveStepStatus,
    /// RFC 3339.
    started_at: Option<String>,
    /// RFC 3339.
    finished_at: Option<String>,
    /// A short sentence about what the step is doing or did.
    detail: Option<String>,
    progress: Option<MoveProgressView>,
}

/// The new server.
#[derive(Serialize, ToSchema)]
struct MoveTargetView {
    /// What the administrator connected to.
    address: String,
    /// The new server's public origin (authenticated): the new address.
    origin: String,
    /// The new server's version.
    release: String,
    /// This computer's version.
    source_release: String,
    /// How the move reaches the new server: `https`, `home_network` (its certificate has no
    /// public chain) or `reverse` (the way back).
    via: MoveVia,
    /// The server Wrapt created for it, when it did.
    server: Option<MoveTargetServerView>,
}

/// How the move reaches its target.
#[derive(Serialize, ToSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum MoveVia {
    Https,
    HomeNetwork,
    Reverse,
    /// Over a paired machine's runner link.
    Link,
}

/// The server Wrapt created for the move's target.
#[derive(Serialize, ToSchema)]
struct MoveTargetServerView {
    id: Uuid,
    /// `digitalocean`, `aws`, `kubernetes`, `own` or `paired`.
    provider: String,
    name: String,
    /// The server's state, as `GET /admin/move/servers/{id}` says.
    state: String,
}

/// Why a step failed.
#[derive(Serialize, ToSchema)]
struct MoveFailureView {
    step: MoveStep,
    /// A stable code.
    reason: String,
    /// A redacted sentence.
    detail: String,
}

/// A person, by id and name.
#[derive(Serialize, ToSchema)]
struct MovePersonRefView {
    id: Uuid,
    name: String,
}

/// The attempt.
#[derive(Serialize, ToSchema)]
struct MoveAttemptView {
    id: Uuid,
    state: MoveAttemptState,
    target: Option<MoveTargetView>,
    /// Always the six steps, in order.
    steps: Vec<MoveStepView>,
    failure: Option<MoveFailureView>,
    /// The move is cancelled and the new server has not confirmed yet that it let go: until then
    /// it holds a copy that serves nothing, and refuses another move. It is asked again until it
    /// confirms.
    target_release_pending: bool,
    keep_fallback: bool,
    /// The earliest expiry of the issued links, at `ready`.
    links_valid_until: Option<String>,
    started_by: Option<MovePersonRefView>,
    started_at: Option<String>,
}

/// What remains after the switch.
#[derive(Serialize, ToSchema)]
struct MovedView {
    moved_to: String,
    cutover_at: String,
    fallback_delete_at: String,
    /// The new server confirmed the move.
    commit_acked: bool,
}

/// Where the wait for a computer stands.
#[derive(Serialize, ToSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum MoveAwaitState {
    /// Waiting for the computer to dial.
    Waiting,
    /// The wait ran out before the computer dialed.
    Expired,
    /// The computer dialed; the move is being connected.
    Connecting,
    /// Connected.
    Connected,
    /// The computer dialed but the move could not be connected.
    Failed,
    /// Over.
    Closed,
}

/// The wait for a computer to dial (the way back).
#[derive(Serialize, ToSchema)]
struct MoveAwaitingView {
    state: MoveAwaitState,
    /// RFC 3339: when the wait for the first dial ends.
    expires_at: String,
    /// A plain sentence about why it failed.
    error: Option<String>,
}

/// What `target:await` takes: the computer's setup code (or the whole setup link).
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct MoveAwaitBody {
    #[garde(length(min = 1, max = 2048))]
    code: String,
}

/// The move as the page shows it.
#[derive(Serialize, ToSchema)]
struct MoveView {
    mode: MoveMode,
    attempt: Option<MoveAttemptView>,
    moved: Option<MovedView>,
    /// The wait for a computer to dial, while the move to a computer has no attempt yet.
    awaiting: Option<MoveAwaitingView>,
}

/// What `target:connect` takes: the setup link, or the address and the code.
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct MoveConnectBody {
    #[garde(inner(length(max = 2048)))]
    setup_link: Option<String>,
    #[garde(inner(length(max = 2048)))]
    address: Option<String>,
    #[garde(inner(length(max = 512)))]
    code: Option<String>,
    /// The tick "This server is on my home network": accept the server's own certificate. Only
    /// for an `https` address on your own network (a private address or a `.local`,
    /// `.home.arpa` or `.lan` name); anything else is refused with `move_address_invalid`.
    #[serde(default)]
    #[garde(skip)]
    home_network: bool,
}

/// What `:switch` takes.
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct MoveSwitchBody {
    /// Keep a copy on this computer for 30 days.
    #[garde(skip)]
    keep_fallback: bool,
}

/// A person who gets a link.
#[derive(Serialize, ToSchema)]
struct MoveLinkUserView {
    id: Uuid,
    name: String,
    email: String,
}

/// One one-time link.
#[derive(Serialize, ToSchema)]
struct MoveLinkView {
    user: MoveLinkUserView,
    /// The link, on the new server. Shown, never stored in clear.
    url: String,
    /// RFC 3339.
    valid_until: String,
}

/// The links of the ready copy.
#[derive(Serialize, ToSchema)]
struct MoveLinksView {
    links: Vec<MoveLinkView>,
}

// ------------------------------------------------------------------ views

fn mode_view(mode: Mode) -> MoveMode {
    match mode {
        Mode::Moving => MoveMode::Moving,
        Mode::Moved => MoveMode::Moved,
        // A fenced target never serves these routes.
        Mode::Normal | Mode::Receiving => MoveMode::Normal,
    }
}

fn state_view(state: AttemptState) -> MoveAttemptState {
    match state {
        AttemptState::Draft => MoveAttemptState::Draft,
        AttemptState::Freezing => MoveAttemptState::Freezing,
        AttemptState::Exporting => MoveAttemptState::Exporting,
        AttemptState::Uploading => MoveAttemptState::Uploading,
        AttemptState::Restoring => MoveAttemptState::Restoring,
        AttemptState::Ready => MoveAttemptState::Ready,
        AttemptState::Moved => MoveAttemptState::Moved,
        AttemptState::Failed => MoveAttemptState::Failed,
        AttemptState::Cancelled => MoveAttemptState::Cancelled,
    }
}

const ORDER: [(MoveStep, &str); 6] = [
    (MoveStep::Freeze, "freezing"),
    (MoveStep::Export, "exporting"),
    (MoveStep::Upload, "uploading"),
    (MoveStep::Restore, "restoring"),
    (MoveStep::Verify, "verifying"),
    (MoveStep::Ready, "ready"),
];

fn step_index(step: Step) -> usize {
    match step {
        Step::Freezing => 0,
        Step::Exporting => 1,
        Step::Uploading => 2,
        Step::Restoring => 3,
        Step::Verifying => 4,
    }
}

fn step_view(step: Step) -> MoveStep {
    ORDER[step_index(step)].0
}

fn running_detail(step: MoveStep) -> &'static str {
    match step {
        MoveStep::Freeze => "Waiting for work in flight to finish",
        MoveStep::Export => "Writing the bundle",
        MoveStep::Upload => "Sending the bundle to the new server",
        MoveStep::Restore => "The new server is restoring the database and files",
        MoveStep::Verify => "Checking keys",
        MoveStep::Ready => "Preparing the links",
    }
}

fn finished_detail(step: MoveStep, event: &EventRow) -> Option<String> {
    let number = |key: &str| event.detail.get(key).and_then(serde_json::Value::as_u64);
    match step {
        MoveStep::Freeze => number("queues_paused").map(|n| format!("{n} job queues held")),
        MoveStep::Export | MoveStep::Upload => number("parts")
            .map(|n| format!("{n} parts"))
            .or_else(|| number("bytes").map(|n| format!("{n} bytes"))),
        _ => None,
    }
}

fn steps(data: &AttemptData) -> Vec<MoveStepView> {
    let row = &data.row;
    // The log is in the order things happened; a retry starts a new round.
    let round = data
        .events
        .iter()
        .rposition(|e| e.kind == "retry")
        .map_or(0, |i| i + 1);
    let events: Vec<&EventRow> = data.events[round..].iter().collect();
    let verify_started = events
        .iter()
        .any(|e| e.step == "verifying" && e.kind == "started");
    let failed = row.failed_step.map(step_index);
    let (done, running) = match row.state {
        AttemptState::Draft | AttemptState::Cancelled => (0, false),
        AttemptState::Freezing => (0, true),
        AttemptState::Exporting => (1, true),
        AttemptState::Uploading => (2, true),
        AttemptState::Restoring if verify_started => (4, true),
        AttemptState::Restoring => (3, true),
        AttemptState::Ready | AttemptState::Moved => (6, false),
        AttemptState::Failed => (failed.unwrap_or(0), false),
    };
    ORDER
        .iter()
        .enumerate()
        .map(|(i, (step, name))| {
            let status = if i < done {
                MoveStepStatus::Done
            } else if row.state == AttemptState::Failed && failed == Some(i) {
                MoveStepStatus::Failed
            } else if i == done && running {
                MoveStepStatus::Running
            } else {
                MoveStepStatus::Pending
            };
            let of_step = |kinds: &[&str]| -> Option<&&EventRow> {
                events
                    .iter()
                    .rfind(|e| e.step == *name && kinds.contains(&e.kind.as_str()))
            };
            let first = events
                .iter()
                .find(|e| e.step == *name && matches!(e.kind.as_str(), "started" | "retried"));
            let finished = of_step(&["finished"]);
            let failure = of_step(&["failed"]);
            let started_at = first.map(|e| e.at.to_string()).or_else(|| {
                (*step == MoveStep::Ready)
                    .then(|| finished.map(|e| e.at.to_string()))
                    .flatten()
            });
            let finished_at = match status {
                MoveStepStatus::Done => finished.map(|e| e.at.to_string()),
                MoveStepStatus::Failed => failure.map(|e| e.at.to_string()),
                _ => None,
            };
            let detail = match status {
                MoveStepStatus::Running => Some(running_detail(*step).to_owned()),
                MoveStepStatus::Done => finished.and_then(|e| finished_detail(*step, e)),
                MoveStepStatus::Failed => row.failure_reason.clone().map(|_| "Failed".to_owned()),
                MoveStepStatus::Pending => None,
            };
            let progress = match (status, step) {
                (MoveStepStatus::Running, MoveStep::Export | MoveStep::Upload) => data
                    .progress
                    .map(|(done, total)| MoveProgressView { done, total }),
                (MoveStepStatus::Done, MoveStep::Export | MoveStep::Upload) => finished
                    .and_then(|e| e.detail.get("bytes").and_then(serde_json::Value::as_u64))
                    .map(|n| MoveProgressView { done: n, total: n }),
                _ => None,
            };
            MoveStepView {
                step: *step,
                status,
                started_at,
                finished_at,
                detail,
                progress,
            }
        })
        .collect()
}

fn attempt_view(data: &AttemptData, source_release: &str) -> MoveAttemptView {
    let row = &data.row;
    MoveAttemptView {
        id: row.id,
        state: state_view(row.state),
        target: match (&row.target_address, &row.target_origin, &row.target_release) {
            (Some(address), Some(origin), Some(release)) => Some(MoveTargetView {
                address: address.clone(),
                origin: origin.clone(),
                release: release.clone(),
                source_release: source_release.to_owned(),
                via: match row.via_or_https() {
                    Via::Https => MoveVia::Https,
                    Via::HomeNetwork => MoveVia::HomeNetwork,
                    Via::Reverse => MoveVia::Reverse,
                    Via::Link => MoveVia::Link,
                },
                server: data.server.as_ref().map(|s| MoveTargetServerView {
                    id: s.id,
                    provider: s.provider.as_str().to_owned(),
                    name: s.name.clone(),
                    state: s.state.as_str().to_owned(),
                }),
            }),
            _ => None,
        },
        steps: steps(data),
        failure: match (row.state, row.failed_step, &row.failure_reason) {
            (AttemptState::Failed, Some(step), Some(reason)) => Some(MoveFailureView {
                step: step_view(step),
                reason: reason.clone(),
                detail: row.failure_detail.clone().unwrap_or_default(),
            }),
            _ => None,
        },
        target_release_pending: row.target_release_pending,
        keep_fallback: row.keep_fallback,
        links_valid_until: data.links_valid_until.map(|t| t.to_string()),
        started_by: data
            .started_by
            .as_ref()
            .map(|(id, name)| MovePersonRefView {
                id: *id,
                name: name.clone(),
            }),
        started_at: row.started_at.map(|t| t.to_string()),
    }
}

fn moved_view(marker: &MovedMarker) -> MovedView {
    MovedView {
        moved_to: marker.moved_to.clone(),
        cutover_at: marker.cutover_at.to_string(),
        fallback_delete_at: marker
            .fallback_delete_at
            .unwrap_or(marker.cutover_at)
            .to_string(),
        commit_acked: marker.commit_acked_at.is_some(),
    }
}

fn view(data: &MoveData) -> MoveView {
    MoveView {
        mode: mode_view(data.mode),
        attempt: data
            .attempt
            .as_ref()
            .map(|a| attempt_view(a, &data.source_release)),
        moved: data.moved.as_ref().map(moved_view),
        awaiting: data.awaiting.as_ref().map(awaiting_view),
    }
}

fn awaiting_view(data: &AwaitData) -> MoveAwaitingView {
    MoveAwaitingView {
        state: match data.state {
            WaitState::Waiting => MoveAwaitState::Waiting,
            WaitState::Expired => MoveAwaitState::Expired,
            WaitState::Connecting => MoveAwaitState::Connecting,
            WaitState::Connected => MoveAwaitState::Connected,
            WaitState::Failed => MoveAwaitState::Failed,
            WaitState::Closed => MoveAwaitState::Closed,
        },
        expires_at: data.expires_at.to_string(),
        error: data.error.clone(),
    }
}

pub(super) fn problem(error: MoveError) -> ApiError {
    match error {
        MoveError::WrongState(state) => ApiError::from_code(ErrorCode::Conflict)
            .with_detail("That cannot be done in the move's current state.")
            .with_extension("reason", "wrong_state")
            .with_extension("state", state),
        MoveError::Conflict { reason, detail } => ApiError::from_code(ErrorCode::Conflict)
            .with_detail(detail)
            .with_extension("reason", reason),
        MoveError::Invalid(detail) => {
            ApiError::from_code(ErrorCode::ValidationFailed).with_detail(detail)
        }
        MoveError::AddressInvalid(detail) => ApiError::from_code(ErrorCode::ValidationFailed)
            .with_detail(detail)
            .with_extension("reason", "move_address_invalid"),
        MoveError::Unavailable(_) => ApiError::from_code(ErrorCode::ServiceUnavailable),
    }
}

async fn show(platform: &Platform, attempt: Option<Uuid>) -> Result<Json<MoveView>, ApiError> {
    let data = platform.move_data(attempt).await.map_err(problem)?;
    Ok(Json(view(&data)))
}

// ------------------------------------------------------------------ routes

/// The move as the page shows it: the instance mode, the attempt with its six steps, and, once
/// the switch happened, where Wrapt moved.
#[utoipa::path(get, path = "/admin/move", operation_id = "admin_move_get", tag = "admin",
    responses((status = 200, description = "The move", body = MoveView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access required", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_get(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Json<MoveView>, ApiError> {
    require_admin(cx.principal())?;
    show(&platform, None).await
}

/// Connects the new server with its setup link, or its address and setup code. The new server
/// proves it holds the code before anything else happens.
#[utoipa::path(post, path = "/admin/move/target:connect", operation_id = "admin_move_target_connect", tag = "admin",
    request_body = MoveConnectBody,
    responses((status = 200, description = "The new server is connected; the move is a draft", body = MoveView),
    (status = 400, description = "Malformed body", body = Problem, content_type = "application/problem+json"),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "plugins_installed, attempt_exists, or the new server refused: target_not_fresh, unknown_code, target_older, source_older, bucket_prefix_mismatch, target_unreachable, bad_mac, bad_proof, seal_key_missing", body = Problem, content_type = "application/problem+json"),
    (status = 422, description = "The link or address cannot be read", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_target_connect(
    State(platform): State<Platform>,
    cx: Ctx,
    Json(body): Json<MoveConnectBody>,
) -> Result<Json<MoveView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let id = platform
        .move_connect(
            &cx,
            body.setup_link,
            body.address,
            body.code,
            body.home_network,
        )
        .await
        .map_err(problem)?;
    show(&platform, Some(id)).await
}

/// Releases the connected new server: once told, it forgets the move and is a fresh server again.
/// Only while the move is a draft.
#[utoipa::path(post, path = "/admin/move/target:release", operation_id = "admin_move_target_release", tag = "admin",
    responses((status = 200, description = "The attempt is cancelled", body = MoveView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "wrong_state", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_target_release(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Json<MoveView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let id = platform.move_cancel(true).await.map_err(problem)?;
    show(&platform, Some(id)).await
}

/// Waits for a computer to dial this server (the way back): the administrator pastes the code the
/// computer shows. The computer opens the connection and the move goes over it; the wait lasts 15
/// minutes and one dial. Only on a Wrapt that runs on a server.
#[utoipa::path(post, path = "/admin/move/target:await", operation_id = "admin_move_target_await", tag = "admin",
    request_body = MoveAwaitBody,
    responses((status = 200, description = "Waiting for the computer to dial", body = MoveView),
    (status = 400, description = "Malformed body", body = Problem, content_type = "application/problem+json"),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "plugins_installed, attempt_exists, or seal_key_missing", body = Problem, content_type = "application/problem+json"),
    (status = 422, description = "move_address_invalid: this Wrapt runs on a computer; or the code is empty", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_target_await(
    State(platform): State<Platform>,
    cx: Ctx,
    Json(body): Json<MoveAwaitBody>,
) -> Result<Json<MoveView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    platform
        .move_await(&cx, &body.code)
        .await
        .map_err(problem)?;
    show(&platform, None).await
}

/// How the wait for a computer stands. `410 move_reverse_expired` once the 15 minutes ran out
/// before the computer dialed; `404` when nothing is being waited for.
#[utoipa::path(get, path = "/admin/move/target:await", operation_id = "admin_move_target_await_get", tag = "admin",
    responses((status = 200, description = "The wait", body = MoveAwaitingView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access required", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "Nothing is being waited for", body = Problem, content_type = "application/problem+json"),
    (status = 410, description = "move_reverse_expired: the wait ran out", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_target_await_get(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Response, ApiError> {
    require_admin(cx.principal())?;
    let Some(data) = platform.move_await_view().await.map_err(problem)? else {
        return Err(ApiError::from_code(ErrorCode::NotFound));
    };
    if data.state == WaitState::Expired {
        // 410 has no code of its own in the shared table: the problem document is written here.
        let body = serde_json::json!({
            "type": "about:blank",
            "title": "The wait ran out",
            "status": 410,
            "code": "move_reverse_expired",
            "detail": "The computer did not dial within 15 minutes. Paste its code again to wait again.",
        });
        let mut response = (axum::http::StatusCode::GONE, body.to_string()).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        return Ok(response);
    }
    Ok(Json(awaiting_view(&data)).into_response())
}

/// Starts the move: this computer freezes, writes the bundle, sends it and has the new server
/// restore and verify it. Needs a recent sign-in because the freeze outlives the request.
#[utoipa::path(post, path = "/admin/move:start", operation_id = "admin_move_start", tag = "admin",
    responses((status = 200, description = "The move started", body = MoveView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "wrong_state, plugins_installed, checks_failed, or no_sign_in_method", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_start(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Json<MoveView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let id = platform.move_start(&cx).await.map_err(problem)?;
    let answer = show(&platform, Some(id)).await;
    platform.move_drive(id, Step::Freezing);
    answer
}

/// Retries a failed move: from the freeze when that failed, otherwise the new server is reset
/// and a fresh bundle is made from this computer. The answer does not wait for the reset: when
/// the new server cannot be reset, the move fails again, at the export with `target_unreachable`.
#[utoipa::path(post, path = "/admin/move:retry", operation_id = "admin_move_retry", tag = "admin",
    responses((status = 200, description = "The move runs again", body = MoveView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "wrong_state, or fingerprint_unchecked", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_retry(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Json<MoveView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let (id, from) = platform.move_retry().await.map_err(problem)?;
    let answer = show(&platform, Some(id)).await;
    platform.move_drive(id, from);
    answer
}

/// Cancels the move: a running step stops, the bundle is deleted, and this computer opens for
/// writes again. The new server is told to let go after the answer (`target_release_pending`).
/// Threads that were suspended stay suspended.
#[utoipa::path(post, path = "/admin/move:cancel", operation_id = "admin_move_cancel", tag = "admin",
    responses((status = 200, description = "The move is cancelled", body = MoveView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "wrong_state", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_cancel(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Json<MoveView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let id = platform.move_cancel(false).await.map_err(problem)?;
    show(&platform, Some(id)).await
}

fn links_view(links: Vec<NamedLink>) -> MoveLinksView {
    MoveLinksView {
        links: links
            .into_iter()
            .map(|l| MoveLinkView {
                user: MoveLinkUserView {
                    id: l.user_id,
                    name: l.name,
                    email: l.email,
                },
                url: l.url,
                valid_until: l.valid_until.to_string(),
            })
            .collect(),
    }
}

fn no_store(body: MoveLinksView) -> Response {
    let mut response = Json(body).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // The links are secrets: an idempotent replay never keeps them.
    response.extensions_mut().insert(OmitStoredBody);
    response
}

/// The one-time links of the people who would otherwise be locked out, issued by the new server
/// for its own address. Shown to the administrator; never stored in clear.
#[utoipa::path(get, path = "/admin/move/links", operation_id = "admin_move_links", tag = "admin",
    responses((status = 200, description = "The links", body = MoveLinksView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "wrong_state", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_links(State(platform): State<Platform>, cx: Ctx) -> Result<Response, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let links = platform.move_links(false).await.map_err(problem)?;
    Ok(no_store(links_view(links)))
}

/// Issues the links again on the new server; the earlier ones stop working and the 24 hours
/// start over.
#[utoipa::path(post, path = "/admin/move/links:refresh", operation_id = "admin_move_links_refresh", tag = "admin",
    responses((status = 200, description = "The new links", body = MoveLinksView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "wrong_state, or target_unreachable", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_links_refresh(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Response, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let links = platform.move_links(true).await.map_err(problem)?;
    Ok(no_store(links_view(links)))
}

/// The cutover: this computer stops serving and says where Wrapt moved; the new server leaves
/// its fence only after it is told. Refused while a listed person has no link valid for 12 more
/// hours, and when the new server's sign-in settings changed so that someone would be locked out.
#[utoipa::path(post, path = "/admin/move:switch", operation_id = "admin_move_switch", tag = "admin",
    request_body = MoveSwitchBody,
    responses((status = 200, description = "Wrapt moved", body = MoveView),
    (status = 400, description = "Malformed body", body = Problem, content_type = "application/problem+json"),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "wrong_state, links_expiring, checks_failed, target_not_ready or target_unreachable", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_switch(
    State(platform): State<Platform>,
    cx: Ctx,
    Json(body): Json<MoveSwitchBody>,
) -> Result<Json<MoveView>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let id = platform
        .move_switch(&cx, body.keep_fallback)
        .await
        .map_err(problem)?;
    show(&platform, Some(id)).await
}
