//! The provider test at the new address (OV4f plan D7): the source starts an OIDC
//! authorization whose `redirect_uri` is the provider's callback **at the target origin** and,
//! for a provider whose credentials move with the bundle (a database row), exchanges the code with
//! that same redirect. Success means the issuer accepts the new redirect and the credentials in
//! effect after the move. A provider that is file-configured on the target is exchanged by the
//! target with its own credentials; the source only builds the authorization for it.
//!
//! Nothing here stores anything: the app keeps the state hash and the sealed PKCE verifier in its
//! own table (`relocation.provider_test`), because a platform crate does not know the move. No
//! ID token is read: the test signs nobody in.

use url::Url;
use uuid::Uuid;
use wrapt_authz::require_admin;
use wrapt_core::Ctx;

use crate::providers::{CredentialSource, Preset, ProviderKind};
use crate::secrets::{b64, random};
use crate::web::oidc::{AuthRequest, OidcError, authorize_url};
use crate::{Identity, IdentityError};

/// What a started test gives the app and the browser.
#[derive(Debug, Clone)]
pub struct MoveTestAuthorization {
    /// The provider's authorization URL, with the redirect at the target origin.
    pub authorize_url: String,
    /// The OIDC `state` (the app stores its hash).
    pub state: String,
    /// The PKCE verifier (the app seals it).
    pub verifier: String,
    /// The redirect URI sent to the provider.
    pub redirect_uri: String,
}

/// Why an exchange did not pass. Closed: nothing from the issuer is repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveTestFailure {
    /// The issuer could not be reached or answered nonsense.
    Unavailable,
    /// The issuer refused the code, the credentials or the redirect address.
    Refused,
    /// The provider is file-configured here: only the target can exchange for it.
    NotExchangeableHere,
}

impl MoveTestFailure {
    /// The text recorded and shown.
    #[must_use]
    pub const fn detail(self) -> &'static str {
        match self {
            Self::Unavailable => "The provider could not be reached.",
            Self::Refused => {
                "The provider refused the new address or the credentials. Add the new redirect address to the provider's allowed list."
            }
            Self::NotExchangeableHere => {
                "This provider is configured in a file; the new server tests it with its own credentials."
            }
        }
    }
}

/// The callback address of `provider` at `origin`: Google's `<origin>/auth/callback`, every other
/// provider's `<origin>/auth/oidc/<slug>/callback`.
fn callback_at(origin: &Url, slug: &str, google: bool) -> String {
    let origin = origin.as_str().trim_end_matches('/');
    if google {
        format!("{origin}/auth/callback")
    } else {
        format!("{origin}/auth/oidc/{slug}/callback")
    }
}

fn parse_origin(origin: &str) -> Result<Url, IdentityError> {
    let url = Url::parse(origin).map_err(|_| IdentityError::Invalid("not an origin"))?;
    if matches!(url.scheme(), "http" | "https") && url.host().is_some() && url.path() == "/" {
        Ok(url)
    } else {
        Err(IdentityError::Invalid("not an origin"))
    }
}

impl Identity {
    /// Starts a test of the OIDC provider `provider_id` for `target_origin`: a fresh state and
    /// PKCE verifier and the authorization URL with the redirect at the target. Admin only.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for anyone but an admin or an unknown or non-OIDC provider;
    /// [`IdentityError::Invalid`] for an origin that is not one;
    /// [`IdentityError::ServiceUnavailable`] when the provider cannot be reached.
    #[tracing::instrument(skip_all, fields(provider_id = %provider_id))]
    pub async fn move_test_authorize(
        &self,
        cx: &Ctx,
        provider_id: Uuid,
        target_origin: &str,
    ) -> Result<MoveTestAuthorization, IdentityError> {
        require_admin(cx.principal()).map_err(|_| IdentityError::NotFound)?;
        let origin = parse_origin(target_origin)?;
        let provider = self
            .effective_providers()
            .await?
            .into_iter()
            .find(|p| p.id == Some(provider_id) && p.kind == ProviderKind::Oidc)
            .ok_or(IdentityError::NotFound)?;
        let redirect_uri = callback_at(
            &origin,
            &provider.slug,
            provider.preset == Some(Preset::Google),
        );
        let client = self
            .web()
            .provider
            .client_with_redirect(self, &provider, &redirect_uri)
            .await
            .map_err(|_| IdentityError::ServiceUnavailable("provider_unavailable"))?;
        let (state, nonce, verifier) = (
            b64(&random::<32>()?),
            b64(&random::<32>()?),
            b64(&random::<32>()?),
        );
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
        Ok(MoveTestAuthorization {
            authorize_url: url.to_string(),
            state,
            verifier,
            redirect_uri,
        })
    }

    /// Exchanges `code` for provider `provider_id` with the redirect it had in
    /// [`move_test_authorize`](Self::move_test_authorize). Only a database provider (its client
    /// secret moves with the bundle) is exchanged here.
    ///
    /// # Errors
    /// [`MoveTestFailure`].
    #[tracing::instrument(skip_all, fields(provider_id = %provider_id))]
    pub async fn move_test_exchange(
        &self,
        provider_id: Uuid,
        target_origin: &str,
        code: &str,
        verifier: &str,
    ) -> Result<(), MoveTestFailure> {
        let origin = parse_origin(target_origin).map_err(|_| MoveTestFailure::Refused)?;
        let provider = self
            .effective_providers()
            .await
            .map_err(|_| MoveTestFailure::Unavailable)?
            .into_iter()
            .find(|p| p.id == Some(provider_id) && p.kind == ProviderKind::Oidc)
            .ok_or(MoveTestFailure::Refused)?;
        if provider.credential_source == CredentialSource::Config {
            return Err(MoveTestFailure::NotExchangeableHere);
        }
        self.move_test_exchange_provider(&provider, &origin, code, verifier)
            .await
    }

    /// The target's half of a provider test (OV4f plan D7): exchanges `code` for the
    /// **file-configured** provider `slug` of this server with this server's own client
    /// credentials, with the redirect it has at `own_origin`. Used by the fenced target's relay
    /// route; a database provider is exchanged by the source.
    ///
    /// # Errors
    /// [`MoveTestFailure`].
    #[tracing::instrument(skip_all, fields(slug = %slug))]
    pub async fn move_test_exchange_own(
        &self,
        slug: &str,
        own_origin: &str,
        code: &str,
        verifier: &str,
    ) -> Result<(), MoveTestFailure> {
        let origin = parse_origin(own_origin).map_err(|_| MoveTestFailure::Refused)?;
        let provider = self
            .effective_providers()
            .await
            .map_err(|_| MoveTestFailure::Unavailable)?
            .into_iter()
            .find(|p| p.slug == slug && p.kind == ProviderKind::Oidc)
            .ok_or(MoveTestFailure::Refused)?;
        if provider.credential_source != CredentialSource::Config {
            return Err(MoveTestFailure::Refused);
        }
        self.move_test_exchange_provider(&provider, &origin, code, verifier)
            .await
    }

    pub(crate) async fn move_test_exchange_provider(
        &self,
        provider: &crate::providers::AuthProvider,
        origin: &Url,
        code: &str,
        verifier: &str,
    ) -> Result<(), MoveTestFailure> {
        let redirect_uri = callback_at(
            origin,
            &provider.slug,
            provider.preset == Some(Preset::Google),
        );
        let web = self.web();
        let client = web
            .provider
            .client_with_redirect(self, provider, &redirect_uri)
            .await
            .map_err(|_| MoveTestFailure::Unavailable)?;
        web.provider
            .exchange_accepted(&client, code, verifier)
            .await
            .map_err(|e| match e {
                OidcError::Unavailable => MoveTestFailure::Unavailable,
                _ => MoveTestFailure::Refused,
            })
    }
}
