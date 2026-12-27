//! Runner secrets (OS4b-4, ADR-0117): the secrets a runner profile names with `store:NAME`.
//!
//! One connection per `(profile, name)`: provider `runner_secret`, scope `org`, external account
//! `<profile>/<name>`, one credential of kind `runner_secret` sealed like every other credential.
//! Setting writes a `Security` audit row, opening a `SensitiveRead` row; neither holds a value.
//! The provider is not an integration a person connects, so it is hidden from every connection
//! listing and read (`connections::visible`).

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::{Ctx, FieldError};
use wrapt_db::Tx;
use wrapt_events::audit;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome};
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::sdk::CredentialKind;
use wrapt_integrations_api::{
    IntegrationsError, RUNNER_SECRET_MAX_BYTES, RunnerSecretValue, RunnerSecrets,
    valid_runner_profile_name, valid_runner_secret_name,
};

use crate::SCHEMA;
use crate::connections::human;
use crate::credentials::PutOptions;
use crate::error::{CoreError, CoreResult};
use crate::events::connection_subject;
use crate::service::Integrations;

/// The provider id of the connections that hold runner secrets.
pub const PROVIDER: &str = "runner_secret";

fn account(profile: &str, name: &str) -> String {
    format!("{profile}/{name}")
}

pub(crate) fn invalid(pointer: &str, code: &str, message: &str) -> IntegrationsError {
    IntegrationsError::InvalidConfig(vec![FieldError::new(pointer, code, message)])
}

fn check_profile(profile: &str) -> Result<(), IntegrationsError> {
    if valid_runner_profile_name(profile) {
        Ok(())
    } else {
        Err(invalid(
            "/profile",
            "invalid",
            "a profile name has 1 to 64 lowercase letters, digits and dashes",
        ))
    }
}

fn check_name(name: &str) -> Result<(), IntegrationsError> {
    if valid_runner_secret_name(name) {
        Ok(())
    } else {
        Err(invalid(
            "/name",
            "invalid",
            "a secret name is a lowercase slug of 1 to 64 characters",
        ))
    }
}

/// A human administrator (or the platform itself): never an agent, a service account or a guest.
pub(crate) fn require_admin(cx: &Ctx) -> Result<(), IntegrationsError> {
    let viewer = human(cx)?;
    let kind = cx.principal().kind;
    if !viewer.admin
        || !matches!(
            kind,
            PrincipalKind::Session | PrincipalKind::Pat | PrincipalKind::System
        )
    {
        return Err(IntegrationsError::Forbidden);
    }
    Ok(())
}

impl Integrations {
    async fn runner_secret_id(
        tx: &mut Tx,
        profile: &str,
        name: &str,
        lock: bool,
    ) -> CoreResult<Option<Uuid>> {
        let sql = if lock {
            "SELECT id FROM integrations.connection WHERE provider = $1 AND scope_kind = 'org' \
             AND external_account_id = $2 FOR NO KEY UPDATE"
        } else {
            "SELECT id FROM integrations.connection WHERE provider = $1 AND scope_kind = 'org' \
             AND external_account_id = $2"
        };
        Ok(sqlx::query_scalar(sql)
            .bind(PROVIDER)
            .bind(account(profile, name))
            .fetch_optional(&mut **tx)
            .await?)
    }

    pub(crate) async fn record(tx: &mut Tx, cx: &Ctx, mut draft: AuditDraft) -> CoreResult<()> {
        draft.request_id = Some(cx.request_id());
        audit::record(tx, draft)
            .await
            .map_err(|e| CoreError::Invariant(format!("audit: {e}")))?;
        Ok(())
    }

    async fn set_runner_secret(
        &self,
        cx: &Ctx,
        profile: &str,
        name: &str,
        value: &SecretString,
    ) -> CoreResult<()> {
        let now = self.0.clock.now();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        let mut id = Self::runner_secret_id(&mut tx, profile, name, true).await?;
        if id.is_none() {
            let label = account(profile, name);
            sqlx::query(
                "INSERT INTO integrations.connection (id, provider, scope_kind, owner_user_id, \
                 external_account_id, display_name, granted_scopes, status, config, metadata, \
                 webhook_token, created_by, created_at, updated_at) \
                 VALUES ($1, $2, 'org', NULL, $3, $3, '{}', 'active', '{}', '{}', NULL, $4, $5, $5) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(Uuid::now_v7())
            .bind(PROVIDER)
            .bind(&label)
            .bind(cx.actor().user_id().as_uuid())
            .bind(now)
            .execute(&mut *tx)
            .await?;
            id = Self::runner_secret_id(&mut tx, profile, name, true).await?;
        }
        let id = id.ok_or(CoreError::NotFound)?;
        self.0
            .credentials
            .put_secret(
                &mut tx,
                ConnectionId::from_uuid(id),
                CredentialKind::RunnerSecret,
                value,
                PutOptions::default(),
            )
            .await?;
        sqlx::query("UPDATE integrations.connection SET updated_at = $2 WHERE id = $1")
            .bind(id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        let mut draft = AuditDraft::new(
            AuditCategory::Security,
            "integrations.runner_secret_set",
            AuditOutcome::Success,
        )
        .details(json!({"profile": profile, "name": name}));
        draft = draft.subject(connection_subject(id)?.reference, id);
        Self::record(&mut tx, cx, draft).await?;
        tx.commit().await?;
        Ok(())
    }
}

#[async_trait]
impl RunnerSecrets for Integrations {
    async fn set(
        &self,
        cx: &Ctx,
        profile: &str,
        name: &str,
        value: SecretString,
    ) -> Result<(), IntegrationsError> {
        require_admin(cx)?;
        check_profile(profile)?;
        check_name(name)?;
        let len = value.expose_secret().len();
        if len == 0 || len > RUNNER_SECRET_MAX_BYTES {
            return Err(invalid(
                "/value",
                "invalid",
                "a secret value is not empty and at most 64 KiB",
            ));
        }
        if !self.0.credentials.is_configured() {
            return Err(IntegrationsError::KeyMissing);
        }
        Ok(self.set_runner_secret(cx, profile, name, &value).await?)
    }

    async fn delete(&self, cx: &Ctx, profile: &str, name: &str) -> Result<bool, IntegrationsError> {
        require_admin(cx)?;
        check_profile(profile)?;
        check_name(name)?;
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;
        let Some(id) = Self::runner_secret_id(&mut tx, profile, name, true).await? else {
            tx.rollback().await.map_err(CoreError::from)?;
            return Ok(false);
        };
        // The credentials go with the connection (ON DELETE CASCADE).
        sqlx::query("DELETE FROM integrations.connection WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(CoreError::from)?;
        let draft = AuditDraft::new(
            AuditCategory::Security,
            "integrations.runner_secret_delete",
            AuditOutcome::Success,
        )
        .details(json!({"profile": profile, "name": name}))
        .subject(connection_subject(id)?.reference, id);
        Self::record(&mut tx, cx, draft).await?;
        tx.commit().await.map_err(CoreError::from)?;
        Ok(true)
    }

    async fn names(&self, cx: &Ctx, profile: &str) -> Result<Vec<String>, IntegrationsError> {
        require_admin(cx)?;
        check_profile(profile)?;
        let prefix = format!("{profile}/");
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;
        let accounts: Vec<String> = sqlx::query_scalar(
            "SELECT external_account_id FROM integrations.connection \
             WHERE provider = $1 AND scope_kind = 'org' \
             AND left(external_account_id, length($2)) = $2 ORDER BY external_account_id",
        )
        .bind(PROVIDER)
        .bind(&prefix)
        .fetch_all(&mut *tx)
        .await
        .map_err(CoreError::from)?;
        tx.rollback().await.map_err(CoreError::from)?;
        let mut names: Vec<String> = accounts
            .iter()
            .filter_map(|a| a.strip_prefix(&prefix).map(str::to_owned))
            .collect();
        names.sort();
        Ok(names)
    }

    async fn open(
        &self,
        cx: &Ctx,
        profile: &str,
        name: &str,
    ) -> Result<Option<RunnerSecretValue>, IntegrationsError> {
        if !matches!(
            cx.principal().kind,
            PrincipalKind::System | PrincipalKind::ServiceAccount
        ) {
            return Err(IntegrationsError::Forbidden);
        }
        check_profile(profile)?;
        check_name(name)?;
        let caller = cx.principal().user_id.as_uuid();
        // A service account's principal is the system user for every account, so the account
        // is named by the actor (`service_account:<name>`), and the audit details carry the name.
        let account = match cx.actor() {
            wrapt_core::Actor::Integration { integration, .. } => integration
                .strip_prefix("service_account:")
                .map(str::to_owned),
            _ => None,
        };
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;
        let id = Self::runner_secret_id(&mut tx, profile, name, false).await?;
        let secret = match id {
            Some(id) => {
                self.0
                    .credentials
                    .newest_active(
                        &mut tx,
                        ConnectionId::from_uuid(id),
                        CredentialKind::RunnerSecret,
                        "runner_secret_open",
                    )
                    .await?
            }
            None => None,
        };
        tracing::info!(
            target: "wrapt_integrations::audit",
            profile,
            name,
            caller = %caller,
            account = account.as_deref().unwrap_or(""),
            found = secret.is_some(),
            "runner secret opened"
        );
        let mut details = json!({
            "profile": profile,
            "name": name,
            "caller": caller.to_string(),
            "found": secret.is_some(),
        });
        if let (Some(account), Some(map)) = (&account, details.as_object_mut()) {
            map.insert("account".to_owned(), json!(account));
        }
        let mut draft = AuditDraft::new(
            AuditCategory::SensitiveRead,
            "integrations.runner_secret_open",
            AuditOutcome::Success,
        )
        .details(details);
        if let Some(id) = id {
            draft = draft.subject(connection_subject(id)?.reference, id);
        }
        Self::record(&mut tx, cx, draft).await?;
        tx.commit().await.map_err(CoreError::from)?;
        Ok(secret.map(|s| RunnerSecretValue::new(s.secret)))
    }
}
