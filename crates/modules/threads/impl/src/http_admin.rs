//! The administrators' per-person kill switch over REST (plan D13, D20).

use std::sync::Arc;

use axum::extract::State;
use utoipa_axum::routes;
use wrapt_http::{ApiError, Ctx, IdempotencyKey, Json};
use wrapt_threads_api::{FreezeUser, ThreadsAdminService, UnfreezeUser, UserFreezeView};

use crate::http::{Valid, problem};
use crate::service::Service;

/// Stops a person's threads and refuses their new starts (administrators, recent sign-in).
#[utoipa::path(post, path = "/admin/threads:freezeUser", operation_id = "threads_freeze_user", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = FreezeUser,
    responses((status = 200, description = "The person's freeze", body = UserFreezeView)))]
pub(crate) async fn freeze_user(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<FreezeUser>>,
) -> Result<Json<UserFreezeView>, ApiError> {
    let admin: Arc<dyn ThreadsAdminService> = Arc::new(s);
    admin
        .freeze_user(&cx, body)
        .await
        .map(Json)
        .map_err(problem)
}

/// Lifts a person's freeze; their stopped threads stay suspended.
#[utoipa::path(post, path = "/admin/threads:unfreezeUser", operation_id = "threads_unfreeze_user", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = UnfreezeUser,
    responses((status = 200, description = "The person's freeze", body = UserFreezeView)))]
pub(crate) async fn unfreeze_user(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<UnfreezeUser>>,
) -> Result<Json<UserFreezeView>, ApiError> {
    let admin: Arc<dyn ThreadsAdminService> = Arc::new(s);
    admin
        .unfreeze_user(&cx, body)
        .await
        .map(Json)
        .map_err(problem)
}

pub(crate) fn add(api: wrapt_http::ApiRouter<Service>) -> wrapt_http::ApiRouter<Service> {
    api.routes(routes!(freeze_user))
        .routes(routes!(unfreeze_user))
}
