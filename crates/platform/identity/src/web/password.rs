//! `POST /auth/password/sign-in` and `POST /auth/password/step-up` (OS6a, ADR-0120 section 3).
//!
//! Both answer `404` unless `[identity.password] enabled`. Both refuse a missing or foreign
//! `Origin` (the same-origin check of every `/auth` form). The step-up needs the session's CSRF token (the common
//! HTTP layer delegates `/auth` to identity, so it is checked here). A request is a urlencoded form
//! (a page's own form) or JSON; the answer is a `303` for a form and `{"redirect": ...}` for JSON.
//! Every wrong-credential cause answers the same status and body.

use std::collections::HashMap;
use std::fmt;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use http::request::Parts;
use http::{HeaderValue, StatusCode, header};
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;
use wrapt_core::auth::Credentials;
use wrapt_core::principal::PrincipalKind;

use super::{
    Listener, add_cookie, error_page, form_map, html, json_response, peer_ip, redirect, user_agent,
};
use crate::password::{PasswordAttempt, SessionRequest, SignInFailure};
use crate::{Authentication, Identity, IdentityError};

/// The fields a request may carry. The password is never formatted.
#[derive(Default)]
struct Fields {
    email: String,
    password: String,
    ret: Option<String>,
    csrf: Option<String>,
}

impl fmt::Debug for Fields {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fields").finish_non_exhaustive()
    }
}

fn wants_json(parts: &Parts) -> bool {
    parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("json"))
}

/// The request's fields, or `None` for a body that is not valid.
fn parse(json: bool, body: &[u8]) -> Option<Fields> {
    if json {
        let value: Value = serde_json::from_slice(body).ok()?;
        let object = value.as_object()?;
        let text = |name: &str| match object.get(name) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(s)) => Some(Some(s.clone())),
            Some(_) => None,
        };
        Some(Fields {
            email: text("email")?.unwrap_or_default(),
            password: text("password")?.unwrap_or_default(),
            ret: text("return")?,
            csrf: text("csrf")?,
        })
    } else {
        let mut form: HashMap<String, String> = form_map(body);
        Some(Fields {
            email: form.remove("email").unwrap_or_default(),
            password: form.remove("password").unwrap_or_default(),
            ret: form.remove("return"),
            csrf: form.remove("csrf"),
        })
    }
}

/// A failure answer: JSON `{"error": code}` for a JSON request, a page for a form.
fn refuse(json: bool, status: StatusCode, code: &str, message: &str) -> Response {
    if json {
        json_response(status, &json!({"error": code}))
    } else {
        error_page(status, message)
    }
}

fn not_found() -> Response {
    html::page(
        StatusCode::NOT_FOUND,
        "Not found",
        "<p>There is nothing here.</p>",
    )
}

const INVALID: &str = "The email address or password is not right.";
const LATER: &str = "Too many attempts. Try again later.";
/// Whether password sign-in is on: the registry row's explicit value, else the configuration
/// flag (OS6b). A database failure reads as off: the routes answer `404`.
pub(super) async fn password_on(identity: &Identity) -> bool {
    match identity.password_enabled().await {
        Ok(on) => on,
        Err(e) => {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: the password setting could not be read");
            false
        }
    }
}

const RETRY: &str = "Something went wrong. Try again.";

fn throttled(json: bool, retry_after_secs: i64) -> Response {
    let mut response = refuse(
        json,
        StatusCode::TOO_MANY_REQUESTS,
        "try_again_later",
        LATER,
    );
    if let Ok(value) = HeaderValue::from_str(&retry_after_secs.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

fn failure_response(json: bool, failure: SignInFailure, bad: StatusCode) -> Response {
    match failure {
        SignInFailure::Failed => refuse(json, bad, "invalid_credentials", INVALID),
        SignInFailure::Throttled { retry_after_secs } => throttled(json, retry_after_secs),
        SignInFailure::Unsupported => refuse(
            json,
            StatusCode::FORBIDDEN,
            "step_up_unavailable",
            "This session cannot be confirmed with a password.",
        ),
        SignInFailure::Error(e) => {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: password sign-in failed");
            match e {
                IdentityError::ServiceUnavailable(_) | IdentityError::Db(_) => refuse(
                    json,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "The service is unavailable. Try again.",
                ),
                _ => refuse(json, StatusCode::INTERNAL_SERVER_ERROR, "internal", RETRY),
            }
        }
    }
}

fn success(json: bool, ret: &str, session: &crate::NewSession) -> Response {
    let response = if json {
        json_response(StatusCode::OK, &json!({"redirect": ret}))
    } else {
        redirect(ret)
    };
    add_cookie(
        add_cookie(response, &session.set_cookie),
        &session.clear_legacy_cookies,
    )
}

pub(super) async fn sign_in(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    if !password_on(&identity).await {
        return not_found();
    }
    let json = wants_json(&parts);
    if !identity.same_origin(&parts.headers) {
        return refuse(
            json,
            StatusCode::FORBIDDEN,
            "forbidden",
            "The request was refused.",
        );
    }
    let Some(fields) = parse(json, &body) else {
        return refuse(
            json,
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "The request is not valid.",
        );
    };
    let ip = peer_ip(&parts);
    let result = identity
        .passwords()
        .sign_in(
            &PasswordAttempt {
                email: &fields.email,
                password: &fields.password,
                ip,
            },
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
            success(json, &ret, &session)
        }
        Err(failure) => failure_response(json, failure, StatusCode::UNAUTHORIZED),
    }
}

pub(super) async fn step_up(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    if !password_on(&identity).await {
        return not_found();
    }
    let json = wants_json(&parts);
    if !identity.same_origin(&parts.headers) {
        return refuse(
            json,
            StatusCode::FORBIDDEN,
            "forbidden",
            "The request was refused.",
        );
    }
    // Only the session cookie decides: a stray `Authorization` header cannot change the outcome.
    let resolved = identity
        .resolve(&Credentials {
            listener: Listener::Public,
            session: identity
                .session_cookie_value(&parts.headers)
                .map(str::to_owned),
            authorization: None,
            client_ip: peer_ip(&parts),
            sandbox: None,
        })
        .await;
    let (principal, session) = match resolved {
        Ok(Authentication::Session { principal, session }) => (principal, session),
        Ok(_) => {
            return refuse(
                json,
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "Sign in first.",
            );
        }
        Err(e) => return failure_response(json, SignInFailure::Error(e), StatusCode::UNAUTHORIZED),
    };
    let Some(fields) = parse(json, &body) else {
        return refuse(
            json,
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "The request is not valid.",
        );
    };
    let sent = parts
        .headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .or(fields.csrf.clone());
    let token_ok =
        sent.is_some_and(|t| bool::from(t.as_bytes().ct_eq(session.csrf_token.as_bytes())));
    if !token_ok {
        return refuse(
            json,
            StatusCode::FORBIDDEN,
            "forbidden",
            "The request was refused.",
        );
    }
    let ip = peer_ip(&parts);
    let result = identity
        .passwords()
        .step_up(
            principal.user_id,
            session.id,
            &fields.password,
            &SessionRequest {
                presented: Some(&parts.headers),
                ip,
                user_agent: user_agent(&parts),
            },
        )
        .await;
    match result {
        Ok(new) => {
            let ret = identity.return_path(fields.ret.as_deref());
            success(json, &ret, &new)
        }
        // The session itself is fine, so a wrong password is `403`, not the `401` of a sign-out.
        Err(failure) => failure_response(json, failure, StatusCode::FORBIDDEN),
    }
}

// --- pages ----------------------------------------------------------------------------------

/// The sign-in form of the password method, shown only when it is enabled.
pub(super) fn sign_in_form(ret: &str) -> String {
    format!(
        "<form method=\"post\" action=\"/auth/password/sign-in\">\
         <label>Email<input name=\"email\" type=\"email\" autocomplete=\"username\" required></label>\
         <label>Password<input name=\"password\" type=\"password\" autocomplete=\"current-password\" required></label>\
         <input type=\"hidden\" name=\"return\" value=\"{}\">\
         <button type=\"submit\">Sign in</button></form>",
        html::escape(ret)
    )
}

/// The "Forgot your password?" form of the server-rendered sign-in page: it posts the address to
/// the reset request and works without a script.
pub(super) fn forgot_form() -> String {
    "<form method=\"post\" action=\"/auth/password/reset-request\">\
     <p>Forgot your password?</p>\
     <label>Email<input name=\"email\" type=\"email\" autocomplete=\"username\" required></label>\
     <button type=\"submit\" class=\"secondary\">Send me a reset link</button></form>"
        .to_owned()
}

/// The script of the passkey button: a static file, never built from request data (the CSRF token
/// and the return path reach it through the button's `data-` attributes).
pub(super) const STEP_UP_PASSKEY_SCRIPT: &str = include_str!("step_up_passkey.js");

/// The page that asks a password session for its password again. With `passkey`, a person who
/// holds a passkey can confirm with it instead (OS6g-3).
pub(super) fn step_up_page(ret: &str, csrf: &str, passkey: bool) -> Response {
    let mut body = format!(
        "<p>Enter your password to continue.</p>\
         <form method=\"post\" action=\"/auth/password/step-up\">\
         <label>Password<input name=\"password\" type=\"password\" autocomplete=\"current-password\" required></label>\
         <input type=\"hidden\" name=\"csrf\" value=\"{}\">\
         <input type=\"hidden\" name=\"return\" value=\"{}\">\
         <button type=\"submit\">Confirm</button></form>",
        html::escape(csrf),
        html::escape(ret)
    );
    if !passkey {
        return html::page(StatusCode::OK, "Confirm your password", &body);
    }
    body.push_str(&format!(
        "<button type=\"button\" class=\"secondary\" id=\"passkey\" data-csrf=\"{}\" data-return=\"{}\">Use a passkey</button>\
         <p id=\"passkey-error\" role=\"status\" hidden></p>",
        html::escape(csrf),
        html::escape(ret)
    ));
    html::page_with_script(
        StatusCode::OK,
        "Confirm your password",
        &body,
        STEP_UP_PASSKEY_SCRIPT,
    )
}

/// The passkey button and its note for the server's step-up pages (OS6g-4). `mode` is `list` beside
/// other ways to sign in and `only` on the page that has nothing else; the static script words its
/// messages by it.
pub(super) fn passkey_button(csrf: &str, ret: &str, mode: &str) -> String {
    format!(
        "<button type=\"button\" class=\"secondary\" id=\"passkey\" data-mode=\"{mode}\" data-csrf=\"{}\" data-return=\"{}\">Use a passkey</button>\
         <p id=\"passkey-error\" role=\"status\" hidden></p>",
        html::escape(csrf),
        html::escape(ret)
    )
}

/// The step-up page of a person whose only way to confirm is a passkey: no password form, only
/// the passkey button and the static script (OS6g-4).
pub(super) fn passkey_only_page(ret: &str, csrf: &str) -> Response {
    let body = format!(
        "<p>Use a passkey to continue.</p>{}",
        passkey_button(csrf, ret, "only")
    );
    html::page_with_script(
        StatusCode::OK,
        "Confirm it is you",
        &body,
        STEP_UP_PASSKEY_SCRIPT,
    )
}

/// The re-entry page, when the request asks for a step-up, password sign-in is on and the
/// request's session is a password session; otherwise `None` and the page decides as before.
pub(super) async fn step_up_form(
    identity: &Identity,
    parts: &Parts,
    ret: &str,
    offer_passkey: bool,
) -> Option<Response> {
    if !password_on(identity).await {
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
    if !identity
        .passwords()
        .is_password_session(principal.user_id, session.id)
        .await
        .ok()?
    {
        return None;
    }
    // The passkey button only for a person who holds one, while the method is on, and not after
    // the SPA's "use another way" link.
    let passkey = offer_passkey
        && super::passkey::available(identity).await
        && identity
            .has_passkey(principal.user_id)
            .await
            .unwrap_or(false);
    Some(step_up_page(ret, &session.csrf_token, passkey))
}
