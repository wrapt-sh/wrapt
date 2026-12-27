//! The first-run checklist handlers (ADR-0109, plan OB1 section 3.3).

use axum::extract::{Path, State};
use serde_json::json;
use wrapt_core::{ErrorCode, Problem};
use wrapt_http::{ApiError, Ctx, Json};

use super::ShellHttp;
use super::dto::{OnboardingPolicyBody, OnboardingStepsList, OnboardingTickBody};
use crate::onboarding::{self, OnboardingError, OnboardingStepAdminView, OnboardingView};

fn problem(error: OnboardingError) -> ApiError {
    match error {
        OnboardingError::Shell(e) => e.into(),
        OnboardingError::Identity(e) => e.into(),
        OnboardingError::Integrations(e) => e.into(),
        OnboardingError::Incomplete(missing) => ApiError::new(
            Problem::new(ErrorCode::OnboardingIncomplete)
                .detail("Finish the required steps first.")
                .extension("missing", json!(missing)),
        ),
        OnboardingError::UnknownStep(_) => {
            ApiError::new(Problem::new(ErrorCode::NotFound).detail("No such onboarding step."))
        }
        OnboardingError::NotTickable(step) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!(
                    "Step `{step}` cannot be ticked; only `granola` can."
                ))
                .field_error(wrapt_core::FieldError::new(
                    "/id",
                    "not_tickable",
                    "Only the optional `granola` step is self-reported.",
                )),
        ),
    }
}

/// The caller's first-run checklist.
#[utoipa::path(
    get,
    path = "/onboarding",
    operation_id = "onboarding_get",
    tag = "onboarding",
    responses((status = 200, description = "The checklist", body = OnboardingView))
)]
pub(super) async fn get(
    State(st): State<ShellHttp>,
    ctx: Ctx,
) -> Result<Json<OnboardingView>, ApiError> {
    onboarding::get(&st.deps, &ctx)
        .await
        .map(Json)
        .map_err(problem)
}

/// Finishes the checklist once every required step is connected; lifts the first-run gate.
/// A step that is not done answers `409 onboarding_incomplete` with the ids in `missing`.
#[utoipa::path(
    post,
    path = "/onboarding:complete",
    operation_id = "onboarding_complete",
    tag = "onboarding",
    responses((status = 200, description = "The checklist, now done", body = OnboardingView))
)]
pub(super) async fn complete(
    State(st): State<ShellHttp>,
    ctx: Ctx,
) -> Result<Json<OnboardingView>, ApiError> {
    onboarding::complete(&st.deps, &ctx)
        .await
        .map(Json)
        .map_err(problem)
}

/// Records or clears that the caller shared their Granola notes (a self-report).
#[utoipa::path(
    post,
    path = "/onboarding/steps/{id}:tick",
    operation_id = "onboarding_tick_step",
    tag = "onboarding",
    params(("id" = String, Path, description = "The step id; only `granola`.")),
    request_body = OnboardingTickBody,
    responses((status = 200, description = "The checklist", body = OnboardingView))
)]
pub(super) async fn tick(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<OnboardingTickBody>,
) -> Result<Json<OnboardingView>, ApiError> {
    onboarding::tick(&st.deps, &ctx, &id, body.done.unwrap_or(true))
        .await
        .map(Json)
        .map_err(problem)
}

/// Every onboarding step with the instance policy (admin only).
#[utoipa::path(
    get,
    path = "/admin/onboarding/steps",
    operation_id = "admin_onboarding_steps_list",
    tag = "onboarding",
    responses((status = 200, description = "The steps", body = OnboardingStepsList))
)]
pub(super) async fn admin_list(
    State(st): State<ShellHttp>,
    ctx: Ctx,
) -> Result<Json<OnboardingStepsList>, ApiError> {
    onboarding::admin_list(&st.deps, &ctx)
        .await
        .map(|items| Json(OnboardingStepsList { items }))
        .map_err(problem)
}

/// Sets a step's policy: `required`, `optional` or `off`. Admin only, and needs a fresh browser
/// authentication (`step_up_required` otherwise); a personal access token is refused.
#[utoipa::path(
    patch,
    path = "/admin/onboarding/steps/{id}",
    operation_id = "admin_onboarding_step_update",
    tag = "onboarding",
    params(("id" = String, Path, description = "The step id.")),
    request_body = OnboardingPolicyBody,
    responses((status = 200, description = "The updated step", body = OnboardingStepAdminView))
)]
pub(super) async fn admin_update(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<OnboardingPolicyBody>,
) -> Result<Json<OnboardingStepAdminView>, ApiError> {
    let Some(policy) = onboarding::StepPolicy::parse(&body.policy) else {
        return Err(ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail("The policy must be `required`, `optional` or `off`.")
                .field_error(wrapt_core::FieldError::new(
                    "/policy",
                    "invalid_value",
                    "Use `required`, `optional` or `off`.",
                )),
        ));
    };
    onboarding::set_policy(&st.deps, &ctx, &id, policy)
        .await
        .map(Json)
        .map_err(problem)
}
