//! `POST /auth/passkey/*` (OS6h, ADR-0120 section 3): the sign-in, registration and step-up
//! ceremonies for the SPA. JSON in, JSON out.
//!
//! Every route answers `404` unless the passkey method is on. Every route refuses a missing or
//! foreign `Origin` like the password routes. Registration and step-up need the session cookie and
//! its CSRF token (the common HTTP layer delegates `/auth` to identity, so it is checked here).
//! Every sign-in and step-up failure answers the same status and body whatever the cause.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use http::request::Parts;
use http::{HeaderValue, StatusCode, header};
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;
use uuid::Uuid;
use webauthn_rs::prelude::{PublicKeyCredential, RegisterPublicKeyCredential};
use wrapt_authz::AuthzError;
use wrapt_core::auth::Credentials;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::{Actor, Ctx};

use super::{Listener, add_cookie, found, json_response, peer_ip, urlencode, user_agent};
use crate::passkey::PasskeyError;
use crate::password::SessionRequest;
use crate::{Authentication, Identity, IdentityError, NewSession, SessionInfo};

fn refuse(status: StatusCode, code: &str) -> Response {
    json_response(status, &json!({"error": code}))
}

fn not_found() -> Response {
    refuse(StatusCode::NOT_FOUND, "not_found")
}

fn forbidden() -> Response {
    refuse(StatusCode::FORBIDDEN, "forbidden")
}

fn invalid() -> Response {
    refuse(StatusCode::BAD_REQUEST, "invalid_request")
}

/// Whether the method is on and the origin usable; a database failure reads as off.
pub(super) async fn available(identity: &Identity) -> bool {
    match identity.passkey_enabled().await {
        Ok(on) => on && identity.passkey_relying_party().is_some(),
        Err(e) => {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: the passkey setting could not be read");
            false
        }
    }
}

/// The body as a JSON object; an empty body is `{}`.
fn object(body: &[u8]) -> Option<serde_json::Map<String, Value>> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Some(serde_json::Map::new());
    }
    match serde_json::from_slice(body).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// The error as an answer. A sign-in or step-up failure never says more than `passkey_failed`.
fn answer(error: IdentityError) -> Response {
    match error {
        IdentityError::Passkey(e) => match e {
            PasskeyError::Disabled | PasskeyError::Unsupported => not_found(),
            PasskeyError::Failed => refuse(StatusCode::BAD_REQUEST, "passkey_failed"),
            PasskeyError::OriginMismatch => {
                refuse(StatusCode::UNPROCESSABLE_ENTITY, "origin_mismatch")
            }
            PasskeyError::InvalidName => refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name"),
            PasskeyError::LimitReached => refuse(StatusCode::CONFLICT, "passkey_limit"),
            PasskeyError::NoPasskey => refuse(StatusCode::CONFLICT, "no_passkey"),
            PasskeyError::LastSignInMethod => refuse(StatusCode::CONFLICT, "last_sign_in_method"),
            PasskeyError::Throttled { retry_after_secs } => {
                let mut response = refuse(StatusCode::TOO_MANY_REQUESTS, "try_again_later");
                if let Ok(value) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                    response.headers_mut().insert(header::RETRY_AFTER, value);
                }
                response
            }
        },
        IdentityError::Authz(AuthzError::StepUpRequired) => {
            refuse(StatusCode::FORBIDDEN, "step_up_required")
        }
        IdentityError::Forbidden(_) => forbidden(),
        IdentityError::Unauthenticated => refuse(StatusCode::UNAUTHORIZED, "unauthenticated"),
        IdentityError::ServiceUnavailable(_) | IdentityError::Db(_) => {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&error), "identity: a passkey request failed");
            refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable")
        }
        other => {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&other), "identity: a passkey request failed");
            refuse(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

/// The new session's cookies and the place to go next.
fn signed_in(ret: &str, session: &NewSession) -> Response {
    add_cookie(
        add_cookie(
            json_response(StatusCode::OK, &json!({"redirect": ret})),
            &session.set_cookie,
        ),
        &session.clear_legacy_cookies,
    )
}

/// The caller's browser session, its request context and the CSRF check, or the refusal to answer.
/// Only the session cookie decides: a stray `Authorization` header cannot change the outcome.
async fn session_caller(
    identity: &Identity,
    parts: &Parts,
) -> Result<(Ctx, SessionInfo), Box<Response>> {
    let resolved = identity
        .resolve(&Credentials {
            listener: Listener::Public,
            session: identity
                .session_cookie_value(&parts.headers)
                .map(str::to_owned),
            authorization: None,
            client_ip: peer_ip(parts),
            sandbox: None,
        })
        .await;
    let (principal, session) = match resolved {
        Ok(Authentication::Session { principal, session }) => (principal, session),
        Ok(_) => {
            return Err(Box::new(refuse(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
            )));
        }
        Err(e) => return Err(Box::new(answer(e))),
    };
    let token_ok = parts
        .headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| bool::from(t.as_bytes().ct_eq(session.csrf_token.as_bytes())));
    if !token_ok || principal.kind != PrincipalKind::Session {
        return Err(Box::new(forbidden()));
    }
    let cx = Ctx::builder(
        Actor::User {
            user_id: principal.user_id,
        },
        principal.clone(),
        identity.clock(),
    )
    .build()
    .map_err(|_| Box::new(refuse(StatusCode::INTERNAL_SERVER_ERROR, "internal")))?;
    Ok((cx, session))
}

fn start_body(challenge_id: Uuid, options: &impl serde::Serialize) -> Response {
    match serde_json::to_value(options) {
        Ok(options) => json_response(
            StatusCode::OK,
            &json!({"challenge_id": challenge_id, "options": options}),
        ),
        Err(_) => refuse(StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
}

/// The ceremony fields of a `finish` body: the challenge, the browser's credential and `return`.
struct Finish<C> {
    challenge_id: Uuid,
    credential: C,
    name: Option<String>,
    ret: Option<String>,
}

fn finish_fields<C: serde::de::DeserializeOwned>(body: &[u8]) -> Option<Finish<C>> {
    let mut map = object(body)?;
    let challenge_id = map.remove("challenge_id")?.as_str()?.parse().ok()?;
    let credential = serde_json::from_value(map.remove("credential")?).ok()?;
    let text = |value: Option<Value>| match value {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s)),
        Some(_) => None,
    };
    Some(Finish {
        challenge_id,
        credential,
        name: text(map.remove("name"))?,
        ret: text(map.remove("return"))?,
    })
}

/// Checks the method and the `Origin` of every route.
async fn gate(identity: &Identity, parts: &Parts) -> Option<Response> {
    if !available(identity).await {
        return Some(not_found());
    }
    if !identity.same_origin(&parts.headers) {
        return Some(forbidden());
    }
    None
}

pub(super) async fn authenticate_start(
    State(identity): State<Identity>,
    parts: Parts,
    _body: Bytes,
) -> Response {
    if let Some(refusal) = gate(&identity, &parts).await {
        return refusal;
    }
    match identity
        .passkeys()
        .start_authentication(peer_ip(&parts))
        .await
    {
        Ok(start) => start_body(start.challenge_id, &start.options),
        Err(e) => answer(e),
    }
}

pub(super) async fn authenticate_finish(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    if let Some(refusal) = gate(&identity, &parts).await {
        return refusal;
    }
    let Some(fields) = finish_fields::<PublicKeyCredential>(&body) else {
        return invalid();
    };
    let ip = peer_ip(&parts);
    let result = identity
        .passkeys()
        .finish_authentication(
            fields.challenge_id,
            &fields.credential,
            &SessionRequest {
                presented: Some(&parts.headers),
                ip,
                user_agent: user_agent(&parts),
            },
        )
        .await;
    match result {
        Ok((session, user_id)) => {
            // A member or admin who has not finished the checklist lands on the welcome page.
            let gated = identity
                .principal_for(user_id, PrincipalKind::Session)
                .await
                .ok()
                .flatten()
                .is_some_and(|p| p.onboarding_pending);
            let ret = if gated {
                "/welcome".to_owned()
            } else {
                identity.return_path(fields.ret.as_deref())
            };
            signed_in(&ret, &session)
        }
        Err(e) => answer(e),
    }
}

pub(super) async fn register_start(
    State(identity): State<Identity>,
    parts: Parts,
    _body: Bytes,
) -> Response {
    if let Some(refusal) = gate(&identity, &parts).await {
        return refusal;
    }
    let (cx, _) = match session_caller(&identity, &parts).await {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    match identity
        .passkeys()
        .start_registration(&cx, peer_ip(&parts))
        .await
    {
        Ok(start) => start_body(start.challenge_id, &start.options),
        Err(e) => answer(e),
    }
}

pub(super) async fn register_finish(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    if let Some(refusal) = gate(&identity, &parts).await {
        return refusal;
    }
    let (cx, _) = match session_caller(&identity, &parts).await {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    let Some(fields) = finish_fields::<RegisterPublicKeyCredential>(&body) else {
        return invalid();
    };
    match identity
        .passkeys()
        .finish_registration(
            &cx,
            fields.challenge_id,
            fields.name.as_deref(),
            &fields.credential,
        )
        .await
    {
        Ok(view) => json_response(
            StatusCode::OK,
            &json!({
                "id": view.id,
                "name": view.name,
                "created_at": view.created_at,
                "last_used_at": view.last_used_at,
            }),
        ),
        Err(e) => answer(e),
    }
}

pub(super) async fn step_up_start(
    State(identity): State<Identity>,
    parts: Parts,
    _body: Bytes,
) -> Response {
    if let Some(refusal) = gate(&identity, &parts).await {
        return refusal;
    }
    let (cx, _) = match session_caller(&identity, &parts).await {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    match identity
        .passkeys()
        .start_step_up(&cx, peer_ip(&parts))
        .await
    {
        Ok(start) => start_body(start.challenge_id, &start.options),
        Err(e) => answer(e),
    }
}

pub(super) async fn step_up_finish(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    if let Some(refusal) = gate(&identity, &parts).await {
        return refusal;
    }
    let (cx, session) = match session_caller(&identity, &parts).await {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    let Some(fields) = finish_fields::<PublicKeyCredential>(&body) else {
        return invalid();
    };
    let result = identity
        .passkeys()
        .finish_step_up(
            &cx,
            session.id,
            fields.challenge_id,
            &fields.credential,
            &SessionRequest {
                presented: Some(&parts.headers),
                ip: peer_ip(&parts),
                user_agent: user_agent(&parts),
            },
        )
        .await;
    match result {
        Ok(new) => signed_in(&identity.return_path(fields.ret.as_deref()), &new),
        Err(e) => answer(e),
    }
}

/// The step-up entry point's redirect (plan P16): when the request's session belongs to a person
/// with a passkey and the method is on, the SPA's confirm page (`/login/confirm`) runs the passkey
/// step-up and follows `ret`. `None` leaves the server's own confirmation as it was.
pub(super) async fn confirm_redirect(
    identity: &Identity,
    parts: &Parts,
    ret: &str,
) -> Option<Response> {
    if !available(identity).await {
        return None;
    }
    let resolved = identity
        .resolve(&Credentials {
            listener: Listener::Public,
            session: identity
                .session_cookie_value(&parts.headers)
                .map(str::to_owned),
            authorization: None,
            client_ip: peer_ip(parts),
            sandbox: None,
        })
        .await
        .ok()?;
    let Authentication::Session { principal, .. } = resolved else {
        return None;
    };
    if !identity.has_passkey(principal.user_id).await.ok()? {
        return None;
    }
    Some(found(&format!("/login/confirm?return={}", urlencode(ret))))
}

/// The session's person when it holds a passkey and the method is usable, for the server's
/// step-up page (OS6g-4): the session's CSRF token and whether the person has another way to sign
/// in again on that page (a password they set, a linked identity, the email link).
pub(super) struct StepUpPerson {
    pub csrf: String,
    pub alternatives: bool,
}

pub(super) async fn step_up_person(
    identity: &Identity,
    parts: &Parts,
    providers: &[crate::providers::AuthProvider],
) -> Option<StepUpPerson> {
    if !available(identity).await {
        return None;
    }
    let resolved = identity
        .resolve(&Credentials {
            listener: Listener::Public,
            session: identity
                .session_cookie_value(&parts.headers)
                .map(str::to_owned),
            authorization: None,
            client_ip: peer_ip(parts),
            sandbox: None,
        })
        .await
        .ok()?;
    let Authentication::Session { principal, session } = resolved else {
        return None;
    };
    if !identity.has_passkey(principal.user_id).await.ok()? {
        return None;
    }
    let alternatives = identity
        .has_step_up_alternative(principal.user_id, providers)
        .await
        .ok()?;
    Some(StepUpPerson {
        csrf: session.csrf_token,
        alternatives,
    })
}
