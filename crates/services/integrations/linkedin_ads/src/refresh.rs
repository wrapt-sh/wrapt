//! The refresher: the refresh grant against LinkedIn's token endpoint.
//!
//! Always offered, so the core sees an expired or rejected token as "refresh failed" and moves
//! the connection to `needs_reauth` (a missing refresher would only log `no_refresher`). It posts
//! `grant_type=refresh_token` only when the server holds the LinkedIn app's credentials and the
//! connection has a stored refresh token; otherwise it answers
//! `InvalidGrant("token_expired")`. Nothing of the answer's body is copied into an error.

use async_trait::async_trait;
use jiff::SignedDuration;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::sdk::{ConnectorError, IssuedToken, RefreshCtx, TokenRefresher};

use crate::connector::LinkedinAdsConnector;

fn plus(now: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(now.as_jiff() + SignedDuration::from_secs(secs))
}

fn token_expired() -> ConnectorError {
    ConnectorError::InvalidGrant("token_expired".to_owned())
}

#[async_trait]
impl TokenRefresher for LinkedinAdsConnector {
    async fn refresh(
        &self,
        cx: &RefreshCtx<'_>,
        current: Option<&SecretString>,
    ) -> Result<IssuedToken, ConnectorError> {
        let has_refresh_token = cx
            .connection
            .metadata
            .get("refresh_token")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (Some((client_id, client_secret)), Some(refresh_token), true) =
            (self.settings.client(), current, has_refresh_token)
        else {
            return Err(token_expired());
        };
        let answer = self
            .client
            .post_form(
                self.settings.token_url.clone(),
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh_token.expose_secret()),
                    ("client_id", client_id),
                    ("client_secret", client_secret.expose_secret()),
                ],
                &*cx.gate,
                "linkedin_ads:oauth",
                cx.now,
            )
            .await?;
        if !(200..300).contains(&answer.status) {
            let error = answer
                .body
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return Err(match (answer.status, error) {
                (_, "invalid_grant") | (400 | 401, "invalid_request" | "") => {
                    ConnectorError::InvalidGrant("linkedin_grant_rejected".to_owned())
                }
                (_, "invalid_client" | "unauthorized_client") | (401 | 403, _) => {
                    ConnectorError::Permanent {
                        code: "client_rejected".to_owned(),
                        message: "LinkedIn rejected the app credentials".to_owned(),
                    }
                }
                (status, _) => ConnectorError::Permanent {
                    code: format!("http_{status}"),
                    message: String::new(),
                },
            });
        }
        let body = &answer.body;
        let token = body
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(|t| SecretString::from(t.to_owned()))
            .ok_or_else(|| ConnectorError::Permanent {
                code: "bad_response".to_owned(),
                message: "the token answer has no access token".to_owned(),
            })?;
        let expires_at = body
            .get("expires_in")
            .and_then(Value::as_i64)
            .map(|secs| plus(cx.now, secs));
        let rotated = body
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(|t| SecretString::from(t.to_owned()));
        // LinkedIn says how long the refresh token has left: the rotated token keeps the
        // original expiry rather than a fresh year.
        let refresh_expires_at = rotated
            .as_ref()
            .and(body.get("refresh_token_expires_in").and_then(Value::as_i64))
            .map(|secs| plus(cx.now, secs));
        Ok(IssuedToken {
            token,
            expires_at,
            refresh_token: rotated,
            refresh_expires_at,
            scopes: Vec::new(),
        })
    }
}
