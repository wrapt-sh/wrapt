//! The desktop sign-in through the system browser (OS3g, ADR-0116 section 2, ADR-0009), modelled
//! on the CLI loopback login in [`super::cli`]:
//!
//! * `GET` and `POST /auth/desktop/authorize`: the consent leg, opened in the system browser;
//! * `POST /auth/desktop/token`: redeems the one-time code (PKCE) for a login ticket and, for a
//!   sign-in, a read-only token for the shell's background use;
//! * `POST /auth/desktop/session`: the webview redeems the ticket and receives the session cookie.
//!
//! The shell keeps a PKCE verifier and a binding per pending login and sends only their SHA-256
//! values to the authorize leg. The code is worthless without the verifier; the ticket is
//! worthless without the binding and an `Origin` of the instance, which a `workplace://` link can
//! never carry. Nothing here logs a code, a verifier, a binding, a ticket, a token or a CSRF token.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use http::request::Parts;
use http::{HeaderValue, StatusCode, header};
use serde::Deserialize;
use serde_json::json;
use subtle::ConstantTimeEq as _;
use url::Url;
use uuid::Uuid;
use wrapt_authz::require_step_up;
use wrapt_core::HasErrorCode as _;
use wrapt_core::auth::legacy_session_cookie_names;
use wrapt_core::id::UserId;
use wrapt_core::principal::{MODULES, Principal, PrincipalKind};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::cli::{
    json_error, loopback_redirect, oauth_error, server_failure, session_of, url_safe,
    valid_challenge, valid_state, valid_verifier,
};
use super::{
    add_cookie, cookie_value, form_map, html, json_response, peer_ip, query_map, redirect, ret,
    urlencode, user_agent,
};
use crate::events::IdentityEvent;
use crate::model::SignInMethod;
use crate::secrets::{b64, b64_32, plus, random, sha256};
use crate::sessions::{
    DEV_HTTP_SESSION_COOKIE, SESSION_COOKIE, StartSession, Tier, effective_expiry,
};
use crate::setup::lock_local_mode;
use crate::tokens::CreatedPat;
use crate::{Identity, IdentityError, SCHEMA};

/// How long a code works.
const CODE_TTL_SECS: i64 = 60;
/// How long a ticket works.
const TICKET_TTL_SECS: i64 = 60;
/// The label of the token a desktop sign-in creates.
const TOKEN_NAME: &str = "Wrapt Desktop";
const BINDING_MIN: usize = 43;
const BINDING_MAX: usize = 128;
/// The deep link the shell registers.
const DEEP_LINK: &str = "wrapt://auth";
/// The deep link of shells that registered it before the Wrapt rename; accepted for one release
/// (ADR-0124, removed in WR3).
const LEGACY_DEEP_LINK: &str = "workplace://auth"; // legacy (ADR-0124): removed in WR3

/// The deep-link callbacks the authorize endpoint accepts, newest first. A new shell reads them
/// from `GET /api/v1/version` before it sends `wrapt://auth` to an instance (ADR-0124).
pub const DESKTOP_DEEP_LINKS: [&str; 2] = [DEEP_LINK, LEGACY_DEEP_LINK];

/// What the consent page's script does: posts the decision as JSON with the CSRF token (so the
/// stack's own CSRF rules apply) and follows the redirect it gets back. Static: no request data.
const CONSENT_SCRIPT: &str = "(function(){\
var c=document.getElementById('consent');\
var buttons=document.querySelectorAll('button');\
function send(decision){\
buttons.forEach(function(b){b.disabled=true});\
var b={state:c.dataset.state,redirect_uri:c.dataset.redirectUri,\
code_challenge:c.dataset.codeChallenge,binding_hash:c.dataset.bindingHash,decision:decision};\
if(c.dataset.stepUp==='1'){b.step_up=true;b.return=c.dataset.return}\
fetch('/auth/desktop/authorize',{method:'POST',credentials:'same-origin',\
headers:{'Content-Type':'application/json','X-CSRF-Token':c.dataset.csrf},\
body:JSON.stringify(b)})\
.then(function(r){if(!r.ok){throw new Error('refused')}return r.json()})\
.then(function(j){window.location.assign(j.redirect)})\
.catch(function(){document.getElementById('err').hidden=false;\
buttons.forEach(function(b){b.disabled=false})})}\
document.getElementById('allow').addEventListener('click',function(){send('allow')});\
document.getElementById('deny').addEventListener('click',function(){send('deny')})})();";

// --- parameters -----------------------------------------------------------------------------

/// What the login is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// A new desktop sign-in: a ticket and a read-only token.
    SignIn,
    /// A step-up of the webview's session: a ticket only.
    StepUp,
}

impl Purpose {
    const fn as_str(self) -> &'static str {
        match self {
            Self::SignIn => "sign_in",
            Self::StepUp => "step_up",
        }
    }

    fn from_stored(name: &str) -> Option<Self> {
        match name {
            "sign_in" => Some(Self::SignIn),
            "step_up" => Some(Self::StepUp),
            _ => None,
        }
    }
}

/// The validated authorization parameters.
struct Params {
    redirect_uri: Url,
    state: String,
    code_challenge: String,
    binding_hash: String,
    purpose: Purpose,
    /// Where the webview goes after the ticket redeems: `/` for a sign-in.
    return_path: String,
}

/// `wrapt://auth` or the legacy `workplace://auth` exactly, or `http://127.0.0.1:<port>/cb` or `http://[::1]:<port>/cb` in
/// the canonical spelling. Nothing else, so a code can never go to a lookalike.
fn desktop_redirect(raw: &str) -> Option<Url> {
    if DESKTOP_DEEP_LINKS.contains(&raw) {
        let url = Url::parse(raw).ok()?;
        return (url.as_str() == raw).then_some(url);
    }
    let url = loopback_redirect(raw)?;
    (url.path() == "/cb").then_some(url)
}

/// 43 to 128 base64url characters: the shell's raw binding (never sent here) or, as a hash, 43.
fn valid_binding(binding: &str) -> bool {
    (BINDING_MIN..=BINDING_MAX).contains(&binding.len()) && url_safe(binding)
}

/// Checks every parameter. `None` for any failure. `step_up` asks for a step-up, which needs a
/// `return` that [`ret::validate_checked`] accepts; a sign-in ignores `ret`.
fn check_params(
    identity: &Identity,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
    binding_hash: &str,
    step_up: bool,
    ret: Option<&str>,
) -> Option<Params> {
    let (purpose, return_path) = if step_up {
        let path = ret::validate_checked(&identity.config().public_origin, ret?)?;
        (Purpose::StepUp, path)
    } else {
        (Purpose::SignIn, "/".to_owned())
    };
    Some(Params {
        redirect_uri: desktop_redirect(redirect_uri)?,
        state: valid_state(state).then(|| state.to_owned())?,
        code_challenge: valid_challenge(code_challenge).then(|| code_challenge.to_owned())?,
        binding_hash: valid_challenge(binding_hash).then(|| binding_hash.to_owned())?,
        purpose,
        return_path,
    })
}

// --- responses ------------------------------------------------------------------------------

/// A page for a request that cannot be served. `message` is static text.
fn error_page(status: StatusCode, message: &str) -> Response {
    html::page(
        status,
        "Cannot authorize the Wrapt desktop app",
        &format!(
            "<p>{}</p><p>Close this tab and start the login again from the desktop app.</p>",
            html::escape(message)
        ),
    )
}

/// An RFC 6749 section 5.2 `invalid_grant`: the same answer whichever check failed.
fn invalid_grant() -> Response {
    oauth_error("invalid_grant")
}

// --- the audit -------------------------------------------------------------------------------

/// A refusal: the coarse reason word and the user the code or ticket named, if any.
struct Denied {
    reason: &'static str,
    user: Option<UserId>,
}

impl Denied {
    const fn new(reason: &'static str, user: Option<UserId>) -> Self {
        Self { reason, user }
    }
}

/// Records a refusal in a transaction of its own (the redemption's transaction has ended, with
/// the code or ticket spent where it should be). Best effort: the answer is a refusal anyway.
async fn record_refusal(identity: &Identity, stage: &str, denied: &Denied) {
    let cx = identity.system_cx();
    let result = async {
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::DesktopLoginRefused {
                    stage: stage.to_owned(),
                    reason: denied.reason.to_owned(),
                    user_id: denied.user,
                },
            )
            .await?;
        tx.commit().await?;
        Ok::<(), IdentityError>(())
    }
    .await;
    if let Err(e) = result {
        tracing::warn!(code = ?e.error_code(), "identity: a desktop login refusal could not be recorded");
    }
}

// --- the consent page ------------------------------------------------------------------------

/// `GET /auth/desktop/authorize`.
pub(super) async fn authorize_page(State(identity): State<Identity>, parts: Parts) -> Response {
    let query = query_map(&parts);
    let get = |name: &str| query.get(name).map_or("", String::as_str);
    let step_up = match query.get("step_up").map(String::as_str) {
        None => Some(false),
        Some("1") => Some(true),
        Some(_) => None,
    };
    let params = if get("response_type") == "code" && get("code_challenge_method") == "S256" {
        step_up.and_then(|step_up| {
            check_params(
                &identity,
                get("redirect_uri"),
                get("state"),
                get("code_challenge"),
                get("binding_hash"),
                step_up,
                query.get("return").map(String::as_str),
            )
        })
    } else {
        None
    };
    // Invalid parameters never reach the redirect URI, and never reach the sign-in page either.
    let Some(params) = params else {
        return error_page(
            StatusCode::BAD_REQUEST,
            "The login request is not valid, so nothing was sent anywhere.",
        );
    };
    let session = match session_of(&identity, &parts).await {
        Ok(session) => session,
        Err(e) => {
            let status = server_failure(
                &e,
                "the desktop authorization could not resolve the session",
            );
            return error_page(status, "Something went wrong. Try again.");
        }
    };
    let return_to = parts
        .uri
        .path_and_query()
        .map_or("/auth/desktop/authorize", |pq| pq.as_str());
    let Some((principal, session)) = session else {
        return redirect(&format!("/auth/login?return={}", urlencode(return_to)));
    };
    // A person the first-run gate still holds cannot mint a credential (ADR-0109 section 4).
    if principal.onboarding_pending {
        return html::page(
            StatusCode::FORBIDDEN,
            "Finish setting up first",
            "<p>Finish setting up your Wrapt account before you sign in on your desktop.</p>\
             <a class=\"button\" href=\"/welcome\">Continue setting up</a>",
        );
    }
    // A sign-in and a step-up alike need a fresh sign-in behind the consent.
    if require_step_up(&principal, identity.system_cx().now()).is_err() {
        return html::page(
            StatusCode::OK,
            "Sign in again",
            &format!(
                "<p>To continue in the Wrapt desktop app, please sign in again. \
                 Your last sign-in is too old for this.</p>\
                 <a class=\"button\" href=\"/auth/login?step_up=1&amp;return={}\">Sign in again</a>",
                html::escape(&urlencode(return_to))
            ),
        );
    }
    let (title, text, step_attrs) = match params.purpose {
        Purpose::SignIn => (
            "Authorize the Wrapt desktop app",
            format!(
                "<p>Allow the Wrapt desktop app on this computer to sign you in?</p>\
                 <p>It will also get a read-only token for these modules, with your rights: {modules}.</p>\
                 <p>The token lasts 90 days. You can revoke it at any time in your settings.</p>",
                modules = html::escape(
                    &MODULES
                        .iter()
                        .filter(|m| !crate::tokens::is_unlisted_module(m))
                        .copied()
                        .collect::<Vec<_>>()
                        .join(", "),
                ),
            ),
            String::new(),
        ),
        Purpose::StepUp => (
            "Confirm it is you",
            "<p>Confirm it is you to continue in the Wrapt desktop app on this computer.</p>"
                .to_owned(),
            format!(
                " data-step-up=\"1\" data-return=\"{}\"",
                html::escape(&params.return_path)
            ),
        ),
    };
    let body = format!(
        "<div id=\"consent\" data-csrf=\"{csrf}\" data-state=\"{state}\" \
         data-redirect-uri=\"{redirect}\" data-code-challenge=\"{challenge}\" \
         data-binding-hash=\"{binding}\"{step_attrs}>\
         {text}\
         <p>The result goes only to <code>{redirect}</code> on this computer.</p>\
         <button type=\"button\" id=\"allow\">Allow</button>\
         <button type=\"button\" class=\"secondary\" id=\"deny\">Deny</button>\
         <p id=\"err\" hidden>Something went wrong. Close this tab and try again.</p></div>",
        csrf = html::escape(&session.csrf_token),
        state = html::escape(&params.state),
        redirect = html::escape(params.redirect_uri.as_str()),
        challenge = html::escape(&params.code_challenge),
        binding = html::escape(&params.binding_hash),
    );
    html::page_with_script(StatusCode::OK, title, &body, CONSENT_SCRIPT)
}

// --- the consent post ------------------------------------------------------------------------

#[derive(Deserialize)]
struct Consent {
    state: String,
    redirect_uri: String,
    code_challenge: String,
    binding_hash: String,
    decision: String,
    #[serde(default)]
    step_up: bool,
    #[serde(default, rename = "return")]
    return_path: Option<String>,
}

/// Whether `parts` carries `application/json`.
fn is_json(parts: &Parts) -> bool {
    parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
}

/// `POST /auth/desktop/authorize` (JSON).
pub(super) async fn authorize(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    let session = match session_of(&identity, &parts).await {
        Ok(session) => session,
        Err(e) => {
            let status = server_failure(&e, "the desktop consent could not resolve the session");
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
    let consent = is_json(&parts)
        .then(|| serde_json::from_slice::<Consent>(&body).ok())
        .flatten();
    let Some(consent) = consent else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let Some(params) = check_params(
        &identity,
        &consent.redirect_uri,
        &consent.state,
        &consent.code_challenge,
        &consent.binding_hash,
        consent.step_up,
        consent.return_path.as_deref(),
    ) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let allow = match consent.decision.as_str() {
        "allow" => true,
        "deny" => false,
        _ => return json_error(StatusCode::BAD_REQUEST, "invalid_request"),
    };
    let now = identity.system_cx().now();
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
            Err(IdentityError::Unauthenticated) => {
                return json_error(StatusCode::UNAUTHORIZED, "unauthenticated");
            }
            Err(e) => {
                let status = server_failure(&e, "the desktop consent could not store the code");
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

/// Stores a new code (its SHA-256 only) and returns the code. The row takes the approving
/// session's sign-in method and time, so the desktop session is never fresher than the browser
/// sign-in behind it.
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
    let stored = sqlx::query(
        "INSERT INTO identity.desktop_login
             (code_hash, user_id, session_id, code_challenge, binding_hash, redirect_uri, purpose,
              return_path, sign_in_method, provider_id, auth_time, created_at, expires_at)
         SELECT $1, s.user_id, s.id, $4, $5, $6, $7, $8, s.sign_in_method, s.provider_id, s.auth_time, $9, $10
         FROM identity.session s
         WHERE s.id = $3 AND s.user_id = $2 AND s.revoked_at IS NULL",
    )
    .bind(hash.as_slice())
    .bind(principal.user_id.as_uuid())
    .bind(session_id)
    .bind(&params.code_challenge)
    .bind(&params.binding_hash)
    .bind(params.redirect_uri.as_str())
    .bind(params.purpose.as_str())
    .bind(&params.return_path)
    .bind(now)
    .bind(plus(now, CODE_TTL_SECS))
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if stored == 0 {
        return Err(IdentityError::Unauthenticated);
    }
    identity
        .sink()
        .record(
            &mut tx,
            IdentityEvent::DesktopLoginApproved {
                user_id: principal.user_id,
                session_id,
                purpose: params.purpose.as_str().to_owned(),
            },
        )
        .await?;
    tx.commit().await?;
    Ok(code)
}

// --- the token endpoint ----------------------------------------------------------------------

/// What a redeemed code yields.
struct Redeemed {
    ticket: String,
    pat: Option<CreatedPat>,
}

/// `POST /auth/desktop/token` (`application/x-www-form-urlencoded`: `grant_type`, `code`,
/// `code_verifier`, `redirect_uri`). A public client sends no credential, so any `Authorization`
/// header or session cookie is refused: the response (which holds the new token) then never
/// belongs to an authenticated request.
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
    let local = identity.proven_local(&parts);
    match exchange(&identity, code, verifier, redirect_uri, local).await {
        Ok(Ok(redeemed)) => {
            let mut answer = json!({
                "ticket": redeemed.ticket,
                "expires_in": TICKET_TTL_SECS,
                "token_type": "bearer",
            });
            if let Some(created) = redeemed.pat {
                let now = identity.system_cx().now().as_jiff().as_second();
                answer["access_token"] = json!(created.token);
                answer["token_expires_in"] = json!(created.expires_at.as_jiff().as_second() - now);
                answer["scope"] = json!(
                    created
                        .scopes
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(" ")
                );
            }
            let mut response = json_response(StatusCode::OK, &answer);
            response
                .headers_mut()
                .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
            response
        }
        Ok(Err(denied)) => {
            record_refusal(&identity, "token", &denied).await;
            invalid_grant()
        }
        Err(IdentityError::OnboardingRequired) => {
            json_error(StatusCode::FORBIDDEN, "onboarding_required")
        }
        Err(e) => {
            let status = server_failure(&e, "the desktop token exchange failed");
            json_error(status, "server_error")
        }
    }
}

/// Redeems a code. `Ok(Err(_))` is `invalid_grant`, whichever check failed.
///
/// One transaction locks the code, requires it unused and unexpired, and marks it used before it
/// checks anything else, so a code that reached its row is spent whatever follows (a wrong
/// verifier burns it). The ticket, the token of a sign-in and the audit event are written in the
/// same transaction. A database or sink failure rolls the whole transaction back and the code
/// stays usable.
async fn exchange(
    identity: &Identity,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
    local: bool,
) -> Result<Result<Redeemed, Denied>, IdentityError> {
    if b64_32(code).is_none() {
        return Ok(Err(Denied::new("unknown", None)));
    }
    let hash = sha256(code.as_bytes());
    let cx = identity.system_cx();
    let now = cx.now();

    // Who the code is for, to find their session tier, before the row is locked: resolving a
    // principal needs its own connection, which must not be held while this one is locked.
    let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
    let owner = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT user_id, sign_in_method FROM identity.desktop_login WHERE code_hash = $1",
    )
    .bind(hash.as_slice())
    .fetch_optional(&mut *tx)
    .await;
    tx.rollback().await?;
    let Some((owner, approved_by)) = owner? else {
        return Ok(Err(Denied::new("unknown", None)));
    };
    // A code approved by a `local` session is redeemed only locally, under local mode (D7).
    let needs_local = approved_by == SignInMethod::Local.as_str();
    let user = UserId::from_uuid(owner);
    let principal = identity.principal_for(user, PrincipalKind::Session).await?;
    if principal.as_ref().is_some_and(|p| p.onboarding_pending) {
        return Err(IdentityError::OnboardingRequired);
    }

    let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
    // The instance row first (lock order), and local mode read under it.
    let local_ok = if needs_local {
        local && lock_local_mode(&mut tx).await? == Some(user)
    } else {
        true
    };
    let Some(row) =
        sqlx::query_as::<_, (Uuid, String, String, String, Timestamp, Option<Timestamp>)>(
            "SELECT session_id, code_challenge, redirect_uri, purpose, expires_at, used_at
         FROM identity.desktop_login WHERE code_hash = $1 FOR UPDATE",
        )
        .bind(hash.as_slice())
        .fetch_optional(&mut *tx)
        .await?
    else {
        tx.rollback().await?;
        return Ok(Err(Denied::new("unknown", None)));
    };
    let (session_id, challenge, stored_redirect, purpose, expires_at, used_at) = row;
    if used_at.is_some() {
        tx.rollback().await?;
        return Ok(Err(Denied::new("used", Some(user))));
    }
    if now >= expires_at {
        tx.rollback().await?;
        return Ok(Err(Denied::new("expired", Some(user))));
    }
    sqlx::query("UPDATE identity.desktop_login SET used_at = $2 WHERE code_hash = $1")
        .bind(hash.as_slice())
        .bind(now)
        .execute(&mut *tx)
        .await?;

    let challenge_ok = valid_verifier(verifier)
        && bool::from(
            b64(&sha256(verifier.as_bytes()))
                .as_bytes()
                .ct_eq(challenge.as_bytes()),
        );
    let redirect_ok = bool::from(redirect_uri.as_bytes().ct_eq(stored_redirect.as_bytes()));
    let session_live = match &principal {
        Some(principal) => {
            approving_session_live(&mut tx, session_id, user, principal, now).await?
        }
        None => false,
    };
    let reason = if !challenge_ok {
        Some("verifier")
    } else if !redirect_ok {
        Some("redirect_uri")
    } else if principal.is_none() {
        Some("user")
    } else if !session_live {
        Some("session")
    } else if !local_ok {
        Some("local")
    } else {
        None
    };
    if let Some(reason) = reason {
        // The code stays spent.
        tx.commit().await?;
        return Ok(Err(Denied::new(reason, Some(user))));
    }
    let Some(purpose) = Purpose::from_stored(&purpose) else {
        return Err(IdentityError::Internal("unknown desktop login purpose"));
    };

    let ticket = b64(&random::<32>()?);
    sqlx::query(
        "UPDATE identity.desktop_login SET ticket_hash = $2, ticket_expires_at = $3
         WHERE code_hash = $1",
    )
    .bind(hash.as_slice())
    .bind(sha256(ticket.as_bytes()).as_slice())
    .bind(plus(now, TICKET_TTL_SECS))
    .execute(&mut *tx)
    .await?;
    let pat = if purpose == Purpose::SignIn {
        match identity
            .tokens()
            .create_for_desktop_login(&mut tx, user, TOKEN_NAME, session_id, now)
            .await
        {
            Ok(created) => Some(created),
            // The user stopped being active between the checks: nothing was written but the mark.
            Err(IdentityError::Unauthenticated) => {
                tx.commit().await?;
                return Ok(Err(Denied::new("user", Some(user))));
            }
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    identity
        .sink()
        .record(
            &mut tx,
            IdentityEvent::DesktopLoginRedeemed {
                user_id: user,
                purpose: purpose.as_str().to_owned(),
                token_id: pat.as_ref().map(|p| p.id),
            },
        )
        .await?;
    tx.commit().await?;
    Ok(Ok(Redeemed { ticket, pat }))
}

/// Whether the session that approved is still live under the user's tier.
async fn approving_session_live(
    tx: &mut Tx,
    session_id: Uuid,
    user: UserId,
    principal: &Principal,
    now: Timestamp,
) -> Result<bool, IdentityError> {
    let session = sqlx::query_as::<_, (Uuid, Timestamp, Timestamp, Timestamp, Timestamp)>(
        "SELECT user_id, created_at, last_seen_at, idle_expires_at, expires_at
         FROM identity.session WHERE id = $1 AND revoked_at IS NULL",
    )
    .bind(session_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(session.is_some_and(
        |(owner, created_at, last_seen_at, idle_expires_at, expires_at)| {
            let (absolute, idle) = effective_expiry(
                Tier::of(principal),
                created_at,
                last_seen_at,
                expires_at,
                idle_expires_at,
            );
            owner == user.as_uuid() && now < absolute && now < idle
        },
    ))
}

// --- the session endpoint --------------------------------------------------------------------

#[derive(Deserialize)]
struct Redeem {
    ticket: String,
    binding: String,
}

/// What a redeemed ticket yields.
struct Started {
    session: crate::NewSession,
    redirect: String,
}

/// `POST /auth/desktop/session` (JSON `{ticket, binding}`). Only a page of the instance can make
/// this request: the `Origin` must be the app origin exactly (no fetch-metadata fallback), so a
/// link, a deep link or a form on another site cannot, and a GET is `405` (the route takes only
/// `POST`).
pub(super) async fn session(
    State(identity): State<Identity>,
    parts: Parts,
    body: Bytes,
) -> Response {
    let origin_ok = parts
        .headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        == Some(identity.origin_string().as_str());
    if !origin_ok {
        record_refusal(&identity, "session", &Denied::new("origin", None)).await;
        return json_error(StatusCode::FORBIDDEN, "forbidden");
    }
    let redeem = is_json(&parts)
        .then(|| serde_json::from_slice::<Redeem>(&body).ok())
        .flatten();
    let Some(redeem) = redeem else {
        return oauth_error("invalid_request");
    };
    match start(&identity, &parts, &redeem.ticket, &redeem.binding).await {
        Ok(Ok(started)) => {
            let response = json_response(StatusCode::OK, &json!({ "redirect": started.redirect }));
            add_cookie(
                add_cookie(response, &started.session.set_cookie),
                &started.session.clear_legacy_cookies,
            )
        }
        Ok(Err(denied)) => {
            record_refusal(&identity, "session", &denied).await;
            invalid_grant()
        }
        Err(e) => {
            let status = server_failure(&e, "the desktop session could not be started");
            json_error(status, "server_error")
        }
    }
}

/// Redeems a ticket. `Ok(Err(_))` is `invalid_grant`, whichever check failed.
///
/// One transaction locks the row and marks the ticket used before it checks anything else, so a
/// ticket that reached its row is spent whatever follows (a wrong binding burns it). On success
/// the session, the rotation of the presented session and the audit events commit with the mark;
/// a database or sink failure rolls all of it back and the ticket stays usable.
async fn start(
    identity: &Identity,
    parts: &Parts,
    ticket: &str,
    binding: &str,
) -> Result<Result<Started, Denied>, IdentityError> {
    if b64_32(ticket).is_none() {
        return Ok(Err(Denied::new("unknown", None)));
    }
    let hash = sha256(ticket.as_bytes());
    let cx = identity.system_cx();
    let now = cx.now();

    // The owner and the tier, before the row is locked (see `exchange`).
    let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
    let owner = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT user_id, sign_in_method FROM identity.desktop_login WHERE ticket_hash = $1",
    )
    .bind(hash.as_slice())
    .fetch_optional(&mut *tx)
    .await;
    tx.rollback().await?;
    let Some((owner, approved_by)) = owner? else {
        return Ok(Err(Denied::new("unknown", None)));
    };
    let user = UserId::from_uuid(owner);
    let principal = identity.principal_for(user, PrincipalKind::Session).await?;

    let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
    // A ticket of a `local` approval is redeemed only locally, under local mode, read under the
    // instance lock (the first lock) (D7).
    let local_ok = if approved_by == SignInMethod::Local.as_str() {
        identity.proven_local(parts) && lock_local_mode(&mut tx).await? == Some(user)
    } else {
        true
    };
    let Some(row) = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            String,
            String,
            Option<Uuid>,
            Option<Timestamp>,
            Option<Timestamp>,
            Option<Timestamp>,
        ),
    >(
        "SELECT session_id, binding_hash, purpose, return_path, sign_in_method, provider_id, auth_time,
                ticket_expires_at, ticket_used_at
         FROM identity.desktop_login WHERE ticket_hash = $1 FOR UPDATE",
    )
    .bind(hash.as_slice())
    .fetch_optional(&mut *tx)
    .await?
    else {
        tx.rollback().await?;
        return Ok(Err(Denied::new("unknown", None)));
    };
    let (
        session_id,
        binding_hash,
        purpose,
        return_path,
        method,
        provider_id,
        auth_time,
        expires_at,
        used_at,
    ) = row;
    if used_at.is_some() {
        tx.rollback().await?;
        return Ok(Err(Denied::new("used", Some(user))));
    }
    if expires_at.is_none_or(|e| now >= e) {
        tx.rollback().await?;
        return Ok(Err(Denied::new("expired", Some(user))));
    }
    sqlx::query("UPDATE identity.desktop_login SET ticket_used_at = $2 WHERE ticket_hash = $1")
        .bind(hash.as_slice())
        .bind(now)
        .execute(&mut *tx)
        .await?;

    let (Some(purpose), Some(method)) = (
        Purpose::from_stored(&purpose),
        SignInMethod::from_stored(&method),
    ) else {
        return Err(IdentityError::Internal("unknown desktop login row"));
    };
    let binding_ok = valid_binding(binding)
        && bool::from(
            b64(&sha256(binding.as_bytes()))
                .as_bytes()
                .ct_eq(binding_hash.as_bytes()),
        );
    let mut denied = if !binding_ok {
        Some("binding")
    } else if principal.is_none() {
        Some("user")
    } else if !local_ok {
        Some("local")
    } else {
        None
    };
    if let (None, Some(principal)) = (denied, &principal) {
        if !approving_session_live(&mut tx, session_id, user, principal, now).await? {
            denied = Some("session");
        } else if purpose == Purpose::StepUp {
            denied =
                step_up_refusal(&mut tx, identity, parts, user, principal, auth_time, now).await?;
        }
    }
    if let Some(reason) = denied {
        // The ticket stays spent.
        tx.commit().await?;
        return Ok(Err(Denied::new(reason, Some(user))));
    }
    let Some(principal) = principal else {
        return Err(IdentityError::Unauthenticated);
    };

    let mut start = StartSession::new(user, method);
    start.auth_time = auth_time;
    start.provider_id = provider_id;
    start.presented = Some(&parts.headers);
    start.ip = peer_ip(parts);
    start.user_agent = user_agent(parts);
    let (session, rotated) = match identity
        .start_session_in(&mut tx, start, Tier::of(&principal))
        .await
    {
        Ok(started) => started,
        // The user stopped being active between the checks: nothing was written but the mark.
        Err(IdentityError::Unauthenticated) => {
            tx.commit().await?;
            return Ok(Err(Denied::new("user", Some(user))));
        }
        Err(e) => return Err(e),
    };
    identity
        .sink()
        .record(
            &mut tx,
            IdentityEvent::DesktopLoginSessionStarted {
                user_id: user,
                session_id: session.info.id,
                purpose: purpose.as_str().to_owned(),
            },
        )
        .await?;
    tx.commit().await?;
    if let Some(rotated) = rotated {
        identity.evict_user(rotated);
    }
    let redirect = match purpose {
        Purpose::SignIn => "/".to_owned(),
        Purpose::StepUp => return_path,
    };
    Ok(Ok(Started { session, redirect }))
}

/// The extra checks of a step-up ticket: the session the webview presents, if live, must be the
/// same user's, and the approving sign-in must still be inside the step-up window. The reason
/// word of the first failure, or `None`.
async fn step_up_refusal(
    tx: &mut Tx,
    identity: &Identity,
    parts: &Parts,
    user: UserId,
    principal: &Principal,
    auth_time: Option<Timestamp>,
    now: Timestamp,
) -> Result<Option<&'static str>, IdentityError> {
    if let Some(hash) = identity.presented_session_hash(&parts.headers) {
        let presented = sqlx::query_scalar::<_, Uuid>(
            "SELECT user_id FROM identity.session WHERE id_hash = $1 AND revoked_at IS NULL",
        )
        .bind(hash.as_slice())
        .fetch_optional(&mut **tx)
        .await?;
        if presented.is_some_and(|owner| owner != user.as_uuid()) {
            return Ok(Some("step_up"));
        }
    }
    let fresh = auth_time
        .is_some_and(|at| require_step_up(&principal.clone().with_auth_time(at), now).is_ok());
    Ok((!fresh).then_some("step_up"))
}
