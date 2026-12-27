//! The provider check after a move (OV4g plan D6).
//!
//! A sign-in provider's console holds a callback address, so after the instance moves each
//! provider must learn the new one. An admin starts a check here: an ordinary OIDC authorization
//! at this instance's own callback, whose login row is marked `purpose = provider_check`. The
//! normal callback sees the purpose, exchanges the code with this instance's own credentials, and
//! records the outcome in `identity.provider_check`. It never reads an ID token and creates no
//! session, so a check signs nobody in (it is the same proof as the move's provider test, which
//! needed a source and a fenced target that no longer exist after the cutover).

use sqlx::FromRow;
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::providers::{AuthProvider, Preset, ProviderKind};
use crate::secrets::{b64, plus, random, sha256};
use crate::web::oidc::{AuthRequest, authorize_url};
use crate::{Identity, IdentityError, SCHEMA};

/// The `identity.oidc_login.purpose` of a provider check; null is an ordinary sign-in.
pub(crate) const CHECK_PURPOSE: &str = "provider_check";
/// Where a started check lasts.
const CHECK_SECS: i64 = 600;
/// Where the browser goes after a check.
pub(crate) const AFTER_CHECK: &str = "/settings/move";

/// A sign-in provider and the callback address its console must allow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCallback {
    /// The provider's row id.
    pub id: Uuid,
    /// What it is (always an OIDC provider, Google included).
    pub kind: ProviderKind,
    /// The URL-safe name.
    pub slug: String,
    /// The name on the sign-in page.
    pub display_name: String,
    /// The callback path at this instance's origin: Google's `/auth/callback`, every other
    /// provider's `/auth/oidc/<slug>/callback`.
    pub callback_path: String,
    /// Whether people can sign in with it now.
    pub enabled: bool,
}

/// How a check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    /// The provider accepted this instance's callback and credentials.
    Passed,
    /// It did not.
    Failed,
}

impl CheckStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
        }
    }

    fn parse(text: &str) -> Self {
        if text == "passed" {
            Self::Passed
        } else {
            Self::Failed
        }
    }
}

/// The latest check of a provider at an origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCheck {
    /// The provider's row id.
    pub provider_id: Uuid,
    /// The instance origin the check ran at.
    pub origin: String,
    /// How it ended.
    pub status: CheckStatus,
    /// In plain words, why it failed.
    pub reason: Option<String>,
    /// When it ended.
    pub checked_at: Timestamp,
    /// The admin who started it.
    pub checked_by: Option<UserId>,
}

#[derive(FromRow)]
struct CheckRow {
    provider_id: Uuid,
    origin: String,
    status: String,
    reason: Option<String>,
    checked_at: Timestamp,
    checked_by: Option<Uuid>,
}

fn callback_path(provider: &AuthProvider) -> String {
    if provider.preset == Some(Preset::Google) {
        "/auth/callback".to_owned()
    } else {
        format!("/auth/oidc/{}/callback", provider.slug)
    }
}

impl Identity {
    fn origin_text(&self) -> String {
        self.config()
            .public_origin
            .as_str()
            .trim_end_matches('/')
            .to_owned()
    }

    /// The OIDC providers with the callback path each one's console must allow. Admin only.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for anyone but an admin; a database failure.
    pub async fn providers_with_callbacks(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<ProviderCallback>, IdentityError> {
        Ok(self
            .list_auth_providers(cx)
            .await?
            .into_iter()
            .filter(|p| p.kind == ProviderKind::Oidc)
            .filter_map(|p| {
                Some(ProviderCallback {
                    id: p.id?,
                    kind: p.kind,
                    callback_path: callback_path(&p),
                    slug: p.slug,
                    display_name: p.display_name,
                    enabled: p.enabled,
                })
            })
            .collect())
    }

    /// The latest check of every provider at this instance's origin. Admin only.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for anyone but an admin; a database failure.
    pub async fn provider_checks(&self, cx: &Ctx) -> Result<Vec<ProviderCheck>, IdentityError> {
        require_admin(cx.principal()).map_err(|_| IdentityError::NotFound)?;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let rows: Vec<CheckRow> = sqlx::query_as(
            "SELECT provider_id, origin, status, reason, checked_at, checked_by
             FROM identity.provider_check ORDER BY checked_at, provider_id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows
            .into_iter()
            .map(|r| ProviderCheck {
                provider_id: r.provider_id,
                origin: r.origin,
                status: CheckStatus::parse(&r.status),
                reason: r.reason,
                checked_at: r.checked_at,
                checked_by: r.checked_by.map(UserId::from_uuid),
            })
            .collect())
    }

    /// Starts a check of the enabled OIDC provider `provider_id`: stores a login row marked as a
    /// check and returns the provider's authorization URL, whose redirect is this instance's own
    /// callback. Admin only, with a fresh sign-in.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for anyone but an admin or an unknown provider;
    /// [`IdentityError::Invalid`] for a provider that is not enabled;
    /// [`IdentityError::ServiceUnavailable`] when the provider cannot be reached.
    #[tracing::instrument(skip_all, fields(provider_id = %provider_id))]
    pub async fn start_provider_check(
        &self,
        cx: &Ctx,
        provider_id: Uuid,
    ) -> Result<String, IdentityError> {
        require_admin(cx.principal()).map_err(|_| IdentityError::NotFound)?;
        require_step_up(cx.principal(), cx.now())?;
        let provider = self
            .list_auth_providers(cx)
            .await?
            .into_iter()
            .find(|p| p.id == Some(provider_id) && p.kind == ProviderKind::Oidc)
            .ok_or(IdentityError::NotFound)?;
        if !provider.enabled {
            return Err(IdentityError::Invalid("provider is not enabled"));
        }
        let client = self
            .web()
            .provider
            .client(self, &provider, false)
            .await
            .map_err(|_| IdentityError::ServiceUnavailable("provider_unavailable"))?;
        let (state, nonce, verifier) = (
            b64(&random::<32>()?),
            b64(&random::<32>()?),
            b64(&random::<32>()?),
        );
        // No binding cookie: a check starts from an API call, not a browser redirect. The state is
        // random, single use and short lived, and a check changes nothing but its own record.
        let binding_hash = sha256(b64(&random::<32>()?).as_bytes());
        let state_hash = sha256(state.as_bytes());
        let system = self.system_cx();
        let now = system.now();
        let mut tx = Tx::begin(self.db(), SCHEMA, &system).await?;
        sqlx::query("DELETE FROM identity.oidc_login WHERE expires_at <= $1")
            .bind(now)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO identity.oidc_login
                 (state_hash, binding_hash, nonce, pkce_verifier, return_to, step_up, created_at,
                  expires_at, provider_id, purpose, started_by)
             VALUES ($1, $2, $3, $4, $5, false, $6, $7, $8, $9, $10)",
        )
        .bind(state_hash.as_slice())
        .bind(binding_hash.as_slice())
        .bind(&nonce)
        .bind(&verifier)
        .bind(AFTER_CHECK)
        .bind(now)
        .bind(plus(now, CHECK_SECS))
        .bind(provider_id)
        .bind(CHECK_PURPOSE)
        .bind(cx.principal().user_id.as_uuid())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let url = authorize_url(
            &client,
            &AuthRequest {
                state: &state,
                nonce: &nonce,
                verifier: &verifier,
                hd: None,
                scopes: &provider.scopes,
                step_up: false,
                prompt_select: false,
            },
        );
        Ok(url.to_string())
    }

    /// Records the outcome of a check (the callback's half).
    pub(crate) async fn record_provider_check(
        &self,
        provider_id: Uuid,
        status: CheckStatus,
        reason: Option<&str>,
        by: Option<Uuid>,
    ) -> Result<(), IdentityError> {
        let system = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &system).await?;
        sqlx::query(
            "INSERT INTO identity.provider_check
                 (provider_id, origin, status, reason, checked_at, checked_by)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (provider_id, origin) DO UPDATE
             SET status = EXCLUDED.status, reason = EXCLUDED.reason,
                 checked_at = EXCLUDED.checked_at, checked_by = EXCLUDED.checked_by",
        )
        .bind(provider_id)
        .bind(self.origin_text())
        .bind(status.as_str())
        .bind(reason)
        .bind(system.now())
        .bind(by)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}
