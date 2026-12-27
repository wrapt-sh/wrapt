//! The `account_credentials` grant as the connector's [`TokenRefresher`] (CC1b D7).
//!
//! The app's credentials are static secrets in server configuration, so the connection has no
//! refresh token: the stored access credential (kind `app_installation`, as for the GitHub App)
//! is renewed by minting a new token with `current = None`. An app Zoom refuses (`401`,
//! `invalid_client`) is `InvalidGrant`, which the core turns into `needs_reauth`.

use async_trait::async_trait;
use secrecy::SecretString;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::sdk::{
    CallGate, ConnectorError, IssuedToken, RefreshCtx, TokenRefresher,
};

use crate::client::Minted;
use crate::connector::ZoomConnector;

impl ZoomConnector {
    /// Mints an access token with the app's credentials.
    ///
    /// # Errors
    /// `InvalidGrant` when Zoom refuses the app; see [`Client::mint`](crate::client::Client::mint).
    pub async fn mint(
        &self,
        gate: &dyn CallGate,
        now: Timestamp,
    ) -> Result<Minted, ConnectorError> {
        let s = &self.settings;
        self.client
            .mint(
                gate,
                now,
                &s.oauth_url,
                &s.account_id,
                &s.client_id,
                &s.client_secret,
            )
            .await
    }
}

#[async_trait]
impl TokenRefresher for ZoomConnector {
    async fn refresh(
        &self,
        cx: &RefreshCtx<'_>,
        _current: Option<&SecretString>,
    ) -> Result<IssuedToken, ConnectorError> {
        let minted = self.mint(&*cx.gate, cx.now).await?;
        Ok(IssuedToken {
            token: minted.token,
            expires_at: Some(minted.expires_at),
            refresh_token: None,
            refresh_expires_at: None,
            scopes: Vec::new(),
        })
    }
}
