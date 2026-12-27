//! The credentials of a service plugin (PL8 D2, D4, D8, amendments A1, A6, A8): minting a token
//! (an identity account under the agent ceiling) and a signing secret (sealed in the vault),
//! linking them to the plugin, and revoking them.
//!
//! The plugin id of a request comes from the `service_credential` link, never from the request.
//! Identity and the vault are other modules, reached through the traits in `wrapt-plugins-api`;
//! their calls commit on their own, so each function orders them to fail closed: a token is
//! revoked before the transaction that records its revocation commits, and a minted token whose
//! transaction fails is revoked again by the caller ([`Plugins::unmint`]).

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_plugin_sdk::manifest::Permissions;
use wrapt_plugins_api::{PluginsError, ServiceAccountSpec, ServiceCredentials, ServiceTierDeps};

use super::repo::{self, CredentialWrite};
use crate::error::{internal, sqlx_err};
use crate::service::Plugins;

/// A fresh signing secret: 256 random bits as `whsec_` and 64 hex digits.
fn new_signing_secret() -> Result<String, PluginsError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| internal(&e))?;
    let mut out = String::from("whsec_");
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

/// What the plugin's account holds: exactly the approved scopes and data classes, and the
/// projects the admin named.
pub(crate) fn account_spec(
    plugin_id: &str,
    permissions: &Permissions,
    projects: &[Uuid],
) -> ServiceAccountSpec {
    ServiceAccountSpec {
        plugin_id: plugin_id.to_owned(),
        scopes: permissions.scopes.clone(),
        data_classes: permissions.data_classes.clone(),
        projects: projects.to_vec(),
    }
}

impl Plugins {
    /// The identity and vault pieces, or the refusal that stands for a process without them.
    pub(crate) fn service_tier(&self) -> Result<&ServiceTierDeps, PluginsError> {
        self.deps.service.as_ref().ok_or_else(|| {
            crate::error::refusal(&wrapt_plugin_sdk::refusal::Refusal::ServiceTierUnsupported)
        })
    }

    /// Mints the plugin's token and signing secret and links them to it, in `tx`. The new
    /// credentials are bound to the plugin's current `service_generation`. When this function
    /// fails after the token was minted the token is revoked before the error returns; when the
    /// caller's transaction fails later, the caller calls [`Plugins::unmint`].
    pub(crate) async fn mint_credentials(
        &self,
        cx: &Ctx,
        tx: &mut Tx,
        plugin_id: &str,
        permissions: &Permissions,
        projects: &[Uuid],
    ) -> Result<(ServiceCredentials, Uuid), PluginsError> {
        let tier = self.service_tier()?;
        let generation = repo::generation(tx, plugin_id)
            .await
            .map_err(sqlx_err)?
            .ok_or(PluginsError::NotFound)?;
        let spec = account_spec(plugin_id, permissions, projects);
        let account = tier.identity.create(cx, &spec).await?;
        let linked = async {
            let secret = new_signing_secret()?;
            let sealed = tier.vault.seal(plugin_id, &secret).await?;
            repo::insert_credential(
                tx,
                &CredentialWrite {
                    service_account_id: account.account_id,
                    plugin_id,
                    token_prefix: &account.token_prefix,
                    signing_secret_ref: Some(&sealed),
                    generation,
                    created_by: Some(cx.principal().user_id.as_uuid()),
                    project_ids: projects,
                },
            )
            .await
            .map_err(sqlx_err)?;
            // New credentials turn the webhook subscription back on (it may have been switched
            // off after 24 hours of failures, ADR-0006).
            repo::enable_subscription(tx, plugin_id)
                .await
                .map_err(sqlx_err)?;
            Ok::<String, PluginsError>(secret)
        }
        .await;
        match linked {
            Ok(secret) => Ok((
                ServiceCredentials {
                    token: account.token,
                    token_prefix: account.token_prefix,
                    signing_secret: secret,
                    expires_at: account.expires_at,
                },
                account.account_id,
            )),
            Err(e) => {
                self.unmint(cx, account.account_id).await;
                Err(e)
            }
        }
    }

    /// Revokes an account minted by [`mint_credentials`](Self::mint_credentials) whose
    /// transaction did not commit. Best effort: a failure is logged, and the token, which no row
    /// links to a plugin, reaches nothing it was not approved for.
    pub(crate) async fn unmint(&self, cx: &Ctx, account_id: Uuid) {
        if let Ok(tier) = self.service_tier()
            && let Err(e) = tier.identity.revoke(cx, account_id).await
        {
            tracing::error!(error = %e, "revoking an unlinked plugin token failed");
        }
    }

    /// Revokes the plugin's live token (identity first, then the link) and bumps the plugin's
    /// `service_generation`; queued deliveries are cancelled. Used by disable, remove, purge,
    /// rotation and an upgrade that widens. Returns whether a live credential existed. A plugin
    /// with no service tier configured has none to revoke.
    pub(crate) async fn revoke_credentials(
        &self,
        cx: &Ctx,
        tx: &mut Tx,
        plugin_id: &str,
    ) -> Result<bool, PluginsError> {
        let now = cx.now();
        let live = repo::live_credential(tx, plugin_id)
            .await
            .map_err(sqlx_err)?;
        if let Some(live) = &live {
            // The token stops working before the record of it does: a failure here leaves the
            // plugin as it was, never a revoked row with a working token.
            self.service_tier()?
                .identity
                .revoke(cx, live.service_account_id)
                .await?;
        }
        let accounts = repo::revoke_credentials(tx, plugin_id, now)
            .await
            .map_err(sqlx_err)?;
        repo::bump_generation(tx, plugin_id, now)
            .await
            .map_err(sqlx_err)?;
        repo::cancel_open_deliveries(tx, plugin_id, "cancelled", now)
            .await
            .map_err(sqlx_err)?;
        Ok(!accounts.is_empty())
    }
}

impl Plugins {
    /// The move's key probe (OV4f plan D5): opens one sealed webhook signing secret of
    /// `plugins.service_credential` through the vault, with the key the instance was built with.
    /// `Empty` when no credential holds a secret; `Failed` (naming the store, never a value) when
    /// there is one and the vault is missing or does not open it.
    ///
    /// # Errors
    /// A database failure.
    pub async fn probe_signing_secret(
        &self,
        cx: &Ctx,
    ) -> Result<wrapt_core::KeyProbe, PluginsError> {
        use wrapt_core::KeyProbe;
        const STORE: &str = "plugins.service_credential";
        let mut tx = self.begin(cx).await?;
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT plugin_id, signing_secret_ref FROM plugins.service_credential
             WHERE signing_secret_ref IS NOT NULL
             ORDER BY (revoked_at IS NULL) DESC, created_at, plugin_id LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| crate::error::db(&e))?;
        let Some((plugin_id, sealed)) = row else {
            return Ok(KeyProbe::Empty);
        };
        let Some(tier) = self.deps.service.as_ref() else {
            return Ok(KeyProbe::Failed(format!(
                "{STORE} has rows but the service tier has no vault"
            )));
        };
        Ok(match tier.vault.open(&plugin_id, &sealed).await {
            Ok(_) => KeyProbe::Ok,
            Err(PluginsError::Unavailable) => {
                KeyProbe::Failed(format!("{STORE} has rows but no key is configured"))
            }
            Err(_) => KeyProbe::Failed(format!("{STORE} cannot be opened with the configured key")),
        })
    }
}
