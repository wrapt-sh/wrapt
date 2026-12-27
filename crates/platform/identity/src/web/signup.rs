//! `POST /auth/signup/request`, `GET /auth/signup/confirm` and `POST /auth/signup/confirm`
//! (OS6d, ADR-0120 section 5). Every post refuses a missing or foreign `Origin` with `403` before
//! anything is read or consumed.
//!
//! The mailed link carries its token in the URL fragment (`/auth/signup/confirm#token=...`),
//! which a browser never sends to a server, a log or a `Referer`. The page's script reads
//! `location.hash`, removes it from the address bar and sends the token in a JSON body. The
//! request answers `202` with one body for every address; only a mode that offers no self sign-up
//! answers `403 signup_closed`, and `404` says the emailed path is not available.

use std::collections::HashMap;
use std::fmt;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use http::request::Parts;
use http::{HeaderValue, StatusCode, header};
use serde_json::{Value, json};
use wrapt_core::principal::PrincipalKind;

use super::{add_cookie, error_page, form_map, html, json_response, peer_ip, redirect, user_agent};
use crate::password::SessionRequest;
use crate::{
    ConfirmFailure, ConfirmedSignup, Identity, IdentityError, SignupMode, SignupRequestError,
};

/// The fields a request may carry. The password and the token are never formatted.
#[derive(Default)]
pub(super) struct Fields {
    pub(super) email: String,
    pub(super) token: String,
    pub(super) password: String,
    pub(super) display_name: Option<String>,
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
            token: text("token")?.unwrap_or_default(),
            password: text("password")?.unwrap_or_default(),
            display_name: text("display_name")?,
        })
    } else {
        let mut form: HashMap<String, String> = form_map(body);
        Some(Fields {
            email: form.remove("email").unwrap_or_default(),
            token: form.remove("token").unwrap_or_default(),
            password: form.remove("password").unwrap_or_default(),
            display_name: form.remove("display_name"),
        })
    }
}

pub(super) fn refuse(json: bool, status: StatusCode, code: &str, message: &str) -> Response {
    if json {
        json_response(status, &json!({"error": code}))
    } else {
        error_page(status, message)
    }
}

pub(super) fn not_found() -> Response {
    html::page(
        StatusCode::NOT_FOUND,
        "Not found",
        "<p>There is nothing here.</p>",
    )
}

const RETRY: &str = "Something went wrong. Try again.";

/// The checks every post shares: the origin first (before anything is read), then the body.
pub(super) fn open(
    identity: &Identity,
    parts: &Parts,
    body: &[u8],
) -> Result<(bool, Fields), Box<Response>> {
    let json = wants_json(parts);
    if !identity.same_origin(&parts.headers) {
        return Err(Box::new(refuse(
            json,
            StatusCode::FORBIDDEN,
            "forbidden",
            "The request was refused.",
        )));
    }
    let fields = parse(json, body).ok_or_else(|| {
        Box::new(refuse(
            json,
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "The request is not valid.",
        ))
    })?;
    Ok((json, fields))
}

pub(super) fn failed(json: bool, error: &IdentityError) -> Response {
    tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(error), "identity: sign-up failed");
    match error {
        IdentityError::ServiceUnavailable(_) | IdentityError::Db(_) => refuse(
            json,
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "The service is unavailable. Try again.",
        ),
        _ => refuse(json, StatusCode::INTERNAL_SERVER_ERROR, "internal", RETRY),
    }
}

fn closed(json: bool) -> Response {
    refuse(
        json,
        StatusCode::FORBIDDEN,
        "signup_closed",
        "This workspace does not take sign-ups.",
    )
}

pub(super) async fn request(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    let (json, fields) = match open(&identity, &parts, &body) {
        Ok(ok) => ok,
        Err(response) => return *response,
    };
    match identity
        .request_signup(&fields.email, peer_ip(&parts))
        .await
    {
        Ok(()) => {}
        Err(SignupRequestError::Closed) => return closed(json),
        Err(SignupRequestError::Unavailable) => return not_found(),
        Err(SignupRequestError::Error(e)) => return failed(json, &e),
    }
    // The same answer for every address.
    if json {
        json_response(StatusCode::ACCEPTED, &json!({"status": "accepted"}))
    } else {
        html::page(
            StatusCode::ACCEPTED,
            "Check your email",
            "<p>If that address can join, a link to confirm it is on its way.</p>\
             <a class=\"button\" href=\"/auth/login\">Back to sign-in</a>",
        )
    }
}

pub(super) async fn confirm(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    let (json, fields) = match open(&identity, &parts, &body) {
        Ok(ok) => ok,
        Err(response) => return *response,
    };
    let ip = peer_ip(&parts);
    let result = identity
        .confirm_signup(
            &fields.token,
            &fields.password,
            fields.display_name.as_deref(),
            &SessionRequest {
                presented: Some(&parts.headers),
                ip,
                user_agent: user_agent(&parts),
            },
        )
        .await;
    match result {
        Ok(ConfirmedSignup::SignedIn { session, user_id }) => {
            // A member or admin who has not finished the checklist lands on the welcome page.
            let gated = identity
                .principal_for(user_id, PrincipalKind::Session)
                .await
                .ok()
                .flatten()
                .is_some_and(|p| p.onboarding_pending);
            let ret = if gated { "/welcome" } else { "/" };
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
        Ok(ConfirmedSignup::Pending) => {
            if json {
                json_response(StatusCode::OK, &json!({"status": "pending"}))
            } else {
                html::page(
                    StatusCode::OK,
                    "Request received",
                    "<p>Your address is confirmed. An administrator will review your request.</p>\
                     <a class=\"button\" href=\"/auth/login\">Back to sign-in</a>",
                )
            }
        }
        Err(ConfirmFailure::Invalid) => refuse(
            json,
            StatusCode::BAD_REQUEST,
            "invalid_or_expired",
            "This link is not valid or has expired.",
        ),
        Err(ConfirmFailure::Policy(violation)) => {
            if json {
                json_response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    &json!({"error": "invalid_password", "code": violation.code()}),
                )
            } else {
                error_page(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "That password is not accepted.",
                )
            }
        }
        Err(ConfirmFailure::Throttled { retry_after_secs }) => {
            let mut response = refuse(
                json,
                StatusCode::TOO_MANY_REQUESTS,
                "try_again_later",
                "Too many attempts. Try again later.",
            );
            if let Ok(value) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            response
        }
        Err(ConfirmFailure::Full) => closed(json),
        Err(ConfirmFailure::Unavailable) => not_found(),
        Err(ConfirmFailure::Error(e)) => failed(json, &e),
    }
}

/// The confirmation form. The password field exists only in `domain` mode; the form stays hidden
/// until the script finds a token in the fragment.
fn body(domain: bool) -> String {
    let password = if domain {
        "<p>Your address is confirmed. Choose a password: at least 12 characters, not a common one, and without your email name.</p>\
         <label>Name<input name=\"display_name\" type=\"text\" autocomplete=\"name\" maxlength=\"100\"></label>\
         <label>Password<input name=\"password\" type=\"password\" autocomplete=\"new-password\" minlength=\"12\" required></label>"
    } else {
        "<p>Your address is verified once you confirm. An administrator then reviews your request.</p>"
    };
    let label = if domain {
        "Create the account"
    } else {
        "Confirm"
    };
    format!(
        "<form id=\"confirm\" hidden>{password}\
         <button type=\"submit\">{label}</button></form>\
         <p id=\"msg\" role=\"status\">Open the link from your email to continue.</p>\
         <a class=\"button secondary\" href=\"/auth/login\">Back to sign-in</a>"
    )
}

/// Reads the token from the fragment, removes it from the address bar and posts it as JSON.
const SCRIPT: &str = "(function(){\
var m=/^#token=([^&]+)/.exec(location.hash),f=document.getElementById('confirm'),\
msg=document.getElementById('msg'),token='';\
if(m){token=decodeURIComponent(m[1]);f.hidden=false;msg.textContent='';\
history.replaceState(null,'',location.pathname+location.search);}\
function say(t){msg.textContent=t;}\
f.addEventListener('submit',function(e){e.preventDefault();\
var body={token:token,password:f.elements.password?f.elements.password.value:''};\
if(f.elements.display_name&&f.elements.display_name.value){body.display_name=f.elements.display_name.value;}\
fetch('/auth/signup/confirm',{method:'POST',credentials:'same-origin',\
headers:{'content-type':'application/json'},body:JSON.stringify(body)}).then(function(r){\
return r.json().catch(function(){return {};}).then(function(j){\
if(r.ok&&j.redirect){location.assign(j.redirect);}\
else if(r.ok){f.hidden=true;say('Your address is confirmed. An administrator will review your request.');}\
else if(j.error==='invalid_password'){say('That password is not accepted. Use at least 12 characters that are not common and do not contain your email.');}\
else if(j.error==='try_again_later'){say('Too many attempts. Try again later.');}\
else if(j.error==='signup_closed'){say('This workspace is not taking requests right now.');}\
else{say('This link is not valid or has expired. Ask for a new one.');}});}).catch(function(){\
say('Something went wrong. Try again.');});});\
})();";

pub(super) async fn page(State(identity): State<Identity>) -> Response {
    if identity.spa_shell().is_some() {
        return super::found("/signup/confirm");
    }
    let Ok(policy) = identity.current_signup_policy().await else {
        return not_found();
    };
    let available = policy.mode.is_self_service()
        && identity.signup_notifier().is_some()
        && matches!(identity.password_enabled().await, Ok(true));
    if !available {
        return not_found();
    }
    html::page_with_script(
        StatusCode::OK,
        if policy.mode == SignupMode::Domain {
            "Choose a password"
        } else {
            "Confirm your address"
        },
        &body(policy.mode == SignupMode::Domain),
        SCRIPT,
    )
}
