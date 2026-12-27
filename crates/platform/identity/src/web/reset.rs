//! `POST /auth/password/reset-request`, `GET /auth/password/reset` and `POST /auth/password/reset`
//! (OS6a, ADR-0120 section 3). All answer `404` unless `[identity.password] enabled`; the posts
//! refuse a missing or foreign `Origin`.
//!
//! The reset link carries its token in the URL fragment (`/auth/password/reset#token=...`), which a
//! browser never sends to a server, a log or a `Referer`. The page's script reads `location.hash`,
//! removes it from the address bar and sends the token in a JSON body. The request answers the
//! same for every address (`202`).

use std::collections::HashMap;
use std::fmt;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use http::request::Parts;
use http::{StatusCode, header};
use serde_json::{Value, json};

use super::password::password_on;
use super::{error_page, form_map, html, json_response, peer_ip, redirect};
use crate::password::ResetFailure;
use crate::{Identity, IdentityError};

/// The fields a request may carry. The password and the token are never formatted.
#[derive(Default)]
struct Fields {
    email: String,
    token: String,
    password: String,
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
            None | Some(Value::Null) => Some(String::new()),
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => None,
        };
        Some(Fields {
            email: text("email")?,
            token: text("token")?,
            password: text("password")?,
        })
    } else {
        let mut form: HashMap<String, String> = form_map(body);
        Some(Fields {
            email: form.remove("email").unwrap_or_default(),
            token: form.remove("token").unwrap_or_default(),
            password: form.remove("password").unwrap_or_default(),
        })
    }
}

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

const RETRY: &str = "Something went wrong. Try again.";

/// The checks every post shares: the flag, the origin, the body. `Err` is the answer.
async fn open(
    identity: &Identity,
    parts: &Parts,
    body: &[u8],
) -> Result<(bool, Fields), Box<Response>> {
    if !password_on(identity).await {
        return Err(Box::new(not_found()));
    }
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

fn unavailable(json: bool, error: &IdentityError) -> Response {
    tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(error), "identity: password reset failed");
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

pub(super) async fn request(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    let (json, fields) = match open(&identity, &parts, &body).await {
        Ok(ok) => ok,
        Err(response) => return *response,
    };
    if let Err(e) = identity
        .passwords()
        .request_reset(&fields.email, peer_ip(&parts))
        .await
    {
        return unavailable(json, &e);
    }
    // The same answer for every address, mail on or off.
    if json {
        json_response(StatusCode::ACCEPTED, &json!({"status": "accepted"}))
    } else {
        html::page(
            StatusCode::ACCEPTED,
            "Check your email",
            "<p>If that address has an account, a link to choose a new password is on its way.</p>\
             <a class=\"button\" href=\"/auth/login\">Back to sign-in</a>",
        )
    }
}

pub(super) async fn complete(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    let (json, fields) = match open(&identity, &parts, &body).await {
        Ok(ok) => ok,
        Err(response) => return *response,
    };
    match identity
        .passwords()
        .complete_reset(&fields.token, &fields.password)
        .await
    {
        Ok(_) => {
            if json {
                json_response(StatusCode::OK, &json!({"redirect": "/auth/login"}))
            } else {
                redirect("/auth/login")
            }
        }
        Err(ResetFailure::Invalid) => refuse(
            json,
            StatusCode::BAD_REQUEST,
            "invalid_or_expired",
            "This link is not valid or has expired.",
        ),
        Err(ResetFailure::Policy(violation)) => {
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
        Err(ResetFailure::Error(e)) => {
            if matches!(
                e,
                IdentityError::Password(crate::password::PasswordError::Disabled)
            ) {
                return not_found();
            }
            unavailable(json, &e)
        }
    }
}

/// Both forms of the page. The password form stays hidden until the script finds a token in the
/// fragment; the request form also works without a script.
const BODY: &str = "<form id=\"request\" method=\"post\" action=\"/auth/password/reset-request\">\
    <p>Enter your email address and we will send you a link to choose a new password.</p>\
    <label>Email<input name=\"email\" type=\"email\" autocomplete=\"username\" required></label>\
    <button type=\"submit\">Send the link</button></form>\
    <form id=\"set\" hidden>\
    <p>Choose a new password: at least 12 characters.</p>\
    <label>New password<input name=\"password\" type=\"password\" autocomplete=\"new-password\" minlength=\"12\" required></label>\
    <button type=\"submit\">Set the password</button></form>\
    <p id=\"msg\" role=\"status\"></p>\
    <a class=\"button secondary\" href=\"/auth/login\">Back to sign-in</a>";

/// Reads the token from the fragment, removes it from the address bar and posts it as JSON.
const SCRIPT: &str = "(function(){\
var m=/^#token=([^&]+)/.exec(location.hash),req=document.getElementById('request'),\
set=document.getElementById('set'),msg=document.getElementById('msg'),token='';\
if(m){token=decodeURIComponent(m[1]);req.hidden=true;set.hidden=false;\
history.replaceState(null,'',location.pathname+location.search);}\
function say(t){msg.textContent=t;}\
function post(url,body,done){fetch(url,{method:'POST',credentials:'same-origin',\
headers:{'content-type':'application/json'},body:JSON.stringify(body)}).then(function(r){\
return r.json().catch(function(){return {};}).then(function(j){done(r,j);});}).catch(function(){\
say('Something went wrong. Try again.');});}\
req.addEventListener('submit',function(e){e.preventDefault();\
post('/auth/password/reset-request',{email:req.elements.email.value},function(){\
say('If that address has an account, a link is on its way.');});});\
set.addEventListener('submit',function(e){e.preventDefault();\
post('/auth/password/reset',{token:token,password:set.elements.password.value},function(r,j){\
if(r.ok){location.assign(j.redirect||'/auth/login');}\
else if(j.error==='invalid_password'){say('That password is not accepted. Use at least 12 characters that are not common and do not contain your email.');}\
else{say('This link is not valid or has expired. Ask for a new one.');}});});\
})();";

pub(super) async fn page(State(identity): State<Identity>) -> Response {
    // With the SPA served the reset page is the SPA's; a redirect keeps the fragment token (OS6g).
    if identity.spa_shell().is_some() {
        return super::found("/reset");
    }
    if !password_on(&identity).await {
        return not_found();
    }
    html::page_with_script(StatusCode::OK, "Reset your password", BODY, SCRIPT)
}
