//! OIDC with `openidconnect` 4.0.1 over the workspace `reqwest` (plan D11): lazy discovery cached
//! for an hour per provider, the authorization request, the code exchange and ID-token
//! verification. Google and the generic providers of the registry (OS6b) share it.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use openidconnect::core::{
    CoreAuthDisplay, CoreAuthPrompt, CoreErrorResponseType, CoreGenderClaim, CoreJsonWebKey,
    CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm, CoreProviderMetadata,
    CoreResponseType, CoreRevocableToken, CoreRevocationErrorResponse,
    CoreTokenIntrospectionResponse, CoreTokenType,
};
use openidconnect::{
    AdditionalClaims, AsyncHttpClient, AuthenticationFlow, AuthorizationCode, Client, ClientId,
    ClientSecret, CsrfToken, EmptyExtraTokenFields, EndpointMaybeSet, EndpointNotSet, EndpointSet,
    HttpRequest, HttpResponse, IdTokenClaims, IdTokenFields, IssuerUrl, Nonce, PkceCodeChallenge,
    PkceCodeVerifier, RedirectUrl, RequestTokenError, Scope, StandardErrorResponse,
    StandardTokenResponse,
};
use openidconnect::{ClaimsVerificationError, SignatureVerificationError};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use url::Url;
use uuid::Uuid;

use crate::providers::{AuthProvider, CredentialSource, Preset};
use crate::{Identity, IdentityConfig};

/// How long discovery and the keys are kept.
const CACHE_FOR: Duration = Duration::from_secs(3_600);
/// The most of any response read from the issuer.
pub(crate) const MAX_BODY: usize = 1 << 20;
/// The per-request timeout of the sign-in's calls to the issuer.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The claims Google adds to the ID token that the standard set lacks.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub(crate) struct GoogleClaims {
    /// The hosted Workspace domain.
    #[serde(default)]
    pub hd: Option<String>,
}

impl AdditionalClaims for GoogleClaims {}

type Fields = IdTokenFields<
    GoogleClaims,
    EmptyExtraTokenFields,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJwsSigningAlgorithm,
>;
type TokenResponse = StandardTokenResponse<Fields, CoreTokenType>;
pub(crate) type Claims = IdTokenClaims<GoogleClaims, CoreGenderClaim>;
pub(crate) type OidcClient = Client<
    GoogleClaims,
    CoreAuthDisplay,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJsonWebKey,
    CoreAuthPrompt,
    StandardErrorResponse<CoreErrorResponseType>,
    TokenResponse,
    CoreTokenIntrospectionResponse,
    CoreRevocableToken,
    CoreRevocationErrorResponse,
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

/// Why a step failed, without any detail from the issuer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OidcError {
    /// The issuer could not be reached or answered nonsense.
    Unavailable,
    /// The issuer refused the code.
    BadCode,
    /// The ID token is missing or does not verify.
    InvalidToken,
    /// Only the key id is unknown: refetch the keys once.
    UnknownKey,
}

/// The workspace `reqwest` client behind `openidconnect`'s client trait.
struct Http(reqwest::Client);

#[derive(Debug, thiserror::Error)]
#[error("the request to the issuer failed")]
struct HttpError;

impl<'c> AsyncHttpClient<'c> for Http {
    type Error = HttpError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, HttpError>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            let request = reqwest::Request::try_from(request).map_err(|_| HttpError)?;
            let mut response = self.0.execute(request).await.map_err(|_| HttpError)?;
            let mut builder = http::Response::builder().status(response.status());
            for (name, value) in response.headers() {
                builder = builder.header(name, value);
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| HttpError)? {
                if body.len() + chunk.len() > MAX_BODY {
                    return Err(HttpError);
                }
                body.extend_from_slice(&chunk);
            }
            builder.body(body).map_err(|_| HttpError)
        })
    }
}

struct Cached {
    at: Instant,
    client: Arc<OidcClient>,
}

/// One provider's cache slot: `(provider id, revision)`. The id is `None` for Google known only
/// from the configuration. A new revision (any admin change) is a new slot, so a changed client id
/// or secret is never served from the old discovery; the issuer itself cannot change.
type Key = (Option<Uuid>, i64);
type Slot = Arc<Mutex<Option<Cached>>>;

/// Every provider's discovery and keys, cached.
#[derive(Default)]
pub(crate) struct Provider {
    slots: std::sync::Mutex<HashMap<Key, Slot>>,
    http: tokio::sync::OnceCell<Http>,
    /// The client of the provider Test (OS6g-3): built like `http`, with the Test's own timeout.
    probe_http: tokio::sync::OnceCell<reqwest::Client>,
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider").finish_non_exhaustive()
    }
}

fn install_crypto_provider() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Another component may have installed one already; either is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// The one way every call to an issuer is built: no redirects, a per-request `timeout`.
fn issuer_client(timeout: Duration) -> Result<reqwest::Client, OidcError> {
    install_crypto_provider();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|_| OidcError::Unavailable)
}

impl Provider {
    async fn http(&self) -> Result<&Http, OidcError> {
        self.http
            .get_or_try_init(|| async { issuer_client(REQUEST_TIMEOUT).map(Http) })
            .await
    }

    /// The client of the provider Test: the sign-in's construction (no redirects) with the Test's
    /// per-request `timeout`.
    pub(crate) async fn probe_client(
        &self,
        timeout: Duration,
    ) -> Result<&reqwest::Client, OidcError> {
        self.probe_http
            .get_or_try_init(|| async { issuer_client(timeout) })
            .await
    }

    /// The slot of `provider`'s current revision; slots of its older revisions are dropped.
    fn slot(&self, provider: &AuthProvider) -> Slot {
        let key: Key = (provider.id, provider.revision);
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slots.retain(|(id, revision), _| *id != provider.id || *revision == provider.revision);
        slots.entry(key).or_default().clone()
    }

    /// The client for `provider`, discovered on first use and kept for an hour. With `refresh`, the
    /// document and keys are fetched again. A failed discovery is not kept.
    pub(crate) async fn client(
        &self,
        identity: &Identity,
        provider: &AuthProvider,
        refresh: bool,
    ) -> Result<Arc<OidcClient>, OidcError> {
        let slot = self.slot(provider);
        let mut cache = slot.lock().await;
        if !refresh
            && let Some(hit) = cache.as_ref()
            && hit.at.elapsed() < CACHE_FOR
        {
            return Ok(hit.client.clone());
        }
        let client = Arc::new(self.discover(identity, provider).await?);
        *cache = Some(Cached {
            at: Instant::now(),
            client: client.clone(),
        });
        Ok(client)
    }

    async fn discover(
        &self,
        identity: &Identity,
        provider: &AuthProvider,
    ) -> Result<OidcClient, OidcError> {
        let http = self.http().await?;
        let credentials = identity.provider_credentials(provider).await.map_err(|e| {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: the provider's credentials are unavailable");
            OidcError::Unavailable
        })?;
        // Google's issuer is `https://accounts.google.com` with no trailing slash, and the
        // discovery document must name exactly the URL it was fetched for. A configured URL is
        // trimmed; a registry issuer is used as the admin typed it (an issuer is a string).
        let text = if provider.credential_source == CredentialSource::Config {
            credentials.issuer_url.trim_end_matches('/').to_owned()
        } else {
            credentials.issuer_url
        };
        let issuer = IssuerUrl::new(text).map_err(|_| OidcError::Unavailable)?;
        let metadata = CoreProviderMetadata::discover_async(issuer, http)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "identity: OIDC discovery failed");
                OidcError::Unavailable
            })?;
        let redirect = RedirectUrl::new(callback_url(identity.config(), provider))
            .map_err(|_| OidcError::Unavailable)?;
        Ok(OidcClient::from_provider_metadata(
            metadata,
            ClientId::new(credentials.client_id),
            credentials
                .client_secret
                .map(|s| ClientSecret::new(s.expose().to_owned())),
        )
        .set_redirect_uri(redirect))
    }
}

/// The redirect URI of `provider`: Google's stays `<public_origin>/auth/callback` (the Google
/// console's value does not change), every other provider has `/auth/oidc/<slug>/callback`.
pub(crate) fn callback_url(config: &IdentityConfig, provider: &AuthProvider) -> String {
    if provider.preset == Some(Preset::Google) {
        let origin = config.public_origin.as_str().trim_end_matches('/');
        format!("{origin}/auth/callback")
    } else {
        slug_callback_url(config, &provider.slug)
    }
}

/// The redirect URI an unsaved provider named `slug` would have: the Google rule for the slug
/// `google` (the Google preset's slug), the slug rule for any other.
pub(crate) fn draft_callback_url(config: &IdentityConfig, slug: &str) -> String {
    if slug == "google" {
        let origin = config.public_origin.as_str().trim_end_matches('/');
        format!("{origin}/auth/callback")
    } else {
        slug_callback_url(config, slug)
    }
}

/// The redirect URI of a provider named `slug` that is not Google.
pub(crate) fn slug_callback_url(config: &IdentityConfig, slug: &str) -> String {
    let origin = config.public_origin.as_str().trim_end_matches('/');
    format!("{origin}/auth/oidc/{slug}/callback")
}

/// The parameters of one authorization request.
pub(crate) struct AuthRequest<'a> {
    pub state: &'a str,
    pub nonce: &'a str,
    pub verifier: &'a str,
    pub hd: Option<&'a str>,
    /// The scopes of the provider's row (`openid` is always sent).
    pub scopes: &'a [String],
    pub step_up: bool,
    /// Ask for the account chooser (`prompt=select_account`): the retry of a wrong account.
    pub prompt_select: bool,
}

/// The authorization URL for `request`.
pub(crate) fn authorize_url(client: &OidcClient, request: &AuthRequest<'_>) -> Url {
    let challenge = PkceCodeChallenge::from_code_verifier_sha256(&PkceCodeVerifier::new(
        request.verifier.to_owned(),
    ));
    let state = request.state.to_owned();
    let nonce = request.nonce.to_owned();
    let mut builder = client
        .authorize_url(
            AuthenticationFlow::<CoreResponseType>::AuthorizationCode,
            move || CsrfToken::new(state),
            move || Nonce::new(nonce),
        )
        .set_pkce_challenge(challenge)
        .add_extra_param("claims", r#"{"id_token":{"auth_time":{"essential":true}}}"#);
    for scope in request.scopes.iter().filter(|s| s.as_str() != "openid") {
        builder = builder.add_scope(Scope::new(scope.clone()));
    }
    if let Some(hd) = request.hd {
        builder = builder.add_extra_param("hd", hd);
    }
    if request.step_up {
        builder = builder
            .set_max_age(Duration::ZERO)
            .add_prompt(CoreAuthPrompt::Login);
    } else if request.prompt_select {
        builder = builder.add_prompt(CoreAuthPrompt::SelectAccount);
    }
    builder.url().0
}

pub(crate) type IdToken = openidconnect::IdToken<
    GoogleClaims,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJwsSigningAlgorithm,
>;

impl Provider {
    /// Exchanges `code` (with the PKCE `verifier`) for the ID token. The code is single use, so
    /// verification is a separate step that can be repeated after the keys are refetched.
    pub(crate) async fn exchange(
        &self,
        client: &OidcClient,
        code: &str,
        verifier: &str,
    ) -> Result<IdToken, OidcError> {
        let http = self.http().await?;
        let request = client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .map_err(|_| OidcError::Unavailable)?
            .set_pkce_verifier(PkceCodeVerifier::new(verifier.to_owned()));
        let response = request.request_async(http).await.map_err(|e| match e {
            RequestTokenError::ServerResponse(_) => OidcError::BadCode,
            RequestTokenError::Request(_) => OidcError::Unavailable,
            _ => OidcError::InvalidToken,
        })?;
        response
            .extra_fields()
            .id_token()
            .cloned()
            .ok_or(OidcError::InvalidToken)
    }
}

impl Provider {
    /// The client of `provider` with the redirect URI replaced: the address the provider would
    /// have at another origin (the move's provider test, OV4f D7). Discovery is shared.
    pub(crate) async fn client_with_redirect(
        &self,
        identity: &Identity,
        provider: &AuthProvider,
        redirect_uri: &str,
    ) -> Result<OidcClient, OidcError> {
        let client = self.client(identity, provider, false).await?;
        let redirect =
            RedirectUrl::new(redirect_uri.to_owned()).map_err(|_| OidcError::Unavailable)?;
        Ok((*client).clone().set_redirect_uri(redirect))
    }

    /// Exchanges `code` and asks for nothing else: the move's provider test proves the issuer
    /// accepts the credentials and the new redirect URI, it signs nobody in, so no ID token is
    /// required or read.
    pub(crate) async fn exchange_accepted(
        &self,
        client: &OidcClient,
        code: &str,
        verifier: &str,
    ) -> Result<(), OidcError> {
        let http = self.http().await?;
        client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .map_err(|_| OidcError::Unavailable)?
            .set_pkce_verifier(PkceCodeVerifier::new(verifier.to_owned()))
            .request_async(http)
            .await
            .map(|_| ())
            .map_err(|e| match e {
                RequestTokenError::ServerResponse(_) => OidcError::BadCode,
                RequestTokenError::Request(_) => OidcError::Unavailable,
                _ => OidcError::InvalidToken,
            })
    }
}

/// Verifies `id_token` against `client`'s keys, the issuer, the audience, the expiry and
/// `nonce`; RS256 only.
pub(crate) fn verify(
    client: &OidcClient,
    id_token: &IdToken,
    nonce: &str,
) -> Result<Claims, OidcError> {
    let verifier = client
        .id_token_verifier()
        .set_allowed_algs([CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256]);
    match id_token.claims(&verifier, &Nonce::new(nonce.to_owned())) {
        Ok(claims) => Ok(claims.clone()),
        Err(ClaimsVerificationError::SignatureVerification(
            SignatureVerificationError::NoMatchingKey,
        )) => Err(OidcError::UnknownKey),
        Err(e) => {
            tracing::warn!(error = %e, "identity: the ID token did not verify");
            Err(OidcError::InvalidToken)
        }
    }
}
