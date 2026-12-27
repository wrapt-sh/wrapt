//! Linking a provider identity to a signed-in person (OS6g-2, ADR-0120 section 3).
//!
//! The start is an API call ([`crate::SignInMethods::start_link`]: a normal CSRF-protected `POST`
//! that needs a fresh sign-in), not a `GET`, so no cross-site navigation can start a link. It
//! stores a one-time intent in `identity.link_login`, bound to the authorizing session and
//! person. The shared callback (`/auth/callback`, `/auth/oidc/{slug}/callback`) finds the state in
//! `oidc_login` first and, when absent, here; for a link it runs the usual verification and then
//! re-checks in one transaction that the authorizing session is still live, belongs to the person,
//! is the session presenting the callback and signed in recently, before it links. A link never
//! provisions anyone and never starts a session. The previous binary's callback reads only
//! `oidc_login`, so it cannot consume a link state and can never turn a link into a sign-in.

use axum::response::Response;
use http::StatusCode;
use http::request::Parts;
use sqlx::query;
use subtle::ConstantTimeEq as _;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::oidc::{self, AuthRequest};
use super::oidc_flow::{Flow, Pending, usable_generic, usable_google};
use super::{error_page, html, redirect, secs};
use crate::events::IdentityEvent;
use crate::model::{IdentityOrigin, VerifiedIdentity};
use crate::providers::{AuthProvider, Preset};
use crate::secrets::{b64, plus, random, sha256};
use crate::sign_in_methods::{LinkStart, lock_person};
use crate::{Identity, IdentityError, SCHEMA};

/// How long a started link may take.
const LINK_SECS: i64 = 600;
/// How recent the authorizing session's sign-in must be at the callback (ADR-0009).
const STEP_UP_SECS: i64 = 15 * 60;
/// Where a finished link returns the person.
const DONE: &str = "/settings/account?linked=1";

/// Who a link intent belongs to.
#[derive(Clone, Copy)]
pub(super) struct LinkTarget {
    pub session_id: Uuid,
    pub user_id: Uuid,
}

#[derive(sqlx::FromRow)]
struct LinkRow {
    binding_hash: Vec<u8>,
    nonce: String,
    pkce_verifier: String,
    session_id: Uuid,
    user_id: Uuid,
    provider_id: Option<Uuid>,
    expires_at: Timestamp,
}

/// Takes the intent of `state` (single use), shaped like a pending sign-in.
pub(super) async fn consume(
    identity: &Identity,
    state_hash: &[u8],
) -> Result<Option<Pending>, IdentityError> {
    let cx = identity.system_cx();
    let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
    let row: Option<LinkRow> = sqlx::query_as(
        "DELETE FROM identity.link_login WHERE state_hash = $1
         RETURNING binding_hash, nonce, pkce_verifier, session_id, user_id, provider_id, expires_at",
    )
    .bind(state_hash)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row.map(|r| Pending {
        binding_hash: r.binding_hash,
        nonce: r.nonce,
        verifier: r.pkce_verifier,
        return_to: DONE.to_owned(),
        step_up: false,
        expires_at: r.expires_at,
        invite_hash: None,
        provider_id: r.provider_id,
        purpose: None,
        started_by: None,
        link: Some(LinkTarget {
            session_id: r.session_id,
            user_id: r.user_id,
        }),
    }))
}

/// Removes link intents past their lifetime.
pub(crate) async fn sweep(tx: &mut Tx, now: Timestamp) -> Result<(), IdentityError> {
    query("DELETE FROM identity.link_login WHERE expires_at <= $1")
        .bind(now)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

impl Identity {
    /// The provider `slug` of the person's link: Google by its slug, any other enabled generic
    /// OIDC provider; never the password row.
    async fn linkable_provider(&self, slug: &str) -> Result<AuthProvider, IdentityError> {
        let found = if slug == "google" {
            usable_google(self).await
        } else {
            usable_generic(self, slug).await
        };
        found.map_err(|_| IdentityError::NotFound)
    }

    /// See [`crate::SignInMethods::start_link`]; the caller has checked the session and step-up.
    pub(crate) async fn begin_link(
        &self,
        cx: &Ctx,
        session_id: Uuid,
        slug: &str,
    ) -> Result<LinkStart, IdentityError> {
        let me = cx.principal().user_id;
        let provider = self.linkable_provider(slug).await?;
        let google = provider.preset == Some(Preset::Google);
        // Google's intents record no provider (the route identifies them), like its logins.
        let provider_id = if google { None } else { provider.id };

        let now = cx.now();
        // The checks first, in a short transaction: nothing is held open during discovery.
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let live: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM identity.session WHERE id = $1 AND user_id = $2
               AND revoked_at IS NULL AND expires_at > $3 AND idle_expires_at > $3",
        )
        .bind(session_id)
        .bind(me.as_uuid())
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        if live.is_none() {
            return Err(IdentityError::Forbidden("the session is not the caller's"));
        }
        let linked: bool = if google {
            sqlx::query_scalar("SELECT google_sub IS NOT NULL FROM identity.\"user\" WHERE id = $1")
                .bind(me.as_uuid())
                .fetch_one(&mut *tx)
                .await?
        } else {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM identity.user_identity
                                WHERE provider_id = $1 AND user_id = $2)",
            )
            .bind(provider_id)
            .bind(me.as_uuid())
            .fetch_one(&mut *tx)
            .await?
        };
        tx.rollback().await?;
        if linked {
            return Err(IdentityError::Conflict("already_linked"));
        }
        let client = self
            .web()
            .provider
            .client(self, &provider, false)
            .await
            .map_err(|_| IdentityError::ServiceUnavailable("provider_unavailable"))?;

        let state = b64(&random::<32>()?);
        let nonce = b64(&random::<32>()?);
        let binding = b64(&random::<32>()?);
        let verifier = b64(&random::<32>()?);
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        sweep(&mut tx, now).await?;
        sqlx::query(
            "INSERT INTO identity.link_login
                 (state_hash, binding_hash, nonce, pkce_verifier, session_id, user_id, provider_id,
                  created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(sha256(state.as_bytes()).as_slice())
        .bind(sha256(binding.as_bytes()).as_slice())
        .bind(&nonce)
        .bind(&verifier)
        .bind(session_id)
        .bind(me.as_uuid())
        .bind(provider_id)
        .bind(now)
        .bind(plus(now, LINK_SECS))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let url = oidc::authorize_url(
            &client,
            &AuthRequest {
                state: &state,
                nonce: &nonce,
                verifier: &verifier,
                hd: None,
                scopes: &provider.scopes,
                step_up: false,
                // Linking a second account: let the person choose which one.
                prompt_select: true,
            },
        );
        Ok(LinkStart {
            start_url: url.to_string(),
            set_cookie: self.oidc_cookie(&binding, 600),
        })
    }
}

fn fail(e: impl Into<IdentityError>) -> Box<Response> {
    tracing::warn!(error = %e.into(), "identity: a link failed");
    Box::new(error_page(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Something went wrong. Try again.",
    ))
}

fn refuse(message: &str) -> Box<Response> {
    Box::new(error_page(StatusCode::FORBIDDEN, message))
}

fn not_fresh() -> Box<Response> {
    Box::new(html::page(
        StatusCode::FORBIDDEN,
        "Sign-in is no longer fresh",
        "<p>Your sign-in is no longer fresh. Start again.</p>\
         <a class=\"button\" href=\"/settings/account\">Back to My account</a>",
    ))
}

/// Finishes a link at the callback: the provider has proven `subject`. Everything is decided in
/// one transaction under the person's lock. Never provisions, never starts a session.
pub(super) async fn finish(
    identity: &Identity,
    parts: &Parts,
    provider: &AuthProvider,
    flow: Flow,
    target: LinkTarget,
    verified: &VerifiedIdentity,
    origin: &IdentityOrigin,
) -> Result<Response, Box<Response>> {
    let subject = verified.sub.as_str();
    let cx = identity.system_cx();
    let now = cx.now();
    let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await.map_err(fail)?;
    lock_person(&mut tx, target.user_id).await.map_err(fail)?;

    // The authorizing session is still live, is the person's, is the one presenting this callback
    // and authenticated recently; the person is active.
    let session: Option<(Vec<u8>, Option<Timestamp>)> = sqlx::query_as(
        "SELECT s.id_hash, s.auth_time
         FROM identity.session s JOIN identity.\"user\" u ON u.id = s.user_id
         WHERE s.id = $1 AND s.user_id = $2 AND s.revoked_at IS NULL
           AND s.expires_at > $3 AND s.idle_expires_at > $3
           AND u.status = 'active' AND NOT u.is_system
         FOR SHARE OF s",
    )
    .bind(target.session_id)
    .bind(target.user_id)
    .bind(now)
    .fetch_optional(&mut *tx)
    .await
    .map_err(fail)?;
    let Some((id_hash, auth_time)) = session else {
        return Err(not_fresh());
    };
    let presented = identity.presented_session_hash(&parts.headers);
    if !presented.is_some_and(|h| bool::from(h.as_slice().ct_eq(&id_hash))) {
        return Err(not_fresh());
    }
    let now_secs = secs(now);
    let fresh = auth_time.is_some_and(|t| {
        let t = secs(t);
        t <= now_secs && now_secs - t < STEP_UP_SECS
    });
    if !fresh {
        return Err(not_fresh());
    }

    // The same claim and domain rules as an ordinary sign-in, for the person's role.
    let role: String = sqlx::query_scalar("SELECT role FROM identity.\"user\" WHERE id = $1")
        .bind(target.user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(fail)?;
    let role = role
        .parse::<Role>()
        .map_err(|_| fail(IdentityError::Internal("unknown role in the database")))?;
    if identity
        .check_link_eligible(origin, verified, role)
        .is_err()
    {
        return Err(refuse(
            "This account could not be used to sign in here, so it was not linked.",
        ));
    }

    let user = UserId::from_uuid(target.user_id);
    let linked = match flow {
        Flow::Google => link_google(&mut tx, target.user_id, subject, now).await?,
        Flow::Generic => {
            let provider_id = provider
                .id
                .ok_or_else(|| fail(IdentityError::Internal("a provider without a row")))?;
            link_generic(&mut tx, target.user_id, provider_id, subject, now).await?
        }
    };
    if linked {
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::SignInMethodLinked {
                    user_id: user,
                    provider: provider.slug.clone(),
                },
            )
            .await
            .map_err(fail)?;
    }
    tx.commit().await.map_err(fail)?;
    Ok(redirect(DONE))
}

async fn link_google(
    tx: &mut Tx,
    user: Uuid,
    subject: &str,
    now: Timestamp,
) -> Result<bool, Box<Response>> {
    let db = |e: sqlx::Error| fail(e);
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM identity.\"user\" WHERE google_sub = $1")
            .bind(subject)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?;
    match owner {
        Some(o) if o != user => {
            return Err(refuse("This account is already linked to someone else."));
        }
        Some(_) => return Ok(false),
        None => {}
    }
    let done = query(
        "UPDATE identity.\"user\" SET google_sub = $2, google_linked_at = $3, updated_at = $3
         WHERE id = $1 AND google_sub IS NULL",
    )
    .bind(user)
    .bind(subject)
    .bind(now)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    if done.rows_affected() == 0 {
        return Err(refuse(
            "A different account of this provider is already linked. Unlink it first.",
        ));
    }
    Ok(true)
}

async fn link_generic(
    tx: &mut Tx,
    user: Uuid,
    provider: Uuid,
    subject: &str,
    now: Timestamp,
) -> Result<bool, Box<Response>> {
    let db = |e: sqlx::Error| fail(e);
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM identity.user_identity WHERE provider_id = $1 AND subject = $2",
    )
    .bind(provider)
    .bind(subject)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    match owner {
        Some(o) if o != user => {
            return Err(refuse("This account is already linked to someone else."));
        }
        Some(_) => return Ok(false),
        None => {}
    }
    let other: Option<String> = sqlx::query_scalar(
        "SELECT subject FROM identity.user_identity WHERE provider_id = $1 AND user_id = $2",
    )
    .bind(provider)
    .bind(user)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    if other.is_some() {
        return Err(refuse(
            "A different account of this provider is already linked. Unlink it first.",
        ));
    }
    query(
        "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(provider)
    .bind(subject)
    .bind(user)
    .bind(now)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    Ok(true)
}
