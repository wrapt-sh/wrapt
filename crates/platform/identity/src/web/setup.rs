//! `GET /setup`, `POST /auth/setup/exchange` and `POST /auth/setup/admin` (OS6c, ADR-0120 section 4).
//!
//! The setup link carries its token in the URL fragment (`/setup#token=wsetup_...`), which a
//! browser never sends to a server, a log or a `Referer`. The page's script reads `location.hash`,
//! removes it from the address bar and posts the token as JSON; the exchange answers with a
//! setup cookie (`HttpOnly`, `SameSite=Strict`, an hour) and the admin form posts under it.
//!
//! The page answers `200` while setup is pending with no admin, redirects to `/` while it is
//! pending with an admin (the SPA shows the wizard) and answers `404` once setup is complete. With
//! a web directory served (a `SpaShell`) it returns the SPA's entry page for both pending cases; the
//! posts answer `404` once complete. Both posts refuse a missing or foreign `Origin`. Every
//! failure of the token or the setup session is one answer: `400 {"error":"invalid_or_expired"}`.

use std::collections::HashMap;
use std::fmt;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::response::Response;
use http::request::Parts;
use http::{HeaderValue, StatusCode, header};
use serde_json::{Value, json};

use super::{
    add_cookie, cookie_value, form_map, html, json_response, peer_ip, redirect, user_agent,
};
use crate::password::SessionRequest;
use crate::providers::ProviderKind;
use crate::setup::{InstancePreset, NewFirstAdmin, SetupError, SetupProof, SetupState};
use crate::{Identity, IdentityError};

/// The fields the admin post may carry. The password and the setup values are never formatted.
#[derive(Default)]
struct Fields {
    token: String,
    email: String,
    display_name: Option<String>,
    password: Option<String>,
    provider: bool,
    preset: Option<String>,
}

impl fmt::Debug for Fields {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fields").finish_non_exhaustive()
    }
}

pub(super) fn wants_json(parts: &Parts) -> bool {
    parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("json"))
}

fn truthy(text: &str) -> bool {
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "on" | "yes"
    )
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
        let provider = match object.get("provider") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return None,
        };
        Some(Fields {
            token: text("token")?.unwrap_or_default(),
            email: text("email")?.unwrap_or_default(),
            display_name: text("display_name")?,
            password: text("password")?,
            provider,
            preset: text("preset")?,
        })
    } else {
        let mut form: HashMap<String, String> = form_map(body);
        Some(Fields {
            token: form.remove("token").unwrap_or_default(),
            email: form.remove("email").unwrap_or_default(),
            display_name: form.remove("display_name"),
            password: form.remove("password"),
            provider: form.remove("provider").is_some_and(|p| truthy(&p)),
            preset: form.remove("preset"),
        })
    }
}

fn refuse(json: bool, status: StatusCode, code: &str) -> Response {
    if json {
        json_response(status, &json!({"error": code}))
    } else {
        html::page(status, "Setup", &format!("<p>{}</p>", html::escape(code)))
    }
}

fn not_found() -> Response {
    html::page(
        StatusCode::NOT_FOUND,
        "Not found",
        "<p>There is nothing here.</p>",
    )
}

/// `302 Found` to `location`.
fn found(location: &'static str) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::FOUND;
    response
        .headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static(location));
    response
}

fn invalid(json: bool) -> Response {
    refuse(json, StatusCode::BAD_REQUEST, "invalid_or_expired")
}

fn unavailable(json: bool, error: &IdentityError) -> Response {
    tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(error), "identity: instance setup failed");
    match error {
        IdentityError::ServiceUnavailable(_) | IdentityError::Db(_) => {
            refuse(json, StatusCode::SERVICE_UNAVAILABLE, "unavailable")
        }
        _ => refuse(json, StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
}

fn failure(json: bool, error: SetupError) -> Response {
    match error {
        SetupError::Complete => not_found(),
        SetupError::Invalid | SetupError::AdminExists | SetupError::NotFound => invalid(json),
        SetupError::Policy(violation) => {
            if json {
                json_response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    &json!({"error": "invalid_password", "code": violation.code()}),
                )
            } else {
                refuse(json, StatusCode::UNPROCESSABLE_ENTITY, "invalid_password")
            }
        }
        SetupError::Validation(code) => refuse(json, StatusCode::UNPROCESSABLE_ENTITY, code),
        SetupError::PasswordOff => refuse(json, StatusCode::UNPROCESSABLE_ENTITY, "password_off"),
        SetupError::Error(e) => unavailable(json, &e),
    }
}

/// The checks both posts share: setup is pending, the origin, the body. `Err` is the answer.
async fn open(
    identity: &Identity,
    parts: &Parts,
    body: &[u8],
) -> Result<(bool, Fields), Box<Response>> {
    let json = wants_json(parts);
    match identity.instance().state().await {
        Ok(SetupState::Pending) => {}
        Ok(SetupState::Complete) => return Err(Box::new(not_found())),
        Err(e) => return Err(Box::new(unavailable(json, &e))),
    }
    if !identity.same_origin(&parts.headers) {
        return Err(Box::new(refuse(json, StatusCode::FORBIDDEN, "forbidden")));
    }
    let fields = parse(json, body)
        .ok_or_else(|| Box::new(refuse(json, StatusCode::BAD_REQUEST, "invalid_request")))?;
    Ok((json, fields))
}

pub(super) async fn exchange(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    let (json, fields) = match open(&identity, &parts, &body).await {
        Ok(ok) => ok,
        Err(response) => return *response,
    };
    match identity.instance().exchange(&fields.token).await {
        Ok(session) => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NO_CONTENT;
            add_cookie(response, &identity.setup_cookie(&session.secret, 3_600))
        }
        Err(e) => failure(json, e),
    }
}

/// `204` when the setup cookie is a live setup session, else `400`; `404` once setup is complete.
/// The page asks on load so that a reload restores the form (the link's fragment is gone by then).
pub(super) async fn session(State(identity): State<Identity>, parts: Parts) -> Response {
    match identity.instance().state().await {
        Ok(SetupState::Pending) => {}
        Ok(SetupState::Complete) => return not_found(),
        Err(e) => return unavailable(true, &e),
    }
    let Some(secret) = cookie_value(&parts.headers, identity.setup_cookie_name()) else {
        return invalid(true);
    };
    match identity.instance().session_live(secret).await {
        Ok(true) => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NO_CONTENT;
            response
        }
        Ok(false) => invalid(true),
        Err(e) => unavailable(true, &e),
    }
}

pub(super) async fn admin(State(identity): State<Identity>, parts: Parts, body: Bytes) -> Response {
    let (json, fields) = match open(&identity, &parts, &body).await {
        Ok(ok) => ok,
        Err(response) => return *response,
    };
    // A proven-local request (same origin was checked by `open`) needs no setup session; any other
    // request needs the setup cookie, as before (OV1b plan D2).
    let secret = cookie_value(&parts.headers, identity.setup_cookie_name()).unwrap_or_default();
    let proof = if identity.proven_local(&parts) {
        SetupProof::Local
    } else {
        SetupProof::Session(secret)
    };
    let preset = match fields.preset.as_deref() {
        None | Some("") => None,
        Some(name) => match InstancePreset::parse(name) {
            Some(preset) => Some(preset),
            None => return refuse(json, StatusCode::UNPROCESSABLE_ENTITY, "invalid_preset"),
        },
    };
    let password = if fields.provider {
        None
    } else {
        Some(fields.password.as_deref().unwrap_or_default())
    };
    let created = identity
        .instance()
        .create_first_admin(
            proof,
            NewFirstAdmin {
                email: &fields.email,
                display_name: fields.display_name.as_deref(),
                password,
                preset,
            },
            &SessionRequest {
                presented: Some(&parts.headers),
                ip: peer_ip(&parts),
                user_agent: user_agent(&parts),
            },
        )
        .await;
    match created {
        Ok(created) => {
            // A provider admin has no session yet: the answer sends the browser to the provider,
            // which signs the admin in and returns to the wizard (OS6g D4).
            let target = if created.session.is_none() {
                provider_start(&identity).await
            } else {
                None
            };
            let target = target.as_deref().unwrap_or("/");
            let response = if json {
                json_response(StatusCode::OK, &json!({"redirect": target}))
            } else {
                redirect(target)
            };
            let mut response = add_cookie(response, &identity.setup_cookie("", 0));
            if let Some(session) = created.session {
                response = add_cookie(
                    add_cookie(response, &session.set_cookie),
                    &session.clear_legacy_cookies,
                );
            }
            response
        }
        Err(e) => failure(json, e),
    }
}

/// `POST /auth/setup/owner`: creates the local owner on a proven-local, same-origin request while
/// setup is pending with no admin (OV1b D6). `404` once setup is complete, `403 not_local` when the
/// request is not proven local, `409 admin_exists` when an admin exists.
pub(super) async fn owner(State(identity): State<Identity>, parts: Parts) -> Response {
    let json = wants_json(&parts);
    match identity.instance().state().await {
        Ok(SetupState::Pending) => {}
        Ok(SetupState::Complete) => return not_found(),
        Err(e) => return unavailable(json, &e),
    }
    if !identity.proven_local(&parts) {
        return refuse(json, StatusCode::FORBIDDEN, "not_local");
    }
    if !identity.same_origin(&parts.headers) {
        return refuse(json, StatusCode::FORBIDDEN, "forbidden");
    }
    let created = identity
        .instance()
        .create_local_owner(&SessionRequest {
            presented: Some(&parts.headers),
            ip: peer_ip(&parts),
            user_agent: user_agent(&parts),
        })
        .await;
    match created {
        Ok(created) => {
            let response = if json {
                json_response(StatusCode::OK, &json!({"redirect": "/setup"}))
            } else {
                redirect("/setup")
            };
            let mut response = add_cookie(response, &identity.setup_cookie("", 0));
            if let Some(session) = created.session {
                response = add_cookie(
                    add_cookie(response, &session.set_cookie),
                    &session.clear_legacy_cookies,
                );
            }
            response
        }
        Err(SetupError::AdminExists) => refuse(json, StatusCode::CONFLICT, "admin_exists"),
        Err(e) => failure(json, e),
    }
}

/// Where a just-created provider admin signs in: the first enabled provider trusted for email,
/// returning to `/setup`.
async fn provider_start(identity: &Identity) -> Option<String> {
    let providers = identity.effective_providers().await.ok()?;
    providers
        .iter()
        .find(|p| p.enabled && p.kind == ProviderKind::Oidc && p.trusted_for_email)
        .map(|p| super::start_url(p, "/setup", false))
}

/// The page: the exchange runs by itself when the fragment carries a token, or when a pasted code
/// (the bare code or the whole printed link) is submitted; the admin form shows once it succeeds,
/// and at once for a proven-local request (`data-local="1"`, set by the server).
const BODY: &str = "<div class=\"text\"><h1>Set up Wrapt</h1>\
    <p id=\"hint\" class=\"muted\">Enter the setup code that the server printed when Wrapt started. You can paste the whole setup link instead.</p>\
    <p id=\"intro\" class=\"muted\" hidden>Create the first administrator.</p></div>\
    <form id=\"code\">\
    <div class=\"field\"><label for=\"su-code\">Setup code</label><input id=\"su-code\" name=\"code\" type=\"text\" autocomplete=\"off\" spellcheck=\"false\" required></div>\
    <button type=\"submit\">Continue</button></form>\
    <form id=\"admin\" data-local=\"{LOCAL}\" hidden>\
    <div class=\"field\"><label for=\"su-email\">Email</label><input id=\"su-email\" name=\"email\" type=\"email\" autocomplete=\"username\" required></div>\
    <div class=\"field\"><label for=\"su-name\">Name</label><input id=\"su-name\" name=\"display_name\" type=\"text\" autocomplete=\"name\" maxlength=\"100\"></div>\
    <div class=\"field\"><label for=\"su-pass\">Password</label><input id=\"su-pass\" name=\"password\" type=\"password\" autocomplete=\"new-password\" minlength=\"12\"></div>\
    <label class=\"inline faint\"><input name=\"provider\" type=\"checkbox\"> I will use a trusted sign-in provider instead</label>\
    <div class=\"field\"><span class=\"lbl\">This instance is for</span>\
    <label class=\"inline\"><input name=\"preset\" type=\"radio\" value=\"personal\" checked> Personal use</label>\
    <label class=\"inline\"><input name=\"preset\" type=\"radio\" value=\"company\"> A company</label></div>\
    <button type=\"submit\">Create the administrator</button>\
    <p class=\"faint fine\">The setup link works once and expires in 24 hours. After this you finish setup from the admin Home.</p></form>\
    <p id=\"msg\" class=\"fine\" role=\"status\"></p>";

/// Reads the token from the fragment or the code field, removes the fragment from the address bar,
/// exchanges the token and posts the admin form as JSON.
const SCRIPT: &str = "(function(){\
var m=/^#token=([^&]+)/.exec(location.hash),form=document.getElementById('admin'),codeForm=document.getElementById('code'),\
hint=document.getElementById('hint'),intro=document.getElementById('intro'),msg=document.getElementById('msg');\
var BAD='This code is not valid or has expired. Use the setup code printed when Wrapt started. Codes last 24 hours; starting Wrapt again prints a new one.';\
function say(t){msg.textContent=t;}\
function show(){hint.hidden=true;codeForm.hidden=true;intro.hidden=false;form.hidden=false;}\
function post(url,body,done){fetch(url,{method:'POST',credentials:'same-origin',\
headers:{'content-type':'application/json'},body:JSON.stringify(body)}).then(function(r){\
return r.text().then(function(t){var j={};try{j=JSON.parse(t);}catch(e){}done(r,j);});}).catch(function(){\
say('Something went wrong. Try again.');});}\
function codeOf(v){v=v.trim();var i=v.indexOf('#token=');if(i>=0){v=v.slice(i+7);}var a=v.indexOf('&');if(a>=0){v=v.slice(0,a);}\
try{v=decodeURIComponent(v);}catch(e){}return v.trim();}\
function exchange(token){post('/auth/setup/exchange',{token:token},function(r){if(r.ok){say('');show();}else{say(BAD);}});}\
if(m){history.replaceState(null,'',location.pathname+location.search);exchange(decodeURIComponent(m[1]));}\
else if(form.getAttribute('data-local')==='1'){show();}\
else{fetch('/auth/setup/session',{credentials:'same-origin'}).then(function(r){if(r.ok){show();}}).catch(function(){});}\
codeForm.addEventListener('submit',function(e){e.preventDefault();exchange(codeOf(codeForm.elements.code.value));});\
form.addEventListener('submit',function(e){e.preventDefault();\
var el=form.elements,provider=el.provider.checked;\
var body={email:el.email.value,display_name:el.display_name.value,preset:el.preset.value};\
if(provider){body.provider=true;}else{body.password=el.password.value;}\
post('/auth/setup/admin',body,function(r,j){\
if(r.ok){location.assign(j.redirect||'/');}\
else if(j.error==='invalid_password'){say('That password is not accepted. Use at least 12 characters that are not common and do not contain your email.');}\
else if(j.error==='no_trusted_provider'){say('No trusted sign-in provider is set up yet. Choose a password instead.');}\
else if(j.error==='email_unavailable'||j.error==='invalid_email'){say('That email address cannot be used.');}\
else{say(BAD);}});});\
})();";

/// Any other method on a setup route: `404` once setup is complete (nothing answers), else `405`.
pub(super) async fn wrong_method(State(identity): State<Identity>) -> Response {
    match identity.instance().state().await {
        Ok(SetupState::Complete) => not_found(),
        Ok(SetupState::Pending) => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
            response
        }
        Err(e) => unavailable(false, &e),
    }
}

pub(super) async fn page(State(identity): State<Identity>, parts: Parts) -> Response {
    match identity.instance().state().await {
        Ok(SetupState::Complete) => return not_found(),
        Ok(SetupState::Pending) => {}
        Err(e) => return unavailable(false, &e),
    }
    // With the SPA served, the shell answers while setup is pending, with or without an admin: the
    // SPA decides between the first-admin form and the wizard (OS6g D2).
    if let Some(shell) = identity.spa_shell() {
        return shell.index().await.unwrap_or_else(not_found);
    }
    match identity.instance().has_admin().await {
        Ok(true) => found("/"),
        Ok(false) => {
            let local = if identity.proven_local(&parts) {
                "1"
            } else {
                "0"
            };
            html::card_with_script(
                StatusCode::OK,
                "Set up Wrapt",
                &BODY.replace("{LOCAL}", local),
                SCRIPT,
            )
        }
        Err(e) => unavailable(false, &e),
    }
}
