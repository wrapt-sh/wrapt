//! The Web Push handlers (OS3f, ADR-0116): a person's own browser subscriptions, the public VAPID
//! key and the title setting. No response carries an endpoint or a key.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_http::{ApiError, Ctx, IdempotencyKey, Json};

use super::ShellHttp;
use super::dto::{
    PushConfigDto, PushConfigPatchBody, PushRemoveBody, PushSubscriptionBody, PushSubscriptionDto,
};
use crate::access::{Level, require_personal};
use crate::push::{self, NewSubscription, PushError, PushPolicy, Upserted};
use wrapt_core::id::UserId;
use wrapt_core::principal::PrincipalKind;
use wrapt_shell_api::ShellError;

fn invalid(pointer: &str, message: &str) -> ApiError {
    ApiError::new(
        Problem::new(ErrorCode::ValidationFailed)
            .detail("1 field(s) are invalid.")
            .field_error(FieldError::new(pointer, "invalid", message)),
    )
}

/// Decodes a base64url member of exactly `len` bytes.
fn key_bytes(pointer: &str, text: &str, len: usize) -> Result<Vec<u8>, ApiError> {
    let bytes = B64
        .decode(text.trim_end_matches('='))
        .map_err(|_| invalid(pointer, "Expected base64url."))?;
    if bytes.len() == len {
        Ok(bytes)
    } else {
        Err(invalid(pointer, &format!("Expected {len} bytes.")))
    }
}

/// The caller as a person in a browser session. Delivery acts with the person's full session
/// rights, so a token (PAT, service account, ticket) with a narrower reach must not enrol a
/// device, whatever its scopes: only a session principal passes. Agents are refused as always.
fn person(ctx: &Ctx, level: Level) -> Result<UserId, ApiError> {
    require_personal(ctx, level)?;
    if ctx.principal().kind != PrincipalKind::Session {
        return Err(ShellError::Forbidden.into());
    }
    Ok(ctx.actor().user_id())
}

async fn config(st: &ShellHttp, ctx: &Ctx) -> Result<PushConfigDto, ApiError> {
    let user = person(ctx, Level::Read)?;
    let key = push::active_key(&st.deps).await?;
    Ok(PushConfigDto {
        vapid_public_key: B64.encode(&key.public_key),
        enabled: push::push_enabled(&st.deps, user).await?,
        title: push::push_title(&st.deps, user).await?,
    })
}

/// The public key to subscribe with and the caller's push settings. The key pair is created on
/// the first call; the private half is never returned.
#[utoipa::path(
    get,
    path = "/me/push-config",
    operation_id = "push_config_get",
    tag = "push",
    responses((status = 200, description = "The push configuration", body = PushConfigDto))
)]
pub(super) async fn get(
    State(st): State<ShellHttp>,
    ctx: Ctx,
) -> Result<Json<PushConfigDto>, ApiError> {
    config(&st, &ctx).await.map(Json)
}

/// Changes the caller's push title setting (an RFC 7396 merge patch). Push is turned on only by
/// subscribing a device.
#[utoipa::path(
    patch,
    path = "/me/push-config",
    operation_id = "push_config_update",
    tag = "push",
    request_body(content(
        (PushConfigPatchBody = "application/merge-patch+json"),
        (PushConfigPatchBody = "application/json"),
    )),
    responses((status = 200, description = "The push configuration after the change", body = PushConfigDto))
)]
pub(super) async fn update(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Json(body): Json<PushConfigPatchBody>,
) -> Result<Json<PushConfigDto>, ApiError> {
    let user = person(&ctx, Level::Write)?;
    if let Some(title) = body.title.as_deref() {
        if !matches!(title, "generic" | "item") {
            return Err(invalid("/title", "Expected `generic` or `item`."));
        }
        push::set_push_title(&st.deps, user, title).await?;
    }
    config(&st, &ctx).await.map(Json)
}

/// Registers the caller's browser for push, or updates the registration for the same endpoint
/// (`201` new, `200` repeat). The `vapid_public_key` must be the active key; after a rotation it
/// answers `409 push.key_changed` and the client fetches `push-config` and subscribes again.
#[utoipa::path(
    post,
    path = "/me/push-subscriptions",
    operation_id = "push_subscription_upsert",
    tag = "push",
    params(("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome.")),
    request_body = PushSubscriptionBody,
    responses(
        (status = 201, description = "A new subscription", body = PushSubscriptionDto),
        (status = 200, description = "The existing subscription was updated", body = PushSubscriptionDto),
    )
)]
pub(super) async fn upsert(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    _key: IdempotencyKey,
    Json(body): Json<PushSubscriptionBody>,
) -> Result<Response, ApiError> {
    let user = person(&ctx, Level::Write)?;
    push::validate_endpoint(&body.endpoint, &PushPolicy::strict())
        .map_err(|e| invalid("/endpoint", e.0))?;
    let new = NewSubscription {
        p256dh: key_bytes("/p256dh", &body.p256dh, 65)?,
        auth: key_bytes("/auth", &body.auth, 16)?,
        vapid_public_key: key_bytes("/vapid_public_key", &body.vapid_public_key, 65)?,
        endpoint: body.endpoint,
        user_agent: body
            .user_agent
            .map(|u| u.trim().chars().take(200).collect::<String>())
            .filter(|u| !u.is_empty()),
    };
    let upserted = match push::upsert(&st.deps, user, new).await {
        Ok(u) => u,
        Err(PushError::KeyChanged) => {
            return Err(ApiError::new(Problem::new(ErrorCode::PushKeyChanged)));
        }
        Err(PushError::Shell(e)) => return Err(e.into()),
    };
    // The first device opts the person in; later ones leave the preference (and its version) alone.
    if !push::push_enabled(&st.deps, user).await? {
        push::set_push_enabled(&st.deps, user, true).await?;
    }
    let (status, id) = match upserted {
        Upserted::Created(id) => (StatusCode::CREATED, id),
        Upserted::Updated(id) => (StatusCode::OK, id),
    };
    Ok((status, Json(PushSubscriptionDto { id })).into_response())
}

/// Removes the caller's registration for an endpoint. Always `204`: an unknown endpoint, or
/// another person's, is not told apart.
#[utoipa::path(
    post,
    path = "/me/push-subscriptions:remove",
    operation_id = "push_subscription_remove",
    tag = "push",
    request_body = PushRemoveBody,
    responses((status = 204, description = "Removed, or there was nothing to remove"))
)]
pub(super) async fn remove(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Json(body): Json<PushRemoveBody>,
) -> Result<StatusCode, ApiError> {
    let user = person(&ctx, Level::Write)?;
    push::remove(&st.deps, user, &body.endpoint).await?;
    Ok(StatusCode::NO_CONTENT)
}
