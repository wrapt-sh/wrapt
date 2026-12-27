//! The first-run gate (ADR-0109 §4): one layer that refuses everything a person who has not
//! finished the onboarding checklist may not do.
//!
//! The layer reads the principal the authentication layer resolved. A principal whose
//! [`onboarding_pending`](wrapt_core::principal::Principal::onboarding_pending) flag is set (a
//! session, a personal access token or an agent token of a gated user) is refused with
//! `403 onboarding_required` on every route that is not in [`ALLOW_LIST`]. Anonymous requests and
//! everyone else pass untouched.
//!
//! [`apply`] adds the layer to a router before [`layers::apply`](crate::layers::apply) wraps it,
//! so the layer runs after authentication, covers the routes of every merged router (`/auth`,
//! `/mcp`, the realtime upgrade) and sees the matched route template, never the raw path.

use axum::Router;
use axum::extract::{MatchedPath, Request};
use axum::middleware::{Next, from_fn};
use axum::response::Response;
use wrapt_core::ErrorCode;

use crate::auth::Authentication;
use crate::context::RequestInfo;
use crate::error::ApiError;
use crate::layers::reject;

/// The `(method, route template)` pairs a pending person may call: ADR-0109 §4's table, plus
/// `GET /auth/google`, `GET /auth/oidc/{slug}` (with their callbacks) and `GET /auth/login` (the
/// step-up sign-in that connection changes need), the email link's step-up (OS6g-5: the request
/// that mails the caller's own address, and the confirm page and post; never
/// `POST /auth/magic-link/request`, which takes an address in its body)
/// and the realtime upgrade, whose handshake closes a pending session's socket by itself.
///
/// The CLI login (`/auth/cli/*`) and `POST /api/v1/auth/token` are deliberately absent.
pub const ALLOW_LIST: &[(&str, &str)] = &[
    // The SPA's start, sign-in and sign-out.
    ("GET", "/api/v1/bootstrap"),
    ("GET", "/api/v1/me"),
    ("GET", "/auth/login"),
    ("GET", "/auth/google"),
    ("GET", "/auth/callback"),
    // A generic OIDC provider's step-up and its callback (OS6b, ADR-0120 section 3).
    ("GET", "/auth/oidc/{slug}"),
    ("GET", "/auth/oidc/{slug}/callback"),
    // The password session's step-up (ADR-0120 section 3): never credential issuance.
    ("POST", "/auth/password/step-up"),
    // The passkey step-up of a person with a passkey (OS6h): never credential issuance.
    ("POST", "/auth/passkey/step-up/start"),
    ("POST", "/auth/passkey/step-up/finish"),
    // The email link's step-up (OS6g-5, option A): a pending person
    // may use it to confirm it is them, and for nothing else. The request has no address field.
    ("POST", "/auth/magic-link/step-up"),
    ("GET", "/auth/magic-link/confirm"),
    ("POST", "/auth/magic-link/confirm"),
    ("POST", "/auth/logout"),
    ("POST", "/auth/invite/preview"),
    ("POST", "/auth/invite/start"),
    ("GET", "/auth/invite/retry"),
    // The checklist itself.
    ("GET", "/api/v1/onboarding"),
    ("POST", "/api/v1/onboarding:complete"),
    ("POST", "/api/v1/onboarding/steps/{id}:tick"),
    // The connect, reconnect and disconnect journey of My connections.
    ("GET", "/api/v1/integrations/catalog"),
    ("GET", "/api/v1/integrations/connections"),
    ("POST", "/api/v1/integrations/connections:connect"),
    ("POST", "/api/v1/integrations/connections/{id}:connect"),
    ("POST", "/api/v1/integrations/connections/{id}:disconnect"),
    ("GET", "/api/v1/integrations/oauth/callback"),
    // The upgrade passes; the handshake closes a pending session's socket with `4401`.
    ("GET", "/api/v1/ws"),
];

/// The public template of a matched internal one: an item action is registered at
/// `<item>/__wrapt_action__/<action>` and is public as `<item>:<action>`.
#[must_use]
pub fn public_template(matched: &str) -> String {
    matched.replace("/__wrapt_action__/", ":")
}

/// Whether `method` on the route `template` is on the [`ALLOW_LIST`].
#[must_use]
pub fn is_allowed(method: &str, template: &str) -> bool {
    let template = public_template(template);
    ALLOW_LIST
        .iter()
        .any(|(m, t)| *m == method && *t == template)
}

/// Adds the gate to `router`. Call it on the merged router, before `layers::apply`.
pub fn apply(router: Router) -> Router {
    router.layer(from_fn(gate))
}

async fn gate(request: Request, next: Next) -> Response {
    let pending = matches!(
        request.extensions().get::<Authentication>(),
        Some(Authentication::Authenticated(who)) if who.principal.onboarding_pending
    );
    if pending {
        // A matched route always has a template; the stack's 404 fallback (no handler) is not
        // layered, and an empty template is on no list.
        let template = request
            .extensions()
            .get::<MatchedPath>()
            .map_or("", MatchedPath::as_str);
        if !is_allowed(request.method().as_str(), template) {
            let info = request.extensions().get::<RequestInfo>().cloned();
            return reject(
                info.as_ref(),
                ApiError::from_code(ErrorCode::OnboardingRequired)
                    .with_detail("Finish setting up your account before using Wrapt."),
            );
        }
    }
    next.run(request).await
}
