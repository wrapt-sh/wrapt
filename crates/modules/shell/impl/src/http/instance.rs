//! The instance setup handlers (OS6c, ADR-0120): the wizard's steps, the instance checklist, the
//! presets and `setup:complete`. Admin only; every change needs a fresh browser sign-in.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, header};
use serde_json::json;
use wrapt_core::{ErrorCode, Problem};
use wrapt_http::{ApiError, Ctx, Json};

use super::ShellHttp;
use super::dto::{PresetsList, SetupStepsList};
use crate::environment::EnvironmentView;
use crate::setup::{
    ChecklistView, InstanceSetup, InstanceView, PresetApplied, SetupError, SetupStepView,
};

fn problem(error: SetupError) -> ApiError {
    match error {
        SetupError::Shell(e) => e.into(),
        SetupError::Identity(e) => e.into(),
        SetupError::Incomplete(missing) => ApiError::new(
            Problem::new(ErrorCode::OnboardingIncomplete)
                .detail("Finish the required setup steps first.")
                .extension("missing", json!(missing)),
        ),
    }
}

fn service(st: &ShellHttp) -> InstanceSetup {
    InstanceSetup::new(st.deps.clone())
}

/// The instance: name, public origin, the origin of this request and the setup state.
#[utoipa::path(
    get,
    path = "/admin/instance",
    operation_id = "admin_instance_get",
    tag = "instance",
    responses((status = 200, description = "The instance", body = InstanceView))
)]
pub(super) async fn get(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    headers: HeaderMap,
) -> Result<Json<InstanceView>, ApiError> {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    service(&st)
        .instance(&ctx, origin)
        .await
        .map(Json)
        .map_err(problem)
}

/// The environment check: the machine's tools and container state, the instance's keys and
/// listeners, the people and the runner profiles. Admins only; nothing is probed for anyone else.
#[utoipa::path(
    get,
    path = "/admin/instance/environment",
    operation_id = "admin_instance_environment_get",
    tag = "instance",
    responses((status = 200, description = "The environment", body = EnvironmentView))
)]
pub(super) async fn environment(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    headers: HeaderMap,
) -> Result<Json<EnvironmentView>, ApiError> {
    // The `Origin` of the request, else its `Host`: the address the person typed.
    let origin = headers
        .get(header::ORIGIN)
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok());
    service(&st)
        .environment(&ctx, origin)
        .await
        .map(Json)
        .map_err(problem)
}

/// Every visible setup step with its state, in order. A step shows only while its subsystem
/// exists.
#[utoipa::path(
    get,
    path = "/admin/instance/steps",
    operation_id = "admin_instance_steps_list",
    tag = "instance",
    responses((status = 200, description = "The steps", body = SetupStepsList))
)]
pub(super) async fn steps(
    State(st): State<ShellHttp>,
    ctx: Ctx,
) -> Result<Json<SetupStepsList>, ApiError> {
    service(&st)
        .steps(&ctx)
        .await
        .map(|items| Json(SetupStepsList { items }))
        .map_err(problem)
}

/// The instance checklist: the steps still open, with counts. It keeps listing skipped work
/// after setup is complete.
#[utoipa::path(
    get,
    path = "/admin/instance/checklist",
    operation_id = "admin_instance_checklist_get",
    tag = "instance",
    responses((status = 200, description = "The open steps", body = ChecklistView))
)]
pub(super) async fn checklist(
    State(st): State<ShellHttp>,
    ctx: Ctx,
) -> Result<Json<ChecklistView>, ApiError> {
    service(&st)
        .checklist(&ctx)
        .await
        .map(Json)
        .map_err(problem)
}

/// Marks a step done. Needs a fresh browser authentication; a personal access token is refused.
#[utoipa::path(
    post,
    path = "/admin/instance/steps/{id}:complete",
    operation_id = "admin_instance_step_complete",
    tag = "instance",
    params(("id" = String, Path, description = "The step id.")),
    responses((status = 200, description = "The step", body = SetupStepView))
)]
pub(super) async fn complete_step(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<SetupStepView>, ApiError> {
    service(&st)
        .complete_step(&ctx, &id)
        .await
        .map(Json)
        .map_err(problem)
}

/// Dismisses a step; a required step answers `409 conflict`.
#[utoipa::path(
    post,
    path = "/admin/instance/steps/{id}:dismiss",
    operation_id = "admin_instance_step_dismiss",
    tag = "instance",
    params(("id" = String, Path, description = "The step id.")),
    responses((status = 200, description = "The step", body = SetupStepView))
)]
pub(super) async fn dismiss_step(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<SetupStepView>, ApiError> {
    service(&st)
        .dismiss_step(&ctx, &id)
        .await
        .map(Json)
        .map_err(problem)
}

/// Clears a step's marker: it is open again (or done while its subsystem says so).
#[utoipa::path(
    post,
    path = "/admin/instance/steps/{id}:reopen",
    operation_id = "admin_instance_step_reopen",
    tag = "instance",
    params(("id" = String, Path, description = "The step id.")),
    responses((status = 200, description = "The step", body = SetupStepView))
)]
pub(super) async fn reopen_step(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<SetupStepView>, ApiError> {
    service(&st)
        .reopen_step(&ctx, &id)
        .await
        .map(Json)
        .map_err(problem)
}

/// The presets: `local`, `personal` and `company`.
#[utoipa::path(
    get,
    path = "/admin/instance/presets",
    operation_id = "admin_instance_presets_list",
    tag = "instance",
    responses((status = 200, description = "The presets", body = PresetsList))
)]
pub(super) async fn presets(
    State(st): State<ShellHttp>,
    ctx: Ctx,
) -> Result<Json<PresetsList>, ApiError> {
    service(&st)
        .presets(&ctx)
        .map(|items| Json(PresetsList { items }))
        .map_err(problem)
}

/// Applies a preset while setup is pending (404 afterwards): enables its plugins and what they
/// require, disables the other non-core plugins. Applying it again changes nothing. Needs a
/// fresh browser authentication.
#[utoipa::path(
    post,
    path = "/admin/instance/presets/{id}:apply",
    operation_id = "admin_instance_preset_apply",
    tag = "instance",
    params(("id" = String, Path, description = "`local`, `personal` or `company`.")),
    responses((status = 200, description = "What happened to each plugin", body = PresetApplied))
)]
pub(super) async fn apply_preset(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<PresetApplied>, ApiError> {
    service(&st)
        .apply_preset(&ctx, &id)
        .await
        .map(Json)
        .map_err(problem)
}

/// Completes setup: burns the setup links and ends the wizard. Every required step must be done
/// (`409 onboarding_incomplete` with `missing` otherwise). Needs a fresh browser authentication.
#[utoipa::path(
    post,
    path = "/admin/instance/setup:complete",
    operation_id = "admin_instance_setup_complete",
    tag = "instance",
    responses((status = 200, description = "The instance, now complete", body = InstanceView))
)]
pub(super) async fn complete_setup(
    State(st): State<ShellHttp>,
    ctx: Ctx,
) -> Result<Json<InstanceView>, ApiError> {
    service(&st)
        .complete_setup(&ctx)
        .await
        .map(Json)
        .map_err(problem)
}
