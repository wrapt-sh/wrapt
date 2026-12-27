//! `POST /auth/magic-link/request`, `GET /auth/magic-link/confirm` and `POST
//! /auth/magic-link/confirm` (OS6i, ADR-0120 section 3). All answer `404` unless the method is
//! enabled in the registry and mail is on; the posts refuse a missing or foreign `Origin`.
//!
//! The link carries its token in the URL fragment (`/auth/magic-link/confirm#token=...`), which a
//! browser never sends to a server, a log or a `Referer`. So a `GET` of the confirm URL, from a
//! person or from a mail scanner, never sees a token and cannot consume a link: the page is static
//! and only the `POST` of its button signs in. The request answers the same for every address
//! (`202`) and sets the browser-binding cookie whether or not the address has an account.

use std::collections::HashMap;
use std::fmt;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use http::request::Parts;
use http::{HeaderValue, StatusCode, header};
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;
use wrapt_core::auth::{Authorization, Credentials};
use wrapt_core::id::UserId;
use wrapt_core::principal::PrincipalKind;

use super::{
    add_cookie, cookie_value, error_page, form_map, html, json_response, peer_ip, redirect,
    urlencode, user_agent,
};
use crate::magic_link::{MagicLinkFailure, MagicLinks};
use crate::password::SessionRequest;
use crate::{Authentication, Identity, IdentityError, Listener};

/// How long the binding cookie lives: a little longer than a link.
const COOKIE_SECS: u32 = 20 * 60;

/// The fields a request may carry. The token is never formatted.
#[derive(Default)]
struct Fields {
    email: String,
    token: String,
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
            ret: text("return")?,
            csrf: text("csrf")?,
        })
    } else {
        let mut form: HashMap<String, String> = form_map(body);
        Some(Fields {
            email: form.remove("email").unwrap_or_default(),
            token: form.remove("token").unwrap_or_default(),
            ret: form.remove("return"),
            csrf: form.remove("csrf"),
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

/// Whether the method is available now: enabled in the registry and mail on. A database failure
/// reads as off: the routes answer `404`.
async fn available(identity: &Identity) -> bool {
    match identity.magic_link_enabled().await {
        Ok(on) => on,
        Err(e) => {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: the magic-link setting could not be read");
            false
        }
    }
}

/// The checks every post shares: availability, origin, body. `Err` is the answer.
async fn open(
    identity: &Identity,
    parts: &Parts,
    body: &[u8],
) -> Result<(bool, Fields), Box<Response>> {
    if !available(identity).await {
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
    tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(error), "identity: magic-link sign-in failed");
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

fn throttled(json: bool, retry_after_secs: i64) -> Response {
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

/// The binding cookie's value for this browser: a well-formed one it already holds keeps its
/// value, so two requests from one browser both work; anything else gets a fresh one.
fn browser_value(identity: &Identity, parts: &Parts) -> Result<String, IdentityError> {
    let reused = cookie_value(&parts.headers, identity.magic_cookie_name())
        .filter(|v| MagicLinks::is_browser_value(v))
        .map(str::to_owned);
    match reused {
        Some(value) => Ok(value),
        None => MagicLinks::new_browser_value(),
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
    let value = match browser_value(&identity, &parts) {
        Ok(value) => value,
        Err(e) => return unavailable(json, &e),
    };
    match identity
        .magic_links()
        .request(
            &fields.email,
            peer_ip(&parts),
            &value,
            fields.ret.as_deref(),
        )
        .await
    {
        Ok(()) => {}
        Err(MagicLinkFailure::Unavailable) => return not_found(),
        Err(MagicLinkFailure::Error(e)) => return unavailable(json, &e),
        Err(_) => return refuse(json, StatusCode::INTERNAL_SERVER_ERROR, "internal", RETRY),
    }
    // The same answer for every address, throttled or not, with the same cookie shape.
    let response = if json {
        json_response(StatusCode::ACCEPTED, &json!({"status": "accepted"}))
    } else {
        html::page(
            StatusCode::ACCEPTED,
            "Check your email",
            "<p>If that address has an account, a sign-in link is on its way. Open it in this browser.</p>\
             <a class=\"button\" href=\"/auth/login\">Back to sign-in</a>",
        )
    };
    add_cookie(response, &identity.magic_cookie(&value, COOKIE_SECS))
}

/// The session the request presents by cookie alone (a stray `Authorization` header cannot change
/// it), when it resolves to a browser session.
async fn session_of(
    identity: &Identity,
    parts: &Parts,
) -> Result<Option<(UserId, crate::SessionInfo, bool)>, IdentityError> {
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
    match resolved {
        Ok(Authentication::Session { principal, session }) => Ok(Some((
            principal.user_id,
            session,
            principal.onboarding_pending,
        ))),
        Ok(_) | Err(IdentityError::Unauthenticated) => Ok(None),
        Err(e) => Err(e),
    }
}

/// `POST /auth/magic-link/step-up` (OS6g-5, ADR-0109 section 4): mails a link to the address on
/// file of the person whose session this is, so they can confirm it is them. The body's address,
/// if any, is ignored: the only possible target is the caller. Needs a session, the same origin
/// and the session's CSRF token (header or form field). Answers `202` and sets the binding cookie
/// for every outcome, like the request.
pub(super) async fn step_up(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    let (json, fields) = match open(&identity, &parts, &body).await {
        Ok(ok) => ok,
        Err(response) => return *response,
    };
    let (user, session, _) = match session_of(&identity, &parts).await {
        Ok(Some(found)) => found,
        Ok(None) => {
            return refuse(
                json,
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "Sign in first.",
            );
        }
        Err(e) => return unavailable(json, &e),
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
    let value = match browser_value(&identity, &parts) {
        Ok(value) => value,
        Err(e) => return unavailable(json, &e),
    };
    match identity
        .magic_links()
        .request_for_user(user, peer_ip(&parts), &value, fields.ret.as_deref())
        .await
    {
        Ok(()) => {}
        Err(MagicLinkFailure::Unavailable) => return not_found(),
        Err(MagicLinkFailure::Error(e)) => return unavailable(json, &e),
        Err(_) => return refuse(json, StatusCode::INTERNAL_SERVER_ERROR, "internal", RETRY),
    }
    let response = if json {
        json_response(StatusCode::ACCEPTED, &json!({"status": "accepted"}))
    } else {
        // A pending person's way back is the step-up sign-in: plain `/auth/login` is blocked.
        let mut back = String::from("/auth/login?step_up=1");
        if let Some(ret) = fields.ret.as_deref().filter(|r| !r.is_empty()) {
            back.push_str("&return=");
            back.push_str(&urlencode(ret));
        }
        html::page(
            StatusCode::ACCEPTED,
            "Check your email",
            &format!(
                "<p>A sign-in link is on its way to your address. Open it in this browser.</p>\
                 <a class=\"button\" href=\"{}\">Back</a>",
                html::escape(&back)
            ),
        )
    };
    add_cookie(response, &identity.magic_cookie(&value, COOKIE_SECS))
}

/// The `Authorization` header the way the HTTP layer reads it: one `Bearer` value, else `Other`.
fn authorization_of(parts: &Parts) -> Option<Authorization> {
    let mut values = parts.headers.get_all(header::AUTHORIZATION).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return Some(Authorization::Other);
    }
    Some(
        first
            .to_str()
            .map_or(Authorization::Other, Authorization::parse),
    )
}

/// Who the confirm's caller already is. `Ok(Some(user))` is a pending person's session (it may
/// complete only its own link); `Err(response)` is a pending token or agent (refused); `Ok(None)`
/// is everyone else, who confirm as before.
async fn pending_caller(
    identity: &Identity,
    parts: &Parts,
    json: bool,
) -> Result<Option<UserId>, Box<Response>> {
    let session = identity
        .session_cookie_value(&parts.headers)
        .map(str::to_owned);
    let authorization = authorization_of(parts);
    if session.is_none() && authorization.is_none() {
        return Ok(None);
    }
    let resolved = identity
        .resolve(&Credentials {
            listener: Listener::Public,
            session,
            authorization,
            client_ip: peer_ip(parts),
            sandbox: None,
        })
        .await;
    match resolved {
        Ok(Authentication::Session { principal, .. }) => {
            Ok(principal.onboarding_pending.then_some(principal.user_id))
        }
        Ok(other) => {
            if other.principal().is_some_and(|p| p.onboarding_pending) {
                Err(Box::new(refuse(
                    json,
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "The request was refused.",
                )))
            } else {
                Ok(None)
            }
        }
        Err(IdentityError::Unauthenticated) => Ok(None),
        Err(e) => Err(Box::new(unavailable(json, &e))),
    }
}

pub(super) async fn confirm(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    let (json, fields) = match open(&identity, &parts, &body).await {
        Ok(ok) => ok,
        Err(response) => return *response,
    };
    // A pending person's session completes only its own link; a pending token or agent never
    // does (OS6g-5). Refused before the link is touched.
    let only_user = match pending_caller(&identity, &parts, json).await {
        Ok(only) => only,
        Err(response) => return *response,
    };
    let ip = peer_ip(&parts);
    let browser = cookie_value(&parts.headers, identity.magic_cookie_name());
    let result = identity
        .magic_links()
        .confirm_for(
            &fields.token,
            browser,
            &SessionRequest {
                presented: Some(&parts.headers),
                ip,
                user_agent: user_agent(&parts),
            },
            only_user,
        )
        .await;
    match result {
        Ok(signed) => {
            // A member or admin who has not finished the checklist lands on the welcome page.
            let gated = identity
                .principal_for(signed.user_id, PrincipalKind::Session)
                .await
                .ok()
                .flatten()
                .is_some_and(|p| p.onboarding_pending);
            let ret = if gated {
                "/welcome".to_owned()
            } else {
                signed.return_path
            };
            let response = if json {
                json_response(StatusCode::OK, &json!({"redirect": ret}))
            } else {
                redirect(&ret)
            };
            // The binding cookie stays: it expires by its own Max-Age, so another live link
            // requested from this browser still signs in.
            add_cookie(
                add_cookie(response, &signed.session.set_cookie),
                &signed.session.clear_legacy_cookies,
            )
        }
        Err(MagicLinkFailure::Invalid) => refuse(
            json,
            StatusCode::BAD_REQUEST,
            "invalid_or_expired",
            "This link is not valid or has expired.",
        ),
        Err(MagicLinkFailure::WrongBrowser) => refuse(
            json,
            StatusCode::FORBIDDEN,
            "wrong_browser",
            "Open this link in the browser where you asked for it.",
        ),
        Err(MagicLinkFailure::Throttled { retry_after_secs }) => throttled(json, retry_after_secs),
        Err(MagicLinkFailure::Unavailable) => not_found(),
        Err(MagicLinkFailure::Error(e)) => unavailable(json, &e),
    }
}

/// The page the link opens: one button, shown once the script finds a token in the fragment.
const BODY: &str = "<form id=\"confirm\" hidden>\
    <p>Finish signing in in this browser.</p>\
    <button type=\"submit\">Sign in</button></form>\
    <p id=\"msg\" role=\"status\">Open the link from your email to continue.</p>\
    <noscript><p>This page needs JavaScript to finish signing in.</p></noscript>\
    <a class=\"button secondary\" href=\"/auth/login\">Back to sign-in</a>";

/// Reads the token from the fragment, removes it from the address bar and, only when the button is
/// pressed, posts it as JSON. It never posts on load.
const SCRIPT: &str = "(function(){\
var m=/^#token=([^&]+)/.exec(location.hash),f=document.getElementById('confirm'),\
msg=document.getElementById('msg'),token='';\
if(m){token=decodeURIComponent(m[1]);f.hidden=false;msg.textContent='';\
history.replaceState(null,'',location.pathname+location.search);}\
else{msg.textContent='This link is incomplete. Ask for a new one.';}\
function say(t){msg.textContent=t;}\
f.addEventListener('submit',function(e){e.preventDefault();\
fetch('/auth/magic-link/confirm',{method:'POST',credentials:'same-origin',\
headers:{'content-type':'application/json'},body:JSON.stringify({token:token})}).then(function(r){\
return r.json().catch(function(){return {};}).then(function(j){\
if(r.ok&&j.redirect){location.assign(j.redirect);}\
else if(j.error==='wrong_browser'){f.hidden=true;say('Open this link in the browser where you asked for it, or ask for a new link.');}\
else if(j.error==='try_again_later'){say('Too many attempts. Try again later.');}\
else{f.hidden=true;say('This link is not valid or has expired. Ask for a new one.');}});}).catch(function(){\
say('Something went wrong. Try again.');});});\
})();";

pub(super) async fn page(State(identity): State<Identity>) -> Response {
    // With the SPA served the confirm page is the SPA's; a redirect keeps the fragment token.
    if identity.spa_shell().is_some() {
        return super::found("/login/magic");
    }
    if !available(&identity).await {
        return not_found();
    }
    html::page_with_script(StatusCode::OK, "Finish signing in", BODY, SCRIPT)
}

/// The sign-in form of the method, shown only while it is enabled and mail is on.
pub(super) fn request_form(ret: &str) -> String {
    format!(
        "<form method=\"post\" action=\"/auth/magic-link/request\">\
         <label>Email<input name=\"email\" type=\"email\" autocomplete=\"username\" required></label>\
         <input type=\"hidden\" name=\"return\" value=\"{}\">\
         <button type=\"submit\">Email me a sign-in link</button></form>",
        html::escape(ret)
    )
}

/// The step-up form of the method for a person whose onboarding is pending: one button, no
/// address field (the link goes to the address on file).
pub(super) fn step_up_form(ret: &str, csrf: &str) -> String {
    format!(
        "<form method=\"post\" action=\"/auth/magic-link/step-up\">\
         <p>Confirm it is you: we email a sign-in link to your address on file.</p>\
         <input type=\"hidden\" name=\"csrf\" value=\"{}\">\
         <input type=\"hidden\" name=\"return\" value=\"{}\">\
         <button type=\"submit\">Email me a sign-in link</button></form>",
        html::escape(csrf),
        html::escape(ret)
    )
}

/// What the step-up page needs to know about a pending person's session.
pub(super) struct PendingSession {
    /// The session's CSRF token.
    pub(super) csrf: String,
    /// Whether the session was itself signed in by email link.
    pub(super) by_link: bool,
}

/// The session behind the request, when its person is pending onboarding.
pub(super) async fn pending_session(identity: &Identity, parts: &Parts) -> Option<PendingSession> {
    let (user, session, pending) = session_of(identity, parts).await.ok()??;
    if !pending {
        return None;
    }
    let by_link = identity
        .magic_links()
        .is_magic_link_session(user, session.id)
        .await
        .unwrap_or(false);
    Some(PendingSession {
        csrf: session.csrf_token,
        by_link,
    })
}
