//! A person's sign-in methods (OS6g-2, ADR-0120 sections 3 and 5).
//!
//! * `GET /me/sign-in-methods`: the password status, the person's linked identities (by provider
//!   name, never the provider's subject) and the enabled providers they may still link.
//! * `DELETE /me/sign-in-methods/{id}`: unlinks an identity (`google`, or a uuid). A browser
//!   session with a fresh sign-in (`step_up_required`); `409` reason `last_sign_in_method` when it
//!   is the last usable way in; another person's id is `404`.
//! * `POST /me/sign-in-methods/{slug}:link`: starts a link (`slug` is a provider's slug or
//!   `google`). A normal CSRF-protected call that needs a fresh sign-in; it answers the provider's
//!   authorization URL in `start_url` and sets the one-time binding cookie. The web navigates the
//!   browser to it; the shared sign-in callback finishes the link. No `GET` starts anything, so
//!   cross-site navigation cannot link an account, and the response is never replayed (it holds
//!   a one-time state).

use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, Problem};
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_http::{ApiError, ApiRouter, Auth, Ctx, Json};
use wrapt_identity::{Identity, IdentityError};

use super::auth_providers::AuthProviderPreset;

pub(crate) fn routes(identity: Identity) -> ApiRouter {
    let api = ApiRouter::<Identity>::new()
        .routes(routes!(sign_in_methods_list))
        .routes(routes!(sign_in_methods_unlink))
        .routes(routes!(sign_in_methods_link));
    ApiRouter::new().nest("/api/v1", api).with_state(identity)
}

// ------------------------------------------------------------------------------ wire shapes

/// Whether the caller has a password and whether password sign-in is on.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PasswordMethod {
    /// A password is set.
    pub set: bool,
    /// Password sign-in is on for the instance.
    pub enabled: bool,
    /// When the password was set; `null` when none is.
    #[schema(required = true)]
    pub changed_at: Option<Timestamp>,
}

/// A provider identity linked to the caller. The provider's subject is never returned.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LinkedIdentity {
    /// `google` for the Google identity (a fixed string, not a uuid), else the identity's uuid.
    pub id: String,
    /// The provider's display name.
    pub provider_name: String,
    /// The provider's built-in shape, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<AuthProviderPreset>,
    /// When it was linked.
    pub linked_at: Timestamp,
    /// The last sign-in through it, when there was one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_login_at: Option<Timestamp>,
}

/// An enabled provider the caller has not linked yet.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LinkableProvider {
    /// The slug to start a link with.
    pub slug: String,
    /// The provider's display name.
    pub display_name: String,
    /// The provider's built-in shape, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<AuthProviderPreset>,
}

/// `GET /api/v1/me/sign-in-methods`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SignInMethodsView {
    /// The password.
    pub password: PasswordMethod,
    /// The linked identities, oldest first.
    pub identities: Vec<LinkedIdentity>,
    /// The enabled providers the caller may still link.
    pub linkable: Vec<LinkableProvider>,
}

impl From<wrapt_identity::MethodsView> for SignInMethodsView {
    fn from(v: wrapt_identity::MethodsView) -> Self {
        Self {
            password: PasswordMethod {
                set: v.password.set,
                enabled: v.password.enabled,
                changed_at: v.password.changed_at,
            },
            identities: v
                .identities
                .into_iter()
                .map(|i| LinkedIdentity {
                    id: i.id,
                    provider_name: i.provider_name,
                    preset: i.preset.map(Into::into),
                    linked_at: i.linked_at,
                    last_login_at: i.last_login_at,
                })
                .collect(),
            linkable: v
                .linkable
                .into_iter()
                .map(|l| LinkableProvider {
                    slug: l.slug,
                    display_name: l.display_name,
                    preset: l.preset.map(Into::into),
                })
                .collect(),
        }
    }
}

/// The answer of a started link.
#[derive(Clone, Serialize, ToSchema)]
pub struct LinkStarted {
    /// The provider's authorization URL, with its one-time state: the browser navigates to it.
    pub start_url: String,
}

impl std::fmt::Debug for LinkStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkStarted").finish_non_exhaustive()
    }
}

// ------------------------------------------------------------------------------ handlers

/// The caller's sign-in methods.
#[utoipa::path(
    get,
    path = "/me/sign-in-methods",
    operation_id = "me_sign_in_methods_list",
    tag = "platform",
    responses(
        (status = 200, description = "The caller's sign-in methods", body = SignInMethodsView),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn sign_in_methods_list(
    State(identity): State<Identity>,
    cx: Ctx,
) -> Result<Json<SignInMethodsView>, ApiError> {
    Ok(Json(
        identity
            .sign_in_methods()
            .list(&cx)
            .await
            .map_err(problem)?
            .into(),
    ))
}

/// Unlinks a provider identity from the caller. A browser session that signed in within 15
/// minutes; refused when it is the last usable way in.
#[utoipa::path(
    delete,
    path = "/me/sign-in-methods/{id}",
    operation_id = "me_sign_in_methods_unlink",
    tag = "platform",
    params(("id" = String, Path, description = "`google`, or the identity's uuid.")),
    responses(
        (status = 204, description = "The identity is unlinked"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not one of the caller's identities", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "`last_sign_in_method`: it is the caller's last usable way in", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn sign_in_methods_unlink(
    State(identity): State<Identity>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    identity
        .sign_in_methods()
        .unlink(&cx, &id)
        .await
        .map_err(problem)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Starts linking a provider to the caller. A browser session that signed in within 15 minutes.
/// The answer holds the provider's authorization URL and sets the binding cookie; the browser
/// navigates there and the sign-in callback finishes the link. Never replayed under an
/// `Idempotency-Key`: it carries a one-time state.
#[utoipa::path(
    post,
    path = "/me/sign-in-methods/{slug}:link",
    operation_id = "me_sign_in_methods_link",
    tag = "platform",
    params(
        ("slug" = String, Path, description = "A provider's slug, or `google`."),
        ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key; a keyed retry is `409`."),
    ),
    responses(
        (status = 200, description = "Where to send the browser", body = LinkStarted),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "No such enabled provider", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "`already_linked`, or a keyed retry whose original completed (the one-time URL is not replayed)", body = Problem,
            content_type = "application/problem+json"),
        (status = 503, description = "The provider cannot be reached", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn sign_in_methods_link(
    State(identity): State<Identity>,
    cx: Ctx,
    Auth(who): Auth,
    Path(slug): Path<String>,
) -> Result<Response, ApiError> {
    let started = identity
        .sign_in_methods()
        .start_link(&cx, who.credential_id, &slug)
        .await
        .map_err(problem)?;
    let mut response = Json(LinkStarted {
        start_url: started.start_url,
    })
    .into_response();
    let cookie = HeaderValue::from_str(&started.set_cookie)
        .map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
    response.headers_mut().append(header::SET_COOKIE, cookie);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.extensions_mut().insert(OmitStoredBody);
    Ok(response)
}

/// Service errors as problems; a conflict also names its `reason`.
fn problem(error: IdentityError) -> ApiError {
    match error {
        IdentityError::Conflict(reason) => ApiError::from_code(ErrorCode::Conflict)
            .with_detail(format!("conflict: {reason}"))
            .with_extension("reason", reason),
        IdentityError::ServiceUnavailable(reason) => {
            ApiError::from_code(ErrorCode::ServiceUnavailable).with_extension("reason", reason)
        }
        other => ApiError::from(other),
    }
}
