//! The registrations that hold the instance's address (OV4g plan D6): what an admin must change
//! at each provider after the instance moves to another address.
//!
//! * the shared OAuth redirect of every OAuth connector;
//! * the webhook path of every connection that has one (the endpoint token is in the path, so the
//!   answer is for admins and is never logged);
//! * Google Calendar push, which follows the push address setting.

use sqlx::Row as _;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::dto::{ConnectionId, OriginBinding, OriginBindingKind};

use crate::SCHEMA;
use crate::connections::human;
use crate::error::CoreError;
use crate::service::Integrations;

/// The path of the shared OAuth redirect.
pub const OAUTH_PATH: &str = "/api/v1/integrations/oauth/callback";

impl Integrations {
    /// The registrations at providers that hold this instance's address. Admin only.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for anyone but an admin; database failures.
    pub async fn list_origin_bindings(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<OriginBinding>, IntegrationsError> {
        let viewer = human(cx)?;
        if !viewer.admin || viewer.pending {
            return Err(IntegrationsError::Forbidden);
        }
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;
        let counts = sqlx::query(
            "SELECT provider, count(*) AS n FROM integrations.connection
             WHERE status <> 'revoked' GROUP BY provider",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(CoreError::from)?;
        let hooks = sqlx::query(
            "SELECT id, provider, webhook_token FROM integrations.connection
             WHERE webhook_token IS NOT NULL AND status <> 'revoked' AND provider <> 'google'
             AND provider NOT IN ('runner_secret', 'mail_secret') ORDER BY created_at, id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(CoreError::from)?;
        tx.rollback().await.map_err(CoreError::from)?;
        let count_of = |provider: &str| -> u32 {
            counts
                .iter()
                .find(|r| {
                    r.try_get::<String, _>("provider")
                        .is_ok_and(|p| p == provider)
                })
                .and_then(|r| r.try_get::<i64, _>("n").ok())
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0)
        };
        let name_of = |provider: &str| {
            self.descriptor(provider)
                .map_or_else(|| provider.to_owned(), |d| d.name.clone())
        };

        let mut out = Vec::new();
        for entry in self.catalog_entries() {
            let provider = entry.descriptor.id;
            if self
                .connector(&provider)
                .is_some_and(|c| c.oauth().is_some())
            {
                out.push(OriginBinding {
                    name: entry.descriptor.name,
                    connections: count_of(&provider),
                    configured: entry.configured,
                    kind: OriginBindingKind::OauthRedirect,
                    connection: None,
                    path: OAUTH_PATH.to_owned(),
                    webhook_path: None,
                    provider,
                });
            }
        }
        for row in hooks {
            let id: Uuid = row.try_get("id").map_err(CoreError::from)?;
            let provider: String = row.try_get("provider").map_err(CoreError::from)?;
            let token: String = row.try_get("webhook_token").map_err(CoreError::from)?;
            out.push(OriginBinding {
                name: name_of(&provider),
                configured: self.provider_configured(&provider),
                kind: OriginBindingKind::Webhook,
                connections: 1,
                connection: Some(ConnectionId::from_uuid(id)),
                path: format!("/v1/{provider}/{{token}}"),
                webhook_path: Some(format!("/v1/{provider}/{token}")),
                provider,
            });
        }
        if self.descriptor("google").is_some() {
            out.push(OriginBinding {
                provider: "google".to_owned(),
                name: name_of("google"),
                kind: OriginBindingKind::Push,
                configured: self
                    .0
                    .config
                    .google
                    .as_ref()
                    .is_some_and(|g| g.push_base_url.is_some()),
                connections: count_of("google"),
                connection: None,
                path: "/v1/google/{token}".to_owned(),
                webhook_path: None,
            });
        }
        Ok(out)
    }
}
