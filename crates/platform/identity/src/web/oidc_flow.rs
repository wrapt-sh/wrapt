//! The OIDC sign-in flow (plan D11, D8): `GET /auth/google` and `GET /auth/callback` for Google
//! (byte-for-byte as before: the Google console's redirect URI does not change) and, from OS6b,
//! `GET /auth/oidc/{slug}` and `GET /auth/oidc/{slug}/callback` for every other provider of the
//! registry. One flow serves both; what differs is the [`AuthProvider`] it runs for.

use axum::extract::{Path, State};
use axum::response::Response;
use http::StatusCode;
use http::request::Parts;
use sqlx::query;
use subtle::ConstantTimeEq as _;
use uuid::Uuid;
use wrapt_core::auth::Credentials;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::oidc::{self, AuthRequest, OidcError};
use super::{
    Listener, add_cookie, cookie_value, error_page, failure, html, not_configured, peer_ip,
    query_map, redirect, secs, user_agent,
};
use crate::model::{IdentityOrigin, SignInMethod, VerifiedIdentity};
use crate::providers::{AuthProvider, Preset, ProviderKind};
use crate::secrets::{b64, plus, random, sha256};
use crate::sessions::StartSession;
use crate::{Authentication, Identity, IdentityError, Refusal, SCHEMA};

/// How long a started sign-in may take.
const LOGIN_SECS: i64 = 600;
/// How far an `auth_time` may lie in the future (clock skew).
const SKEW_SECS: i64 = 60;
/// How recent a step-up sign-in must be (ADR-0009).
const STEP_UP_SECS: i64 = 15 * 60;

const RETRY: &str = "Something went wrong. Try again.";

/// Which flow a request belongs to: it decides the wording of the pages and what is recorded.
#[derive(Clone, Copy)]
pub(super) enum Flow {
    Google,
    Generic,
}

fn not_found() -> Response {
    html::page(
        StatusCode::NOT_FOUND,
        "Not found",
        "<p>There is nothing here.</p>",
    )
}

impl Identity {
    /// The provider behind `/auth/google`: the effective provider with the Google preset.
    pub(super) async fn google_provider(&self) -> Result<Option<AuthProvider>, IdentityError> {
        Ok(self
            .effective_providers()
            .await?
            .into_iter()
            .find(|p| p.preset == Some(Preset::Google)))
    }
}

/// The page for a Google route whose provider is not usable: not configured when nothing is
/// configured (names the variables), nothing here when an admin turned it off.
fn google_unusable(identity: &Identity, provider: Option<&AuthProvider>) -> Response {
    let configured = provider.is_some_and(|p| {
        p.credential_source == crate::providers::CredentialSource::Database
            || identity.config().google.enabled()
    });
    if configured {
        not_found()
    } else {
        not_configured()
    }
}

/// The provider the request's session signed in with, when it is one of `enabled` (OS6b): an
/// `oidc` session names its provider, a `google` session means the Google preset. The step-up goes
/// back to it. A password, development or unknown session has none.
pub(super) async fn session_provider<'p>(
    identity: &Identity,
    parts: &Parts,
    enabled: &[&'p AuthProvider],
) -> Option<&'p AuthProvider> {
    let Ok(Authentication::Session { session, principal }) = identity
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
    else {
        return None;
    };
    let cx = identity.system_cx();
    let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await.ok()?;
    let row: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT sign_in_method, provider_id FROM identity.session
         WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL",
    )
    .bind(session.id)
    .bind(principal.user_id.as_uuid())
    .fetch_optional(&mut *tx)
    .await
    .ok()?;
    tx.rollback().await.ok()?;
    let (method, provider) = row?;
    match (method.as_str(), provider) {
        ("oidc", Some(id)) => enabled.iter().find(|p| p.id == Some(id)).copied(),
        ("google", _) => enabled
            .iter()
            .find(|p| p.preset == Some(Preset::Google))
            .copied(),
        _ => None,
    }
}

/// The enabled Google provider, or the page to answer with.
pub(super) async fn usable_google(identity: &Identity) -> Result<AuthProvider, Box<Response>> {
    let provider = identity
        .google_provider()
        .await
        .map_err(|_| Box::new(error_page(StatusCode::INTERNAL_SERVER_ERROR, RETRY)))?;
    match provider {
        Some(p) if p.enabled => Ok(p),
        other => Err(Box::new(google_unusable(identity, other.as_ref()))),
    }
}

/// The enabled generic OIDC provider `slug`, or a `404`. Google and the password row are never
/// served here.
pub(super) async fn usable_generic(
    identity: &Identity,
    slug: &str,
) -> Result<AuthProvider, Box<Response>> {
    let providers = identity
        .effective_providers()
        .await
        .map_err(|_| Box::new(error_page(StatusCode::INTERNAL_SERVER_ERROR, RETRY)))?;
    providers
        .into_iter()
        .find(|p| {
            p.slug == slug
                && p.enabled
                && p.kind == ProviderKind::Oidc
                && p.preset != Some(Preset::Google)
                && p.id.is_some()
        })
        .ok_or_else(|| Box::new(not_found()))
}

pub(super) async fn google_start(State(identity): State<Identity>, parts: Parts) -> Response {
    match usable_google(&identity).await {
        Ok(provider) => start(&identity, &parts, &provider, Flow::Google).await,
        Err(page) => *page,
    }
}

pub(super) async fn oidc_start(
    State(identity): State<Identity>,
    Path(slug): Path<String>,
    parts: Parts,
) -> Response {
    match usable_generic(&identity, &slug).await {
        Ok(provider) => start(&identity, &parts, &provider, Flow::Generic).await,
        Err(page) => *page,
    }
}

async fn start(
    identity: &Identity,
    parts: &Parts,
    provider: &AuthProvider,
    flow: Flow,
) -> Response {
    let query = query_map(parts);
    let ret = identity.return_path(query.get("return").map(String::as_str));
    let step_up = super::wants_step_up(&query);
    let Ok(client) = identity
        .web()
        .provider
        .client(identity, provider, false)
        .await
    else {
        return unavailable(flow);
    };
    let begun = begin(
        identity,
        &ret,
        step_up,
        None,
        false,
        started_by(provider, flow),
    )
    .await;
    let Ok((state, nonce, binding, verifier)) = begun else {
        return error_page(StatusCode::INTERNAL_SERVER_ERROR, RETRY);
    };
    let url = oidc::authorize_url(
        &client,
        &AuthRequest {
            state: &state,
            nonce: &nonce,
            verifier: &verifier,
            // The hosted-domain hint is Google's, and only a non-empty list names a domain.
            hd: match flow {
                Flow::Google => identity
                    .config()
                    .workspace_domains
                    .first()
                    .map(String::as_str),
                Flow::Generic => None,
            },
            scopes: &provider.scopes,
            step_up,
            prompt_select: false,
        },
    );
    add_cookie(redirect(url.as_str()), &identity.oidc_cookie(&binding, 600))
}

/// The provider id a login records: Google's logins record none (the route identifies them).
fn started_by(provider: &AuthProvider, flow: Flow) -> Option<Uuid> {
    match flow {
        Flow::Google => None,
        Flow::Generic => provider.id,
    }
}

fn unavailable(flow: Flow) -> Response {
    error_page(
        StatusCode::SERVICE_UNAVAILABLE,
        match flow {
            Flow::Google => "Google sign-in is temporarily unavailable. Try again in a moment.",
            Flow::Generic => {
                "Sign-in with this provider is temporarily unavailable. Try again in a moment."
            }
        },
    )
}

/// Stores a pending sign-in and returns its `(state, nonce, binding, verifier)`.
pub(super) async fn begin(
    identity: &Identity,
    ret: &str,
    step_up: bool,
    invite_hash: Option<&[u8]>,
    prompt_select: bool,
    provider_id: Option<Uuid>,
) -> Result<(String, String, String, String), IdentityError> {
    let state = b64(&random::<32>()?);
    let nonce = b64(&random::<32>()?);
    let binding = b64(&random::<32>()?);
    let verifier = b64(&random::<32>()?);
    let cx = identity.system_cx();
    let now = cx.now();
    let (state_hash, binding_hash) = (sha256(state.as_bytes()), sha256(binding.as_bytes()));
    let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
    query!(
        "DELETE FROM identity.oidc_login WHERE expires_at <= $1",
        now
    )
    .execute(&mut *tx)
    .await?;
    super::link::sweep(&mut tx, now).await?;
    query!(
        r#"INSERT INTO identity.oidc_login
               (state_hash, binding_hash, nonce, pkce_verifier, return_to, step_up, created_at, expires_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        state_hash.as_slice(),
        binding_hash.as_slice(),
        nonce,
        verifier,
        ret,
        step_up,
        now,
        plus(now, LOGIN_SECS)
    )
    .execute(&mut *tx)
    .await?;
    if invite_hash.is_some() || prompt_select || provider_id.is_some() {
        // The invite travels server-side, in the login state, never in the redirect URL. So does
        // the provider that started the login: a callback of another provider is refused.
        sqlx::query(
            "UPDATE identity.oidc_login SET invite_hash = $2, prompt_select = $3, provider_id = $4
             WHERE state_hash = $1",
        )
        .bind(state_hash.as_slice())
        .bind(invite_hash)
        .bind(prompt_select)
        .bind(provider_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok((state, nonce, binding, verifier))
}

/// A pending sign-in taken from the table.
pub(super) struct Pending {
    pub(super) binding_hash: Vec<u8>,
    pub(super) nonce: String,
    pub(super) verifier: String,
    pub(super) return_to: String,
    pub(super) step_up: bool,
    pub(super) expires_at: Timestamp,
    pub(super) invite_hash: Option<Vec<u8>>,
    pub(super) provider_id: Option<Uuid>,
    /// Null for a sign-in; `provider_check` for an admin's check of a provider (OV4g).
    pub(super) purpose: Option<String>,
    /// The admin who started a provider check.
    pub(super) started_by: Option<Uuid>,
    /// Set for a link intent (OS6g-2): the callback links instead of signing in.
    pub(super) link: Option<super::link::LinkTarget>,
}

async fn consume(identity: &Identity, state: &str) -> Result<Option<Pending>, IdentityError> {
    let cx = identity.system_cx();
    let state_hash = sha256(state.as_bytes());
    let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
    let row: Option<PendingRow> = sqlx::query_as(
        r#"DELETE FROM identity.oidc_login WHERE state_hash = $1
           RETURNING binding_hash, nonce, pkce_verifier, return_to, step_up, expires_at,
                     invite_hash, provider_id, purpose, started_by"#,
    )
    .bind(state_hash.as_slice())
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    match row {
        Some(r) => Ok(Some(Pending {
            binding_hash: r.binding_hash,
            nonce: r.nonce,
            verifier: r.pkce_verifier,
            return_to: r.return_to,
            step_up: r.step_up,
            expires_at: r.expires_at,
            invite_hash: r.invite_hash,
            provider_id: r.provider_id,
            purpose: r.purpose,
            started_by: r.started_by,
            link: None,
        })),
        // Not a sign-in: perhaps the intent to link a provider to a signed-in person (OS6g-2).
        None => super::link::consume(identity, state_hash.as_slice()).await,
    }
}

#[derive(sqlx::FromRow)]
struct PendingRow {
    binding_hash: Vec<u8>,
    nonce: String,
    pkce_verifier: String,
    return_to: String,
    step_up: bool,
    expires_at: Timestamp,
    invite_hash: Option<Vec<u8>>,
    provider_id: Option<Uuid>,
    purpose: Option<String>,
    started_by: Option<Uuid>,
}

pub(super) async fn google_callback(State(identity): State<Identity>, parts: Parts) -> Response {
    match usable_google(&identity).await {
        Ok(provider) => callback(&identity, &parts, &provider, Flow::Google).await,
        Err(page) => *page,
    }
}

pub(super) async fn oidc_callback(
    State(identity): State<Identity>,
    Path(slug): Path<String>,
    parts: Parts,
) -> Response {
    match usable_generic(&identity, &slug).await {
        Ok(provider) => callback(&identity, &parts, &provider, Flow::Generic).await,
        Err(page) => *page,
    }
}

async fn callback(
    identity: &Identity,
    parts: &Parts,
    provider: &AuthProvider,
    flow: Flow,
) -> Response {
    let response = match run_callback(identity, parts, provider, flow).await {
        Ok(response) => response,
        Err(response) => *response,
    };
    // The binding cookie is single use: every answer clears it.
    add_cookie(response, &identity.oidc_cookie("", 0))
}

fn bad_request() -> Response {
    error_page(
        StatusCode::BAD_REQUEST,
        "The sign-in request is invalid or has expired. Start again.",
    )
}

fn refused(flow: Flow) -> Response {
    error_page(
        StatusCode::FORBIDDEN,
        match flow {
            Flow::Google => "Google's answer could not be accepted. Start again.",
            Flow::Generic => "The provider's answer could not be accepted. Start again.",
        },
    )
}

fn bad() -> Box<Response> {
    Box::new(bad_request())
}

fn deny(flow: Flow) -> Box<Response> {
    Box::new(refused(flow))
}

fn down(flow: Flow) -> Box<Response> {
    Box::new(unavailable(flow))
}

async fn run_callback(
    identity: &Identity,
    parts: &Parts,
    provider: &AuthProvider,
    flow: Flow,
) -> Result<Response, Box<Response>> {
    let query = query_map(parts);
    let state = query.get("state").ok_or_else(bad_request)?;
    let pending = consume(identity, state)
        .await
        .map_err(|_| Box::new(error_page(StatusCode::INTERNAL_SERVER_ERROR, RETRY)))?
        .ok_or_else(bad_request)?;
    if pending.purpose.as_deref() == Some(crate::provider_check::CHECK_PURPOSE) {
        // An admin's check of this provider after a move: it proves the provider accepts this
        // instance's callback and credentials, and signs nobody in.
        return finish_check(identity, provider, &pending, &query).await;
    }
    // A state belongs to the provider that started it: another provider's callback (or Google's
    // against a generic one, and the other way round) refuses it. The state is spent either way.
    if pending.provider_id != started_by(provider, flow) {
        return Err(bad());
    }
    let now = identity.system_cx().now();
    let binding =
        cookie_value(&parts.headers, identity.oidc_cookie_name()).ok_or_else(bad_request)?;
    let bound = bool::from(
        sha256(binding.as_bytes())
            .as_slice()
            .ct_eq(&pending.binding_hash),
    );
    if !bound || pending.expires_at <= now {
        return Err(bad());
    }
    if query.contains_key("error") {
        return Err(bad());
    }
    let code = query
        .get("code")
        .filter(|c| !c.is_empty())
        .ok_or_else(bad_request)?;

    let clients = &identity.web().provider;
    let client = clients
        .client(identity, provider, false)
        .await
        .map_err(|_| down(flow))?;
    let id_token = clients
        .exchange(&client, code, &pending.verifier)
        .await
        .map_err(|e| match e {
            OidcError::Unavailable => down(flow),
            OidcError::BadCode => bad(),
            _ => deny(flow),
        })?;
    let claims = match oidc::verify(&client, &id_token, &pending.nonce) {
        Err(OidcError::UnknownKey) => {
            // The issuer may have rotated its keys: refetch once and retry.
            let client = clients
                .client(identity, provider, true)
                .await
                .map_err(|_| down(flow))?;
            oidc::verify(&client, &id_token, &pending.nonce)
        }
        other => other,
    }
    .map_err(|_| deny(flow))?;

    // D8: `auth_time` comes only from the verified claim.
    let now_secs = secs(now);
    let auth_time = claims.auth_time().map(|t| t.timestamp());
    if auth_time.is_some_and(|t| t > now_secs + SKEW_SECS) {
        tracing::warn!("identity: the ID token's auth_time lies in the future");
        return Err(deny(flow));
    }
    let auth_time_ts = auth_time
        .map(|t| jiff::Timestamp::from_second(t).map(Timestamp::from_jiff))
        .transpose()
        .map_err(|_| deny(flow))?;

    let email = claims.email().map(|e| e.as_str().to_owned());
    let verified = VerifiedIdentity {
        sub: claims.subject().as_str().to_owned(),
        email: email.ok_or_else(|| refused(flow))?,
        email_verified: claims.email_verified().unwrap_or(false),
        hd: claims.additional_claims().hd.clone(),
        name: claims
            .name()
            .and_then(|n| n.get(None))
            .map(|n| n.as_str().to_owned()),
        picture: claims
            .picture()
            .and_then(|p| p.get(None))
            .map(|p| p.as_str().to_owned()),
    };
    let origin = match (flow, provider.id) {
        (Flow::Generic, Some(provider_id)) => IdentityOrigin::Oidc {
            provider_id,
            trusted: provider.trusted_for_email,
        },
        _ => IdentityOrigin::Google {
            trusted: provider.trusted_for_email,
        },
    };
    if let Some(target) = pending.link {
        // A link proves the provider's subject for a signed-in person: no provisioning, no session.
        // It must pass the eligibility rules of an ordinary sign-in (OS6g-2), so a person never
        // holds an identity that could not sign in.
        return super::link::finish(identity, parts, provider, flow, target, &verified, &origin)
            .await;
    }

    let user = match identity
        .provision_identity(&origin, &verified, pending.invite_hash.as_deref())
        .await
    {
        Ok(user) => user,
        Err(IdentityError::SignInRefused(refusal)) if refusal.is_invite_family() => {
            return Err(Box::new(
                refused_invite(
                    identity,
                    &refusal,
                    &verified.email,
                    pending.invite_hash.as_deref(),
                )
                .await,
            ));
        }
        Err(e) => return Err(Box::new(failure(&e))),
    };
    // A member or admin who has not finished the checklist lands on the welcome page.
    let gated = identity
        .principal_for(user.id, PrincipalKind::Session)
        .await
        .map_err(|e| Box::new(failure(&e)))?
        .is_some_and(|p| p.onboarding_pending);
    let (method, session_provider) = match flow {
        Flow::Google => (SignInMethod::Google, None),
        Flow::Generic => (SignInMethod::Oidc, provider.id),
    };
    let session = identity
        .start_session(StartSession {
            user_id: user.id,
            method,
            auth_time: auth_time_ts,
            presented: Some(&parts.headers),
            ip: peer_ip(parts),
            user_agent: user_agent(parts),
            provider_id: session_provider,
        })
        .await
        .map_err(|e| Box::new(failure(&e)))?;

    // The stored value is checked again: nothing but a local path ever reaches `Location`.
    let ret = if gated {
        "/welcome".to_owned()
    } else {
        identity.return_path(Some(&pending.return_to))
    };
    let fresh = auth_time.is_some_and(|t| t <= now_secs && now_secs - t < STEP_UP_SECS);
    let response = if pending.step_up && !fresh {
        let who = match flow {
            Flow::Google => "Google",
            Flow::Generic => "The provider",
        };
        html::page(
            StatusCode::OK,
            "Signed in",
            &format!(
                "<p>{who} did not report a fresh sign-in, so sensitive actions stay locked.</p>\
                 <a class=\"button\" href=\"{}\">Continue</a>",
                html::escape(&ret)
            ),
        )
    } else {
        redirect(&ret)
    };
    Ok(add_cookie(
        add_cookie(response, &session.set_cookie),
        &session.clear_legacy_cookies,
    ))
}

/// The redirect to the SPA's `/login/refused` page for an invite-family refusal. The four
/// invite-bound reasons also leave the retry cookie ("try another Google account"); a
/// `not_invited` person whose verified address has a pending invite is told so.
async fn refused_invite(
    identity: &Identity,
    refusal: &Refusal,
    email: &str,
    invite_hash: Option<&[u8]>,
) -> Response {
    let mut location = format!("/login/refused?reason={}", refusal.code());
    if matches!(refusal, Refusal::NotInvited)
        && identity
            .has_pending_invite_for(email)
            .await
            .unwrap_or(false)
    {
        location.push_str("&pending_invite=1");
    }
    let response = redirect(&location);
    let bound = matches!(
        refusal,
        Refusal::WrongAccount { .. }
            | Refusal::InviteUsed
            | Refusal::InviteExpired
            | Refusal::InviteRevoked
    );
    let invite_id = match invite_hash {
        Some(hash) if bound => identity.invite_id_by_hash(hash).await.ok().flatten(),
        _ => None,
    };
    match invite_id {
        Some(id) => match identity.retry_cookie(id) {
            Some(cookie) => add_cookie(response, &cookie),
            None => response,
        },
        None => response,
    }
}

/// The callback of a provider check (OV4g): the state is spent, the code is exchanged with this
/// instance's own credentials and callback, the outcome is recorded and the browser goes back to
/// the move page. No ID token is read and no session starts.
async fn finish_check(
    identity: &Identity,
    provider: &AuthProvider,
    pending: &Pending,
    query: &std::collections::HashMap<String, String>,
) -> Result<Response, Box<Response>> {
    use crate::move_provider_test::MoveTestFailure;
    use crate::provider_check::{AFTER_CHECK, CheckStatus};

    let provider_id = provider.id.ok_or_else(bad)?;
    if pending.provider_id != Some(provider_id) || pending.expires_at <= identity.system_cx().now()
    {
        return Err(bad());
    }
    let callback = oidc::callback_url(identity.config(), provider);
    let outcome = match query.get("code").filter(|c| !c.is_empty()) {
        Some(code) if !query.contains_key("error") => {
            let origin =
                url::Url::parse(identity.config().public_origin.as_str()).map_err(|_| bad())?;
            identity
                .move_test_exchange_provider(provider, &origin, code, &pending.verifier)
                .await
        }
        _ => Err(MoveTestFailure::Refused),
    };
    let (status, reason) = match outcome {
        Ok(()) => (CheckStatus::Passed, None),
        Err(MoveTestFailure::Unavailable) => (
            CheckStatus::Failed,
            Some("The provider could not be reached. Test again in a moment.".to_owned()),
        ),
        Err(_) => (
            CheckStatus::Failed,
            Some(format!(
                "The provider refused {callback}. Add it as a redirect address and test again."
            )),
        ),
    };
    identity
        .record_provider_check(provider_id, status, reason.as_deref(), pending.started_by)
        .await
        .map_err(|_| Box::new(error_page(StatusCode::INTERNAL_SERVER_ERROR, RETRY)))?;
    Ok(redirect(AFTER_CHECK))
}
