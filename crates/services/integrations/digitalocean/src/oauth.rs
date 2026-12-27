//! OAuth 2.0 with PKCE: the authorization URL, the code exchange and revocation. DigitalOcean's
//! refresh tokens are single use: [`TokenRefresher`](crate::refresh) hands the new pair back.

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use url::Url;
use wrapt_core::time::{Clock, SystemClock, Timestamp};
use wrapt_integrations_api::sdk::{
    AuthRequest, CallGate, ConnectCtx, ConnectorError, OAuthProvider, TokenSet,
};

use crate::client::Via;
use crate::connector::DigitalOceanConnector;
use crate::model::TokenReply;

/// Which grant to ask for.
pub(crate) enum Grant<'a> {
    Code {
        code: &'a str,
        verifier: &'a str,
        redirect_uri: &'a Url,
    },
    Refresh(&'a SecretString),
}

/// What a token endpoint answered, with secrets kept out of `Debug`.
pub(crate) struct Issued {
    pub access_token: SecretString,
    pub expires_at: Option<Timestamp>,
    pub refresh_token: Option<SecretString>,
    pub scopes: Vec<String>,
}

impl DigitalOceanConnector {
    /// Asks the token endpoint for `grant`, through the gate.
    pub(crate) async fn token_call(
        &self,
        gate: &dyn CallGate,
        now: Timestamp,
        grant: Grant<'_>,
    ) -> Result<Issued, ConnectorError> {
        let settings = self.settings();
        let secret = settings.client_secret.expose_secret();
        let redirect;
        let form: Vec<(&str, &str)> = match grant {
            Grant::Code {
                code,
                verifier,
                redirect_uri,
            } => {
                redirect = redirect_uri.to_string();
                vec![
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("code_verifier", verifier),
                    ("redirect_uri", &redirect),
                    ("client_id", &settings.client_id),
                    ("client_secret", secret),
                ]
            }
            Grant::Refresh(token) => vec![
                ("grant_type", "refresh_token"),
                ("refresh_token", token.expose_secret()),
                ("client_id", &settings.client_id),
                ("client_secret", secret),
            ],
        };
        let reply = self
            .client()
            .post_form(Via { gate, now }, settings.token_url.clone(), &form)
            .await?;
        let token: TokenReply = reply.json()?;
        Ok(Issued {
            expires_at: token
                .expires_in
                .filter(|s| *s > 0)
                .and_then(|s| {
                    now.as_jiff()
                        .checked_add(jiff::SignedDuration::from_secs(s))
                        .ok()
                })
                .map(Timestamp::from_jiff),
            refresh_token: token
                .refresh_token
                .filter(|t| !t.is_empty())
                .map(SecretString::from),
            scopes: token
                .scope
                .as_deref()
                .map(|s| {
                    s.split([' ', ','])
                        .filter(|p| !p.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            access_token: SecretString::from(token.access_token),
        })
    }
}

#[async_trait]
impl OAuthProvider for DigitalOceanConnector {
    fn scopes(&self) -> Vec<String> {
        self.settings().scopes.clone()
    }

    fn required_scopes(&self) -> Vec<String> {
        Vec::new()
    }

    fn authorize_url(&self, r: &AuthRequest) -> Url {
        let mut url = self.settings().auth_url.clone();
        url.set_query(None);
        url.query_pairs_mut()
            .append_pair("client_id", &self.settings().client_id)
            .append_pair("redirect_uri", r.redirect_uri.as_str())
            .append_pair("response_type", "code")
            .append_pair("scope", &r.scopes.join(" "))
            .append_pair("state", &r.state)
            .append_pair("code_challenge", &r.pkce_challenge)
            .append_pair("code_challenge_method", "S256");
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
                cx.gate.as_ref(),
                cx.now,
                Grant::Code {
                    code,
                    verifier: pkce_verifier,
                    redirect_uri,
                },
            )
            .await?;
        // Without a refresh token the connection would stop working in 30 days.
        if issued.refresh_token.is_none() {
            return Err(ConnectorError::Permanent {
                code: "no_refresh_token".to_owned(),
                message: "DigitalOcean did not issue a refresh token".to_owned(),
            });
        }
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
                self.settings().revoke_url.clone(),
                &[("token", token.expose_secret())],
            )
            .await;
        match result {
            Ok(_) => Ok(()),
            // Already gone at DigitalOcean: the goal is reached.
            Err(ConnectorError::Permanent { code, .. }) if code == "invalid_token" => Ok(()),
            Err(error) => Err(error),
        }
    }
}
