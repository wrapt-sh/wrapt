//! The refresher: the refresh grant against DigitalOcean's token endpoint. A refresh token works
//! once; every answer carries the new pair, which the framework stores.

use async_trait::async_trait;
use secrecy::SecretString;
use wrapt_integrations_api::sdk::{ConnectorError, IssuedToken, RefreshCtx, TokenRefresher};

use crate::connector::DigitalOceanConnector;
use crate::oauth::Grant;

#[async_trait]
impl TokenRefresher for DigitalOceanConnector {
    async fn refresh(
        &self,
        cx: &RefreshCtx<'_>,
        current: Option<&SecretString>,
    ) -> Result<IssuedToken, ConnectorError> {
        let refresh_token =
            current.ok_or_else(|| ConnectorError::InvalidGrant("no_refresh_token".to_owned()))?;
        let issued = self
            .token_call(cx.gate.as_ref(), cx.now, Grant::Refresh(refresh_token))
            .await
            .map_err(|error| match error {
                ConnectorError::InvalidGrant(_) => {
                    ConnectorError::InvalidGrant("digitalocean_grant_revoked".to_owned())
                }
                other => other,
            })?;
        Ok(IssuedToken {
            token: issued.access_token,
            expires_at: issued.expires_at,
            // The old refresh token is spent: the new one must be stored.
            refresh_token: issued.refresh_token,
            refresh_expires_at: None,
            scopes: issued.scopes,
        })
    }
}
