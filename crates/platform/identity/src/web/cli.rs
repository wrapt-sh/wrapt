//! The server side of the CLI loopback login (ADR-0012 plan D7, RFC 8252 with PKCE):
//! the metadata document, the consent page and its JSON post, and the token endpoint.
//!
//! The browser belongs to the public origin (session cookie, login redirects, the `Origin` check);
//! the CLI reads the metadata document from its API base and opens the authorization endpoint it
//! names. Nothing here logs a code, a verifier, a token or a CSRF token.

use std::net::{Ipv4Addr, Ipv6Addr};

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use http::request::Parts;
use http::{HeaderValue, StatusCode, header};
use serde::Deserialize;
use serde_json::json;
use sqlx::query;
use subtle::ConstantTimeEq as _;
use url::{Host, Url};
use uuid::Uuid;
use wrapt_authz::require_step_up;
use wrapt_core::HasErrorCode as _;
use wrapt_core::auth::Credentials;
use wrapt_core::principal::{MODULES, Principal, PrincipalKind};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::{cookie_value, form_map, html, json_response, peer_ip, query_map, redirect, urlencode};
use crate::secrets::{b64, b64_32, plus, random, sha256};
use wrapt_core::auth::legacy_session_cookie_names;

use crate::sessions::{DEV_HTTP_SESSION_COOKIE, SESSION_COOKIE, Tier, effective_expiry};
use crate::tokens::CreatedPat;
use crate::{Authentication, Identity, IdentityError, Listener, SCHEMA};

/// How long a code works.
const CODE_TTL_SECS: i64 = 120;
/// The label of the token a CLI login creates.
const TOKEN_NAME: &str = "Wrapt CLI";
const STATE_MIN: usize = 16;
const STATE_MAX: usize = 128;
const VERIFIER_MIN: usize = 43;
const VERIFIER_MAX: usize = 128;

/// What the consent page's script does: posts the decision as JSON with the CSRF token (so the
/// stack's own CSRF rules apply) and follows the redirect it gets back. Static: no request data.
const CONSENT_SCRIPT: &str = "(function(){\
var c=document.getElementById('consent');\
var buttons=document.querySelectorAll('button');\
function send(decision){\
buttons.forEach(function(b){b.disabled=true});\
fetch('/auth/cli/authorize',{method:'POST',credentials:'same-origin',\
headers:{'Content-Type':'application/json','X-CSRF-Token':c.dataset.csrf},\
body:JSON.stringify({state:c.dataset.state,redirect_uri:c.dataset.redirectUri,\
code_challenge:c.dataset.codeChallenge,decision:decision})})\
.then(function(r){if(!r.ok){throw new Error('refused')}return r.json()})\
.then(function(j){window.location.assign(j.redirect)})\
.catch(function(){document.getElementById('err').hidden=false;\
buttons.forEach(function(b){b.disabled=false})})}\
document.getElementById('allow').addEventListener('click',function(){send('allow')});\
document.getElementById('deny').addEventListener('click',function(){send('deny')})})();";

// --- parameters -----------------------------------------------------------------------------

/// The validated authorization parameters.
struct Params {
    redirect_uri: Url,
    state: String,
    code_challenge: String,
}

/// `http://127.0.0.1:<port>/<path>` or `http://[::1]:<port>/<path>` exactly (RFC 8252 section 7.3):
/// no `localhost`, no userinfo, no query, no fragment, a real port, and the canonical spelling.
pub(super) fn loopback_redirect(raw: &str) -> Option<Url> {
    if raw.contains(['?', '#', '\\', '@']) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    let host_ok = match url.host()? {
        Host::Ipv4(ip) => ip == Ipv4Addr::LOCALHOST,
        Host::Ipv6(ip) => ip == Ipv6Addr::LOCALHOST,
        Host::Domain(_) => false,
    };
    let ok = host_ok
        && url.scheme() == "http"
        && url.port().is_some_and(|p| p != 0)
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.as_str() == raw;
    ok.then_some(url)
}

pub(super) fn url_safe(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(super) fn valid_state(state: &str) -> bool {
    (STATE_MIN..=STATE_MAX).contains(&state.len()) && url_safe(state)
}

/// 43 base64url characters standing for a SHA-256 value.
pub(super) fn valid_challenge(challenge: &str) -> bool {
    url_safe(challenge) && b64_32(challenge).is_some()
}

/// Checks `redirect_uri`, `state` and `code_challenge`. `None` for any failure.
fn check_params(redirect_uri: &str, state: &str, code_challenge: &str) -> Option<Params> {
    Some(Params {
        redirect_uri: loopback_redirect(redirect_uri)?,
        state: valid_state(state).then(|| state.to_owned())?,
        code_challenge: valid_challenge(code_challenge).then(|| code_challenge.to_owned())?,
    })
}

// --- responses ------------------------------------------------------------------------------

pub(super) fn json_error(status: StatusCode, error: &str) -> Response {
    json_response(status, &json!({ "error": error }))
}

/// An RFC 6749 section 5.2 error: always `400`, never `Set-Cookie`, never cached.
pub(super) fn oauth_error(error: &str) -> Response {
    let mut response = json_error(StatusCode::BAD_REQUEST, error);
    response
        .headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    response
}

/// A page for a request that cannot be served. `message` is static text.
fn cli_error_page(status: StatusCode, message: &str) -> Response {
    html::page(
        status,
        "Cannot authorize the CLI",
        &format!(
            "<p>{}</p><p>Close this tab and start the login again from the CLI.</p>",
            html::escape(message)
        ),
    )
}

pub(super) fn server_failure(error: &IdentityError, what: &str) -> StatusCode {
    tracing::warn!(code = ?error.error_code(), "identity: {what}");
    match error {
        IdentityError::ServiceUnavailable(_) | IdentityError::Db(_) => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

// --- the metadata document -------------------------------------------------------------------

/// `GET /.well-known/oauth-authorization-server`: the RFC 8414 subset the CLI login needs, from
/// the public origin (not the request's host).
pub(super) async fn metadata(State(identity): State<Identity>) -> Response {
    let origin = identity.origin_string();
    json_response(
        StatusCode::OK,
        &json!({
            "issuer": origin,
            "authorization_endpoint": format!("{origin}/auth/cli/authorize"),
            "token_endpoint": format!("{origin}/api/v1/auth/token"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
        }),
    )
}

// --- the consent page ------------------------------------------------------------------------

/// The browser session of the request, resolved from the cookie alone (a stray `Authorization`
/// header changes nothing, as at sign-out).
pub(super) async fn session_of(
    identity: &Identity,
    parts: &Parts,
) -> Result<Option<(std::sync::Arc<Principal>, crate::SessionInfo)>, IdentityError> {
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
        .await?;
    Ok(match resolved {
        Authentication::Session { principal, session } => Some((principal, session)),
        _ => None,
    })
}

/// `GET /auth/cli/authorize`.
pub(super) async fn authorize_page(State(identity): State<Identity>, parts: Parts) -> Response {
    let query = query_map(&parts);
    let get = |name: &str| query.get(name).map_or("", String::as_str);
    let params = if get("response_type") == "code" && get("code_challenge_method") == "S256" {
        check_params(get("redirect_uri"), get("state"), get("code_challenge"))
    } else {
        None
    };
    // Invalid parameters never reach the redirect URI, and never reach the sign-in page either.
    let Some(params) = params else {
        return cli_error_page(
            StatusCode::BAD_REQUEST,
            "The login request is not valid, so nothing was sent anywhere.",
        );
    };
    let session = match session_of(&identity, &parts).await {
        Ok(session) => session,
        Err(e) => {
            let status = server_failure(&e, "the CLI authorization could not resolve the session");
            return cli_error_page(status, "Something went wrong. Try again.");
        }
    };
    let return_to = parts
        .uri
        .path_and_query()
        .map_or("/auth/cli/authorize", |pq| pq.as_str());
    let Some((principal, session)) = session else {
        return redirect(&format!("/auth/login?return={}", urlencode(return_to)));
    };
    // A person the first-run gate still holds cannot mint a CLI credential (ADR-0109 §4).
    if principal.onboarding_pending {
        return html::page(
            StatusCode::FORBIDDEN,
            "Finish setting up first",
            "<p>Finish setting up your Wrapt account before you connect the CLI.</p>\
             <a class=\"button\" href=\"/welcome\">Continue setting up</a>",
        );
    }
    if require_step_up(&principal, identity.system_cx().now()).is_err() {
        return html::page(
            StatusCode::OK,
            "Sign in again",
            &format!(
                "<p>To let the Wrapt CLI act as you, please sign in again. \
                 Your last sign-in is too old for this.</p>\
                 <a class=\"button\" href=\"/auth/login?step_up=1&amp;return={}\">Sign in again</a>",
                html::escape(&urlencode(return_to))
            ),
        );
    }
    let body = format!(
        "<div id=\"consent\" data-csrf=\"{csrf}\" data-state=\"{state}\" \
         data-redirect-uri=\"{redirect}\" data-code-challenge=\"{challenge}\">\
         <p>Allow the Wrapt CLI on this computer to act as you?</p>\
         <p>It will be able to read and write in these modules, with your rights: {modules}.</p>\
         <p>The access lasts 90 days. You can revoke it at any time in your settings.</p>\
         <p>The result goes only to <code>{redirect}</code> on this computer.</p>\
         <button type=\"button\" id=\"allow\">Allow</button>\
         <button type=\"button\" class=\"secondary\" id=\"deny\">Deny</button>\
         <p id=\"err\" hidden>Something went wrong. Close this tab and try again.</p></div>",
        csrf = html::escape(&session.csrf_token),
        state = html::escape(&params.state),
        redirect = html::escape(params.redirect_uri.as_str()),
        challenge = html::escape(&params.code_challenge),
        modules = html::escape(
            &MODULES
                .iter()
                .filter(|m| !crate::tokens::is_unlisted_module(m))
                .copied()
                .collect::<Vec<_>>()
                .join(", "),
        ),
    );
    html::page_with_script(
        StatusCode::OK,
        "Authorize the Wrapt CLI",
        &body,
        CONSENT_SCRIPT,
    )
}

// --- the consent post ------------------------------------------------------------------------

#[derive(Deserialize)]
struct Consent {
    state: String,
    redirect_uri: String,
    code_challenge: String,
    decision: String,
}

/// `POST /auth/cli/authorize` (JSON).
pub(super) async fn authorize(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    let session = match session_of(&identity, &parts).await {
        Ok(session) => session,
        Err(e) => {
            let status = server_failure(&e, "the CLI consent could not resolve the session");
            return json_error(status, "server_error");
        }
    };
    let Some((principal, session)) = session else {
        return json_error(StatusCode::UNAUTHORIZED, "unauthenticated");
    };
    let sent = parts
        .headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok());
    let token_ok =
        sent.is_some_and(|t| bool::from(t.as_bytes().ct_eq(session.csrf_token.as_bytes())));
    let origin_ok = parts
        .headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        == Some(identity.origin_string().as_str());
    if !token_ok || !origin_ok {
        return json_error(StatusCode::FORBIDDEN, "forbidden");
    }
    if principal.onboarding_pending {
        return json_error(StatusCode::FORBIDDEN, "onboarding_required");
    }
    let is_json = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
    let consent = is_json
        .then(|| serde_json::from_slice::<Consent>(&body).ok())
        .flatten();
    let Some(consent) = consent else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let Some(params) = check_params(
        &consent.redirect_uri,
        &consent.state,
        &consent.code_challenge,
    ) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let allow = match consent.decision.as_str() {
        "allow" => true,
        "deny" => false,
        _ => return json_error(StatusCode::BAD_REQUEST, "invalid_request"),
    };
    let cx = identity.system_cx();
    let now = cx.now();
    if require_step_up(&principal, now).is_err() {
        return json_error(StatusCode::FORBIDDEN, "step_up_required");
    }

    let mut target = params.redirect_uri.clone();
    if allow {
        match store_code(&identity, &principal, session.id, &params, now).await {
            Ok(code) => {
                target
                    .query_pairs_mut()
                    .append_pair("code", &code)
                    .append_pair("state", &params.state);
            }
            Err(e) => {
                let status = server_failure(&e, "the CLI consent could not store the code");
                return json_error(status, "server_error");
            }
        }
    } else {
        target
            .query_pairs_mut()
            .append_pair("error", "access_denied")
            .append_pair("state", &params.state);
    }
    json_response(StatusCode::OK, &json!({ "redirect": target.as_str() }))
}

/// Stores a new code (its SHA-256 only) and returns the code.
async fn store_code(
    identity: &Identity,
    principal: &Principal,
    session_id: Uuid,
    params: &Params,
    now: Timestamp,
) -> Result<String, IdentityError> {
    let code = b64(&random::<32>()?);
    let hash = sha256(code.as_bytes());
    let cx = identity.system_cx();
    let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
    query!(
        "INSERT INTO identity.cli_login
             (code_hash, user_id, session_id, code_challenge, redirect_uri, created_at, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
        hash.as_slice(),
        principal.user_id.as_uuid(),
        session_id,
        params.code_challenge,
        params.redirect_uri.as_str(),
        now,
        plus(now, CODE_TTL_SECS)
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(code)
}

// --- the token endpoint ----------------------------------------------------------------------

/// `POST /api/v1/auth/token` (`application/x-www-form-urlencoded`, RFC 6749 section 4.1.3 and
/// RFC 7636). A public client sends no credential, so any `Authorization` header or session
/// cookie is refused: the response (which holds the new token) then never belongs to an
/// authenticated request.
pub(super) async fn token(State(identity): State<Identity>, parts: Parts, body: Bytes) -> Response {
    let has_credential = parts.headers.contains_key(header::AUTHORIZATION)
        || [SESSION_COOKIE, DEV_HTTP_SESSION_COOKIE]
            .into_iter()
            .flat_map(|name| {
                std::iter::once(name).chain(legacy_session_cookie_names(name).iter().copied())
            })
            .any(|name| cookie_value(&parts.headers, name).is_some());
    let is_form = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| {
            v.trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        });
    if has_credential || !is_form {
        return oauth_error("invalid_request");
    }
    let form = form_map(&body);
    let field = |name: &str| form.get(name).map(String::as_str);
    let (Some(grant_type), Some(code), Some(verifier), Some(redirect_uri)) = (
        field("grant_type"),
        field("code"),
        field("code_verifier"),
        field("redirect_uri"),
    ) else {
        return oauth_error("invalid_request");
    };
    if grant_type != "authorization_code" {
        return oauth_error("unsupported_grant_type");
    }
    match exchange(&identity, code, verifier, redirect_uri).await {
        Ok(Some(created)) => {
            let now = identity.system_cx().now().as_jiff().as_second();
            let expires_in = created.expires_at.as_jiff().as_second() - now;
            let scope = created
                .scopes
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ");
            let mut response = json_response(
                StatusCode::OK,
                &json!({
                    "access_token": created.token,
                    "token_type": "bearer",
                    "expires_in": expires_in,
                    "scope": scope,
                }),
            );
            response
                .headers_mut()
                .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
            response
        }
        Ok(None) => oauth_error("invalid_grant"),
        Err(IdentityError::OnboardingRequired) => {
            json_error(StatusCode::FORBIDDEN, "onboarding_required")
        }
        Err(e) => {
            let status = server_failure(&e, "the CLI token exchange failed");
            json_error(status, "server_error")
        }
    }
}

pub(super) fn valid_verifier(verifier: &str) -> bool {
    (VERIFIER_MIN..=VERIFIER_MAX).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// Redeems a code. `Ok(None)` is `invalid_grant`, whichever check failed.
///
/// One transaction locks the code, requires it unused and unexpired, and marks it used before it
/// checks anything else, so a code that reached its row is spent whatever follows (a wrong
/// verifier burns it). The token is created in the same transaction. A database failure rolls the
/// whole transaction back and the code stays usable.
async fn exchange(
    identity: &Identity,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<Option<CreatedPat>, IdentityError> {
    if b64_32(code).is_none() {
        return Ok(None);
    }
    let hash = sha256(code.as_bytes());
    let cx = identity.system_cx();
    let now = cx.now();

    // Who the code is for, to find their session tier, before the row is locked: resolving a
    // principal needs its own connection, which must not be held while this one is locked.
    let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
    let owner = query!(
        "SELECT user_id FROM identity.cli_login WHERE code_hash = $1",
        hash.as_slice()
    )
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    let Some(owner) = owner else {
        return Ok(None);
    };
    let user = wrapt_core::id::UserId::from_uuid(owner.user_id);
    let principal = identity.principal_for(user, PrincipalKind::Session).await?;
    if principal.as_ref().is_some_and(|p| p.onboarding_pending) {
        return Err(IdentityError::OnboardingRequired);
    }

    let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
    let Some(row) = query!(
        "SELECT session_id, code_challenge, redirect_uri, expires_at, used_at
         FROM identity.cli_login WHERE code_hash = $1 FOR UPDATE",
        hash.as_slice()
    )
    .fetch_optional(&mut *tx)
    .await?
    else {
        tx.rollback().await?;
        return Ok(None);
    };
    if row.used_at.is_some() || now >= row.expires_at {
        tx.rollback().await?;
        return Ok(None);
    }
    query!(
        "UPDATE identity.cli_login SET used_at = $2 WHERE code_hash = $1",
        hash.as_slice(),
        now
    )
    .execute(&mut *tx)
    .await?;

    let challenge_ok = valid_verifier(verifier)
        && bool::from(
            b64(&sha256(verifier.as_bytes()))
                .as_bytes()
                .ct_eq(row.code_challenge.as_bytes()),
        );
    let redirect_ok = bool::from(redirect_uri.as_bytes().ct_eq(row.redirect_uri.as_bytes()));
    let session_live = match &principal {
        Some(principal) => {
            let session = query!(
                "SELECT user_id, created_at, last_seen_at, idle_expires_at, expires_at
                 FROM identity.session WHERE id = $1 AND revoked_at IS NULL",
                row.session_id
            )
            .fetch_optional(&mut *tx)
            .await?;
            session.is_some_and(|s| {
                let (absolute, idle) = effective_expiry(
                    Tier::of(principal),
                    s.created_at,
                    s.last_seen_at,
                    s.expires_at,
                    s.idle_expires_at,
                );
                s.user_id == owner.user_id && now < absolute && now < idle
            })
        }
        None => false,
    };
    if !(challenge_ok && redirect_ok && session_live) {
        // The code stays spent.
        tx.commit().await?;
        return Ok(None);
    }
    match identity
        .tokens()
        .create_for_cli_login(&mut tx, user, TOKEN_NAME, row.session_id, now)
        .await
    {
        Ok(created) => {
            tx.commit().await?;
            Ok(Some(created))
        }
        // The user stopped being active between the checks: nothing was written but the mark.
        Err(IdentityError::Unauthenticated) => {
            tx.commit().await?;
            Ok(None)
        }
        Err(e) => Err(e),
    }
}
