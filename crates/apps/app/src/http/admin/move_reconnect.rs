//! The reconnect list of a moved server (OV4g plan D6, D11): what still holds the old address,
//! each item with its fix, marking one fixed, the post-move provider test, and the paired
//! runners' follow state. Administrators only; the writes need a recent sign-in. An agent or a
//! personal access token never reaches these routes. The list carries webhook endpoint tokens, so
//! it is never cached.

use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::{ErrorCode, Problem};
use wrapt_db::Tx;
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_http::{ApiError, Ctx, Json};

use crate::Platform;
use crate::relocation::reconnect::{MoveReconnectItem, ReconnectError};

pub(super) fn routes(platform: Platform) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<Platform>::new()
        .routes(routes!(admin_move_reconnect))
        .routes(routes!(admin_move_reconnect_done))
        .routes(routes!(admin_move_reconnect_test));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(platform)
}

/// Where the browser goes to approve a provider check.
#[derive(Serialize, ToSchema)]
struct MoveReconnectTestView {
    /// The provider's authorization address, with this server's own callback.
    authorize_url: String,
}

fn problem(error: ReconnectError) -> ApiError {
    match error {
        ReconnectError::NotFound => ApiError::from_code(ErrorCode::NotFound),
        ReconnectError::NotTestable => ApiError::from_code(ErrorCode::Conflict)
            .with_detail("That provider is not set up on this server, so it cannot be tested.")
            .with_extension("reason", "provider_not_testable"),
        ReconnectError::Refused => ApiError::from_code(ErrorCode::Forbidden),
        ReconnectError::Unavailable => ApiError::from_code(ErrorCode::ServiceUnavailable),
    }
}

fn no_store<T: Serialize>(body: T) -> Response {
    let mut response = Json(body).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // A webhook path carries its endpoint token: an idempotent replay never keeps it.
    response.extensions_mut().insert(OmitStoredBody);
    response
}

/// What still holds the old address after a move, and where the paired runners stand. Empty on a
/// server that never received a move, and 30 days after the move.
#[utoipa::path(get, path = "/admin/move/reconnect", operation_id = "admin_move_reconnect", tag = "admin",
    responses((status = 200, description = "The reconnect list", body = crate::relocation::reconnect::MoveReconnectView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access required", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_reconnect(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Response, ApiError> {
    require_admin(cx.principal())?;
    let view = platform.move_reconnect(&cx).await.map_err(problem)?;
    Ok(no_store(view))
}

/// Marks an item fixed: the address was changed at the provider, which this server cannot check.
#[utoipa::path(post, path = "/admin/move/reconnect/{item}:done", operation_id = "admin_move_reconnect_done", tag = "admin",
    params(("item" = String, Path, description = "The item's key")),
    responses((status = 200, description = "The item", body = MoveReconnectItem),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "Not an item of the list", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_reconnect_done(
    State(platform): State<Platform>,
    cx: Ctx,
    Path(item): Path<String>,
) -> Result<Response, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let marked = platform
        .move_reconnect_done(&cx, &item)
        .await
        .map_err(problem)?;
    let mut tx = Tx::begin(&platform.db, wrapt_events::AUDIT_SCHEMA, &cx).await?;
    super::audit_change(
        &mut tx,
        &cx,
        "move.reconnect_done",
        json!({"item": marked.key, "kind": marked.kind}),
    )
    .await?;
    tx.commit().await?;
    // Marking it fixed changes the item's state: answer the list's view of it.
    let current = platform
        .move_reconnect(&cx)
        .await
        .map_err(problem)?
        .items
        .into_iter()
        .find(|i| i.key == marked.key)
        .unwrap_or(marked);
    Ok(no_store(current))
}

/// Starts the post-move test of a sign-in provider: an ordinary authorization at this server's
/// own callback, which signs nobody in and records whether the provider accepted it.
#[utoipa::path(post, path = "/admin/move/reconnect/{item}:test", operation_id = "admin_move_reconnect_test", tag = "admin",
    params(("item" = String, Path, description = "The item's key, a sign-in provider")),
    responses((status = 200, description = "Where to approve the test", body = MoveReconnectTestView),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "Not a sign-in item of the list", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "provider_not_testable", body = Problem, content_type = "application/problem+json"),
    (status = 503, description = "A service did not answer", body = Problem, content_type = "application/problem+json")))]
async fn admin_move_reconnect_test(
    State(platform): State<Platform>,
    cx: Ctx,
    Path(item): Path<String>,
) -> Result<Response, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let authorize_url = platform
        .move_reconnect_test(&cx, &item)
        .await
        .map_err(problem)?;
    Ok(no_store(MoveReconnectTestView { authorize_url }))
}
