//! The unauthenticated invite endpoints (ADR-0109 §3, plan §3.2): `POST /auth/invite/preview`,
//! `POST /auth/invite/start` and `GET /auth/invite/retry`, and the signed retry cookie a refused
//! invite sign-in leaves behind.
//!
//! The retry cookie holds the invite **id** (never the token) and an expiry, authenticated with
//! HMAC-SHA256 under a key derived (domain-separated SHA-256) from a server secret: the ticket
//! signing key when one is configured, else the Google client secret. With neither there is no
//! key: the cookie is never set and always refused. It lives 15 minutes.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use http::StatusCode;
use http::request::Parts;
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;
use uuid::Uuid;
use wrapt_core::{ErrorCode, Problem};

use super::oidc::{self, AuthRequest};
use super::signup::{self as form, Fields};
use super::{
    add_cookie, cookie_value, html, json_response, oidc_flow, peer_ip, query_map, redirect, secs,
    user_agent,
};
use crate::invites::{Invite, InvitePasswordFailure, InviteRefusal, InviteState, token_hash};
use crate::password::SessionRequest;
use crate::providers::{AuthProvider, Preset, ProviderKind};
use crate::secrets::{b64, sha256};
use crate::{Identity, IdentityError};
use wrapt_core::principal::PrincipalKind;

/// How long the retry cookie lives.
pub(super) const RETRY_COOKIE_SECS: u32 = 15 * 60;

/// A problem document (`application/problem+json`) with extension members.
fn problem(code: ErrorCode, extensions: &[(&str, Value)]) -> Response {
    let mut problem = Problem::new(code);
    for (name, value) in extensions {
        problem = problem.extension(*name, value.clone());
    }
    let status = StatusCode::from_u16(problem.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = json_response(
        status,
        &serde_json::to_value(&problem).unwrap_or(Value::Null),
    );
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/problem+json"),
    );
    response
}

fn not_found() -> Response {
    problem(ErrorCode::NotFound, &[])
}

fn forbidden() -> Response {
    problem(ErrorCode::Forbidden, &[])
}

fn failed(error: &IdentityError) -> Response {
    tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(error), "identity: an invite endpoint failed");
    match error {
        IdentityError::ServiceUnavailable(_) | IdentityError::Db(_) => {
            problem(ErrorCode::ServiceUnavailable, &[])
        }
        _ => problem(ErrorCode::Internal, &[]),
    }
}

// --- the retry cookie ------------------------------------------------------------------------

/// HMAC-SHA256 (RFC 2104).
fn hmac_sha256(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
    let mut inner = Vec::with_capacity(64 + message.len());
    let mut outer = Vec::with_capacity(96);
    let mut block = [0_u8; 64];
    block[..32].copy_from_slice(key);
    inner.extend(block.iter().map(|b| b ^ 0x36));
    inner.extend_from_slice(message);
    outer.extend(block.iter().map(|b| b ^ 0x5c));
    outer.extend_from_slice(&sha256(&inner));
    sha256(&outer)
}

impl Identity {
    /// The retry-cookie key, or `None` when the server has no secret to derive one from (then
    /// the cookie is never set and never accepted).
    fn retry_key(&self) -> Option<[u8; 32]> {
        // The first non-empty secret the server has. An OIDC-only instance has neither a ticket
        // key nor a Google secret, but its providers' secrets are sealed under the provider key.
        let config = self.config();
        let candidates = [
            config.tickets.signing_key.as_ref(),
            Some(&config.google.client_secret),
            config.provider_secret_key.as_ref(),
        ];
        let secret = candidates
            .into_iter()
            .flatten()
            .find(|s| !s.expose().trim().is_empty())?;
        let mut material = b"harness.invite_retry.v1".to_vec();
        material.extend_from_slice(secret.expose().as_bytes());
        Some(sha256(&material))
    }

    fn retry_cookie_name(&self) -> &'static str {
        if self.secure() {
            "__Host-wrapt_invite_retry"
        } else {
            "wrapt_invite_retry"
        }
    }

    /// The `Set-Cookie` value that carries `invite_id` for the retry endpoints.
    pub(super) fn retry_cookie(&self, invite_id: Uuid) -> Option<String> {
        let key = self.retry_key()?;
        let expires = secs(self.system_cx().now()) + i64::from(RETRY_COOKIE_SECS);
        let payload = format!("{invite_id}.{expires}");
        let mac = b64(&hmac_sha256(&key, payload.as_bytes()));
        let secure = if self.secure() { "; Secure" } else { "" };
        Some(format!(
            "{}={payload}.{mac}; HttpOnly; SameSite=Lax; Path=/; Max-Age={RETRY_COOKIE_SECS}{secure}",
            self.retry_cookie_name()
        ))
    }

    /// The invite id in a valid, unexpired retry cookie.
    fn retry_invite_id(&self, headers: &http::HeaderMap) -> Option<Uuid> {
        let key = self.retry_key()?;
        let value = cookie_value(headers, self.retry_cookie_name())?;
        let (payload, mac) = value.rsplit_once('.')?;
        let expected = b64(&hmac_sha256(&key, payload.as_bytes()));
        if !bool::from(expected.as_bytes().ct_eq(mac.as_bytes())) {
            return None;
        }
        let (id, expires) = payload.split_once('.')?;
        let expires: i64 = expires.parse().ok()?;
        (expires > secs(self.system_cx().now()))
            .then(|| Uuid::parse_str(id).ok())
            .flatten()
    }
}

// --- the endpoints ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct TokenBody {
    token: Option<String>,
    /// The slug of the OIDC provider to sign in with (`start` only).
    provider: Option<String>,
}

fn token_body(body: &Bytes) -> Option<TokenBody> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Some(TokenBody::default());
    }
    serde_json::from_slice(body).ok()
}

fn invite_summary(invite: &Invite) -> Value {
    json!({
        "state": invite.state.as_str(),
        "email": invite.email,
        "role": invite.role.as_str(),
        "invited_by_name": invite.invited_by_name,
    })
}

/// `POST /auth/invite/preview`: what the invite page shows. Nothing is consumed.
pub(super) async fn preview(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    if !identity.same_origin(&parts.headers) {
        return forbidden();
    }
    let Some(TokenBody {
        token: Some(token), ..
    }) = token_body(&body)
    else {
        return not_found();
    };
    match identity.preview_invite(&token).await {
        Ok(Some(invite)) => {
            let mut summary = invite_summary(&invite);
            summary["expires_at"] = json!(invite.expires_at);
            match identity.invite_methods().await {
                Ok(methods) => {
                    summary["methods"] = methods
                        .iter()
                        .map(|m| {
                            json!({"kind": m.kind, "slug": m.slug, "display_name": m.display_name})
                        })
                        .collect();
                }
                Err(e) => return failed(&e),
            }
            json_response(StatusCode::OK, &summary)
        }
        Ok(None) => not_found(),
        Err(e) => failed(&e),
    }
}

/// The enabled OIDC provider an invite sign-in starts at: the one named by `slug`, else Google
/// when it is enabled, else the first enabled one. `503` when none is enabled, `404` for a slug
/// that is not an enabled OIDC provider (the password row never is one).
async fn choose_provider(
    identity: &Identity,
    slug: Option<&str>,
) -> Result<AuthProvider, Box<Response>> {
    let providers = identity
        .effective_providers()
        .await
        .map_err(|e| Box::new(failed(&e)))?;
    let usable = |p: &AuthProvider| {
        p.enabled
            && p.kind == ProviderKind::Oidc
            && (p.preset == Some(Preset::Google) || p.id.is_some())
    };
    let chosen = match slug {
        Some(slug) => {
            let found = providers.into_iter().find(|p| usable(p) && p.slug == slug);
            return found.ok_or_else(|| Box::new(not_found()));
        }
        None => {
            let google = providers
                .iter()
                .position(|p| usable(p) && p.preset == Some(Preset::Google));
            google.or_else(|| providers.iter().position(usable))
        }
    };
    chosen
        .and_then(|i| providers.into_iter().nth(i))
        .ok_or_else(|| Box::new(problem(ErrorCode::ServiceUnavailable, &[])))
}

/// `POST /auth/invite/start`: stores the invite's hash in a fresh login state and answers the
/// authorization URL of the chosen provider (the body's optional `provider` slug; omitted, Google
/// when enabled, else the first enabled provider). An empty body takes the invite from the retry
/// cookie and asks Google for the account chooser.
pub(super) async fn start(State(identity): State<Identity>, parts: Parts, body: Bytes) -> Response {
    if !identity.same_origin(&parts.headers) {
        return forbidden();
    }
    let Some(TokenBody { token, provider }) = token_body(&body) else {
        return problem(ErrorCode::MalformedRequest, &[]);
    };
    let provider = match choose_provider(&identity, provider.as_deref()).await {
        Ok(provider) => provider,
        Err(response) => return *response,
    };
    let (invite, hash, retry) = match token {
        Some(token) => match identity.preview_invite(&token).await {
            Ok(Some(invite)) => (invite, token_hash(&token), false),
            Ok(None) => return not_found(),
            Err(e) => return failed(&e),
        },
        None => {
            let Some(id) = identity.retry_invite_id(&parts.headers) else {
                return not_found();
            };
            match identity.invite_with_hash(id).await {
                Ok(Some((invite, hash))) => (invite, hash, true),
                Ok(None) => return not_found(),
                Err(e) => return failed(&e),
            }
        }
    };
    if invite.state != InviteState::Pending {
        return problem(
            ErrorCode::Conflict,
            &[("state", json!(invite.state.as_str()))],
        );
    }
    let ret = identity.return_path(query_map(&parts).get("return").map(String::as_str));
    let google = provider.preset == Some(Preset::Google);
    // Google's logins record no provider (its route identifies them); every other one does.
    let provider_id = if google { None } else { provider.id };
    let begun = oidc_flow::begin(&identity, &ret, false, Some(&hash), retry, provider_id).await;
    let Ok((state, nonce, binding, verifier)) = begun else {
        return problem(ErrorCode::Internal, &[]);
    };
    let Ok(client) = identity
        .web()
        .provider
        .client(&identity, &provider, false)
        .await
    else {
        return problem(ErrorCode::ServiceUnavailable, &[]);
    };
    // The hosted-domain hint is Google's, and a guest may use any Google account.
    let hd = (google && invite.role != wrapt_core::principal::Role::Guest)
        .then(|| {
            identity
                .config()
                .workspace_domains
                .first()
                .map(String::as_str)
        })
        .flatten();
    let url = oidc::authorize_url(
        &client,
        &AuthRequest {
            state: &state,
            nonce: &nonce,
            verifier: &verifier,
            hd,
            scopes: &provider.scopes,
            step_up: false,
            prompt_select: retry,
        },
    );
    add_cookie(
        json_response(
            StatusCode::OK,
            &json!({ "authorization_url": url.as_str() }),
        ),
        &identity.oidc_cookie(&binding, 600),
    )
}

/// `GET /auth/invite/retry`: the invite a refused sign-in left in the retry cookie.
pub(super) async fn retry(State(identity): State<Identity>, parts: Parts) -> Response {
    let Some(id) = identity.retry_invite_id(&parts.headers) else {
        return not_found();
    };
    match identity.invite_by_id(id).await {
        Ok(Some(invite)) => json_response(StatusCode::OK, &invite_summary(&invite)),
        Ok(None) => not_found(),
        Err(e) => failed(&e),
    }
}

// --- the password path and the page ----------------------------------------------------------

fn refusal_code(refusal: InviteRefusal) -> &'static str {
    match refusal {
        InviteRefusal::Unknown => "invite_invalid",
        InviteRefusal::Used => "invite_used",
        InviteRefusal::Revoked => "invite_revoked",
        InviteRefusal::Expired => "invite_expired",
    }
}

/// `POST /auth/invite/password` `{token, display_name, password}`: the app's `Origin` first (a
/// missing or foreign one is `403` before anything is read or consumed), then the redemption of
/// [`Identity::redeem_invite_with_password`] and a password session cookie.
pub(super) async fn password(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    let (json, fields): (bool, Fields) = match form::open(&identity, &parts, &body) {
        Ok(ok) => ok,
        Err(response) => return *response,
    };
    let result = identity
        .redeem_invite_with_password(
            &fields.token,
            fields.display_name.as_deref(),
            &fields.password,
            &SessionRequest {
                presented: Some(&parts.headers),
                ip: peer_ip(&parts),
                user_agent: user_agent(&parts),
            },
        )
        .await;
    match result {
        Ok(done) => {
            // A member or admin who has not finished the checklist lands on the welcome page.
            let gated = identity
                .principal_for(done.user_id, PrincipalKind::Session)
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
                add_cookie(response, &done.session.set_cookie),
                &done.session.clear_legacy_cookies,
            )
        }
        Err(InvitePasswordFailure::Refused(refusal)) => form::refuse(
            json,
            StatusCode::BAD_REQUEST,
            refusal_code(refusal),
            "This invite is not valid.",
        ),
        Err(InvitePasswordFailure::Policy(violation)) => {
            if json {
                json_response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    &json!({"error": "invalid_password", "code": violation.code()}),
                )
            } else {
                form::refuse(
                    false,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_password",
                    "That password is not accepted.",
                )
            }
        }
        Err(InvitePasswordFailure::Unavailable) => form::not_found(),
        Err(InvitePasswordFailure::Error(e)) => form::failed(json, &e),
    }
}

const ACCEPT_BODY: &str = "<p id=\"msg\" role=\"status\">Open the link you were sent to continue.</p>\
<div id=\"invite\" hidden>\
<p id=\"who\"></p>\
<form id=\"pw\" hidden>\
<label>Name<input name=\"display_name\" type=\"text\" autocomplete=\"name\" maxlength=\"100\"></label>\
<label>Password<input name=\"password\" type=\"password\" autocomplete=\"new-password\" minlength=\"12\" required></label>\
<button type=\"submit\">Join with a password</button></form>\
<div id=\"oidc\"></div></div>";

/// Reads the token from the fragment (`#<token>`), removes it from the address bar, previews the
/// invite and lists its methods. Built with `textContent`: no server value is parsed as markup.
const ACCEPT_SCRIPT: &str = "(function(){\
var token=decodeURIComponent((location.hash||'').replace(/^#/,'')),msg=document.getElementById('msg'),\
box=document.getElementById('invite'),who=document.getElementById('who'),pw=document.getElementById('pw'),\
oidc=document.getElementById('oidc');\
if(!token){return;}\
history.replaceState(null,'',location.pathname+location.search);\
function say(t){msg.textContent=t;}\
function post(url,body){return fetch(url,{method:'POST',credentials:'same-origin',\
headers:{'content-type':'application/json'},body:JSON.stringify(body)}).then(function(r){\
return r.json().catch(function(){return {};}).then(function(j){return {ok:r.ok,status:r.status,j:j};});});}\
post('/auth/invite/preview',{token:token}).then(function(r){\
if(!r.ok){say('This invite is not valid. Ask for a new one.');return;}\
var j=r.j;\
if(j.state!=='pending'){say(j.state==='redeemed'?'This invite was already used.':\
j.state==='revoked'?'This invite was cancelled.':'This invite has expired. Ask for a new one.');return;}\
msg.textContent='';box.hidden=false;\
who.textContent=(j.invited_by_name||'An administrator')+' invited '+j.email+' as '+j.role+'.';\
var any=false;\
(j.methods||[]).forEach(function(m){any=true;\
if(m.kind==='password'){pw.hidden=false;return;}\
var b=document.createElement('button');b.type='button';b.textContent='Continue with '+m.display_name;\
b.addEventListener('click',function(){post('/auth/invite/start',{token:token,provider:m.slug}).then(function(s){\
if(s.ok&&s.j.authorization_url){location.assign(s.j.authorization_url);}\
else{say('That sign-in method is not available right now.');}});});\
oidc.appendChild(b);});\
if(!any){say('This workspace has no sign-in method turned on. Ask an administrator.');}\
});\
pw.addEventListener('submit',function(e){e.preventDefault();\
var body={token:token,password:pw.elements.password.value};\
if(pw.elements.display_name.value){body.display_name=pw.elements.display_name.value;}\
post('/auth/invite/password',body).then(function(r){\
if(r.ok&&r.j.redirect){location.assign(r.j.redirect);}\
else if(r.j.error==='invalid_password'){say('That password is not accepted. Use at least 12 characters that are not common and do not contain your email.');}\
else{say('This invite is not valid. Ask for a new one.');}});});\
})();";

/// `GET /auth/invite/accept`: the server page an invite link opens on an instance with no
/// external sign-in provider. It holds no token (the script reads the URL fragment).
pub(super) async fn accept_page(State(identity): State<Identity>) -> Response {
    if identity.spa_shell().is_some() {
        return super::found("/invite");
    }
    html::page_with_script(
        StatusCode::OK,
        "Accept your invite",
        ACCEPT_BODY,
        ACCEPT_SCRIPT,
    )
}
