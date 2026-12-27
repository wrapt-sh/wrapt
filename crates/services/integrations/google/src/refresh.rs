//! The refresher (SV3b D6): the refresh grant against Google's token endpoint.

use async_trait::async_trait;
use secrecy::SecretString;
use wrapt_integrations_api::sdk::{ConnectorError, IssuedToken, RefreshCtx, TokenRefresher};

use crate::connector::GoogleConnector;
use crate::oauth::Grant;

#[async_trait]
impl TokenRefresher for GoogleConnector {
    async fn refresh(
        &self,
        cx: &RefreshCtx<'_>,
        current: Option<&SecretString>,
    ) -> Result<IssuedToken, ConnectorError> {
        let refresh_token =
            current.ok_or_else(|| ConnectorError::InvalidGrant("no_refresh_token".to_owned()))?;
        let issued = self
            .token_call(cx.gate.clone(), cx.now, Grant::Refresh(refresh_token))
            .await
            .map_err(|error| match error {
                ConnectorError::InvalidGrant(_) => {
                    ConnectorError::InvalidGrant("google_grant_revoked".to_owned())
                }
                other => other,
            })?;
        Ok(IssuedToken {
            token: issued.access_token,
            expires_at: issued.expires_at,
            // Google rotates rarely; when it does the framework stores the new one.
            refresh_token: issued.refresh_token,
            refresh_expires_at: None,
            scopes: issued.scopes,
        })
    }
}
