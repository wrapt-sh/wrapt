//! OAuth 2.0 with PKCE (SV3b D6): the authorization URL, the code exchange, the refresh grant
//! and revocation.
//!
//! The `oauth2` crate (v5, no bundled HTTP client) builds the URLs and requests and parses the
//! token responses; the transport is a closure over this crate's own `reqwest` client, so every
//! call goes through the [`CallGate`], has the client's timeouts and no redirects, and its
//! answer is mapped by [`classify`](crate::client::classify).

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use oauth2::basic::BasicClient;
use oauth2::{
    AsyncHttpClient, AuthType, AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken,
    HttpRequest, HttpResponse, PkceCodeVerifier, RedirectUrl, RefreshToken, RequestTokenError,
    Scope, TokenResponse, TokenUrl,
};
use secrecy::{ExposeSecret, SecretString};
use url::Url;
use wrapt_core::time::{Clock, SystemClock, Timestamp};
use wrapt_integrations_api::dto::GMAIL_SEND_SCOPE;
use wrapt_integrations_api::sdk::{
    AuthRequest, CallGate, ConnectCtx, ConnectorError, OAuthProvider, TokenSet,
};

use crate::client::{KEY_OAUTH, PER_MINUTE_OAUTH, Surface, Via, classify, outcome_of};
use crate::connector::GoogleConnector;
use wrapt_integrations_api::sdk::CallOutcome;

/// The calendar scope the connector needs (read-only access to events).
pub const CALENDAR_SCOPE: &str = "https://www.googleapis.com/auth/calendar.events.readonly";

/// Read access to Meet conference records and recordings (CC1b D6). Requested, not required:
/// Google's granular consent lets a person leave it unticked.
pub const MEET_SCOPE: &str = "https://www.googleapis.com/auth/meetings.space.readonly";

/// Read access to the Drive files Meet created (CC1b D6); narrower than `drive.readonly`.
pub const DRIVE_MEET_SCOPE: &str = "https://www.googleapis.com/auth/drive.meet.readonly";

/// What a token endpoint answered, with secrets kept out of `Debug`.
pub struct Issued {
    /// The access token.
    pub access_token: SecretString,
    /// When it expires.
    pub expires_at: Option<Timestamp>,
    /// The refresh token, if the answer carried one.
    pub refresh_token: Option<SecretString>,
    /// The scopes granted (empty when Google did not say).
    pub scopes: Vec<String>,
}

impl fmt::Debug for Issued {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Issued")
            .field("expires_at", &self.expires_at)
            .field("scopes", &self.scopes)
            .finish_non_exhaustive()
    }
}

/// Which grant to ask for.
pub(crate) enum Grant<'a> {
    Code {
        code: &'a str,
        verifier: &'a str,
        redirect_uri: &'a Url,
    },
    Refresh(&'a SecretString),
}

/// How the transport closure fails.
#[derive(Debug)]
enum Transport {
    Gate(ConnectorError),
    Net(String),
}

impl fmt::Display for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the token request could not be made")
    }
}

impl std::error::Error for Transport {}

/// The `oauth2` transport: this crate's client behind the gate.
struct Hook {
    http: reqwest::Client,
    gate: Arc<dyn CallGate>,
    /// The mapped error of the last answer.
    mapped: Arc<Mutex<Option<ConnectorError>>>,
    now: Timestamp,
}

impl Hook {
    async fn run(&self, request: HttpRequest) -> Result<HttpResponse, Transport> {
        self.gate
            .admit(KEY_OAUTH, PER_MINUTE_OAUTH)
            .await
            .map_err(Transport::Gate)?;
        let (parts, body) = request.into_parts();
        let sent = self
            .http
            .request(parts.method, parts.uri.to_string())
            .headers(parts.headers)
            .body(body)
            .send()
            .await;
        let response = match sent {
            Ok(r) => r,
            Err(error) => {
                self.gate.record(CallOutcome::Failure).await;
                return Err(Transport::Net(format!(
                    "request failed: {}",
                    error.without_url()
                )));
            }
        };
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = match response.bytes().await {
            Ok(b) => b,
            Err(error) => {
                self.gate.record(CallOutcome::Failure).await;
                return Err(Transport::Net(format!(
                    "reading the response failed: {}",
                    error.without_url()
                )));
            }
        };
        let error = classify(Surface::Oauth, status.as_u16(), &headers, &bytes, self.now);
        self.gate.record(outcome_of(error.as_ref())).await;
        if let Ok(mut slot) = self.mapped.lock() {
            *slot = error;
        }
        let mut out = HttpResponse::new(bytes.to_vec());
        *out.status_mut() = status;
        *out.headers_mut() = headers;
        Ok(out)
    }
}

impl<'c> AsyncHttpClient<'c> for Hook {
    type Error = Transport;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, Transport>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(self.run(request))
    }
}

impl GoogleConnector {
    /// Asks the token endpoint for `grant`, through the gate.
    pub(crate) async fn token_call(
        &self,
        gate: Arc<dyn CallGate>,
        now: Timestamp,
        grant: Grant<'_>,
    ) -> Result<Issued, ConnectorError> {
        let settings = self.settings();
        let client = BasicClient::new(ClientId::new(settings.client_id.clone()))
            .set_client_secret(ClientSecret::new(
                settings.client_secret.expose_secret().to_owned(),
            ))
            .set_auth_uri(AuthUrl::from_url(settings.auth_url.clone()))
            .set_token_uri(TokenUrl::from_url(settings.token_url.clone()))
            .set_auth_type(AuthType::RequestBody);

        // The answer's mapped error, kept for the cases the crate reports as a parse failure.
        let mapped: Arc<Mutex<Option<ConnectorError>>> = Arc::new(Mutex::new(None));
        let hook = Hook {
            http: self.client().http().clone(),
            gate,
            mapped: mapped.clone(),
            now,
        };

        let result = match grant {
            Grant::Code {
                code,
                verifier,
                redirect_uri,
            } => {
                client
                    .set_redirect_uri(RedirectUrl::from_url(redirect_uri.clone()))
                    .exchange_code(AuthorizationCode::new(code.to_owned()))
                    .set_pkce_verifier(PkceCodeVerifier::new(verifier.to_owned()))
                    .request_async(&hook)
                    .await
            }
            Grant::Refresh(token) => {
                client
                    .exchange_refresh_token(&RefreshToken::new(token.expose_secret().to_owned()))
                    .request_async(&hook)
                    .await
            }
        };
        match result {
            Ok(response) => Ok(Issued {
                expires_at: response
                    .expires_in()
                    .and_then(|d| now.as_jiff().checked_add(d).ok())
                    .map(Timestamp::from_jiff),
                refresh_token: response
                    .refresh_token()
                    .map(|t| SecretString::from(t.secret().clone())),
                scopes: response
                    .scopes()
                    .map(|all| all.iter().map(|s| s.to_string()).collect())
                    .unwrap_or_default(),
                access_token: SecretString::from(response.access_token().secret().clone()),
            }),
            Err(RequestTokenError::Request(Transport::Gate(error))) => Err(error),
            Err(RequestTokenError::Request(Transport::Net(message))) => {
                Err(ConnectorError::Transient(message))
            }
            // The answer was not a token: the status and body decided what it means.
            Err(_) => Err(mapped
                .lock()
                .ok()
                .and_then(|mut slot| slot.take())
                .unwrap_or(ConnectorError::Permanent {
                    code: "bad_response".to_owned(),
                    message: "the token endpoint answered something unexpected".to_owned(),
                })),
        }
    }
}

#[async_trait]
impl OAuthProvider for GoogleConnector {
    fn scopes(&self) -> Vec<String> {
        vec![
            "openid".to_owned(),
            "email".to_owned(),
            CALENDAR_SCOPE.to_owned(),
            MEET_SCOPE.to_owned(),
            DRIVE_MEET_SCOPE.to_owned(),
        ]
    }

    fn required_scopes(&self) -> Vec<String> {
        vec![CALENDAR_SCOPE.to_owned()]
    }

    fn feature_scopes(&self, feature: &str) -> Option<Vec<String>> {
        match feature {
            // Send mail from the person's own Gmail (ADR-0110 §2).
            "email" => Some(vec![GMAIL_SEND_SCOPE.to_owned()]),
            _ => None,
        }
    }

    fn revoke_is_grant_wide(&self) -> bool {
        true
    }

    fn authorize_url(&self, r: &AuthRequest) -> Url {
        let settings = self.settings();
        let client = BasicClient::new(ClientId::new(settings.client_id.clone()))
            .set_auth_uri(AuthUrl::from_url(settings.auth_url.clone()))
            .set_redirect_uri(RedirectUrl::from_url(r.redirect_uri.clone()));
        let state = r.state.clone();
        let mut request = client.authorize_url(move || CsrfToken::new(state));
        for scope in &r.scopes {
            request = request.add_scope(Scope::new(scope.clone()));
        }
        let mut request = request
            .add_extra_param("code_challenge", r.pkce_challenge.clone())
            .add_extra_param("code_challenge_method", "S256")
            // A refresh token every time, and the consent screen again on a reconnect.
            .add_extra_param("access_type", "offline")
            .add_extra_param("prompt", "consent");
        if !r.features.is_empty() {
            // Incremental authorization: the new grant keeps what the person already granted,
            // so a reconnect for a feature does not drop the calendar or Meet scopes.
            request = request.add_extra_param("include_granted_scopes", "true");
        }
        let (url, _) = request.url();
        url
    }

    async fn exchange(
        &self,
        cx: &ConnectCtx<'_>,
        code: &str,
        pkce_verifier: &str,
        redirect_uri: &Url,
    ) -> Result<TokenSet, ConnectorError> {
        let issued = self
            .token_call(
                cx.gate.clone(),
                cx.now,
                Grant::Code {
                    code,
                    verifier: pkce_verifier,
                    redirect_uri,
                },
            )
            .await?;
        Ok(TokenSet {
            access_token: issued.access_token,
            expires_at: issued.expires_at,
            refresh_token: issued.refresh_token,
            refresh_expires_at: None,
            scopes: issued.scopes,
        })
    }

    async fn revoke(
        &self,
        gate: &dyn CallGate,
        token: &SecretString,
    ) -> Result<(), ConnectorError> {
        let now = SystemClock.now();
        let result = self
            .client()
            .post_form(
                Via { gate, now },
                Surface::Oauth,
                self.settings().revoke_url.clone(),
                &[("token", token.expose_secret())],
            )
            .await;
        match result {
            Ok(_) => Ok(()),
            // Already gone at Google: the goal is reached.
            Err(ConnectorError::Permanent { code, .. }) if code == "invalid_token" => Ok(()),
            Err(error) => Err(error),
        }
    }
}
