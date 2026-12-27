//! Mail secrets (OS6j D2, ADR-0120): the SMTP password of the instance mail settings.
//!
//! One connection per immutable reference: provider `mail_secret`, scope `org`, external account
//! `smtp_password/<reference>`, one credential of kind `mail_secret` sealed like every other
//! credential. A reference is never overwritten: a change of password makes a new reference and
//! the owner deletes the old one. Set and delete write `Security` audit rows (the reference only),
//! open a `SensitiveRead` row; none holds a value or an address. The provider is hidden from
//! every connection listing and read (`connections::visible`).

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome};
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::sdk::CredentialKind;
use wrapt_integrations_api::{
    IntegrationsError, MAIL_SECRET_MAX_BYTES, MailSecretValue, MailSecrets,
    valid_mail_secret_reference,
};

use crate::SCHEMA;
use crate::credentials::PutOptions;
use crate::error::{CoreError, CoreResult};
use crate::events::connection_subject;
use crate::runner_secrets::{invalid, require_admin};
use crate::service::Integrations;

/// The provider id of the connections that hold mail secrets.
pub const PROVIDER: &str = "mail_secret";

fn account(reference: &str) -> String {
    format!("smtp_password/{reference}")
}

fn check_reference(reference: &str) -> Result<(), IntegrationsError> {
    if valid_mail_secret_reference(reference) {
        Ok(())
    } else {
        Err(invalid(
            "/reference",
            "invalid",
            "a reference is 8 to 64 lowercase hex digits and dashes",
        ))
    }
}

impl Integrations {
    async fn mail_secret_id(tx: &mut Tx, reference: &str, lock: bool) -> CoreResult<Option<Uuid>> {
        let sql = if lock {
            "SELECT id FROM integrations.connection WHERE provider = $1 AND scope_kind = 'org' \
             AND external_account_id = $2 FOR NO KEY UPDATE"
        } else {
            "SELECT id FROM integrations.connection WHERE provider = $1 AND scope_kind = 'org' \
             AND external_account_id = $2"
        };
        Ok(sqlx::query_scalar(sql)
            .bind(PROVIDER)
            .bind(account(reference))
            .fetch_optional(&mut **tx)
            .await?)
    }
}

#[async_trait]
impl MailSecrets for Integrations {
    async fn set(
        &self,
        cx: &Ctx,
        reference: &str,
        value: SecretString,
    ) -> Result<(), IntegrationsError> {
        require_admin(cx)?;
        check_reference(reference)?;
        let len = value.expose_secret().len();
        if len == 0 || len > MAIL_SECRET_MAX_BYTES {
            return Err(invalid(
                "/value",
                "invalid",
                "a secret value is not empty and at most 4 KiB",
            ));
        }
        if !self.0.credentials.is_configured() {
            return Err(IntegrationsError::KeyMissing);
        }
        let now = self.0.clock.now();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;
        let id = Uuid::now_v7();
        let label = account(reference);
        // A reference is immutable: the insert is refused when it exists (no overwrite).
        let inserted = sqlx::query(
            "INSERT INTO integrations.connection (id, provider, scope_kind, owner_user_id, \
             external_account_id, display_name, granted_scopes, status, config, metadata, \
             webhook_token, created_by, created_at, updated_at) \
             VALUES ($1, $2, 'org', NULL, $3, $3, '{}', 'active', '{}', '{}', NULL, $4, $5, $5) \
             ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(PROVIDER)
        .bind(&label)
        .bind(cx.actor().user_id().as_uuid())
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(CoreError::from)?
        .rows_affected();
        if inserted == 0 {
            tx.rollback().await.map_err(CoreError::from)?;
            return Err(invalid(
                "/reference",
                "exists",
                "a reference is never overwritten; use a new one",
            ));
        }
        self.0
            .credentials
            .put_secret(
                &mut tx,
                ConnectionId::from_uuid(id),
                CredentialKind::MailSecret,
                &value,
                PutOptions::default(),
            )
            .await?;
        let draft = AuditDraft::new(
            AuditCategory::Security,
            "integrations.mail_secret_set",
            AuditOutcome::Success,
        )
        .details(json!({"reference": reference}))
        .subject(connection_subject(id)?.reference, id);
        Self::record(&mut tx, cx, draft).await?;
        tx.commit().await.map_err(CoreError::from)?;
        Ok(())
    }

    async fn delete(&self, cx: &Ctx, reference: &str) -> Result<bool, IntegrationsError> {
        require_admin(cx)?;
        check_reference(reference)?;
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;
        let Some(id) = Self::mail_secret_id(&mut tx, reference, true).await? else {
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
            "integrations.mail_secret_delete",
            AuditOutcome::Success,
        )
        .details(json!({"reference": reference}))
        .subject(connection_subject(id)?.reference, id);
        Self::record(&mut tx, cx, draft).await?;
        tx.commit().await.map_err(CoreError::from)?;
        Ok(true)
    }

    async fn exists(&self, cx: &Ctx, reference: &str) -> Result<bool, IntegrationsError> {
        require_admin(cx)?;
        check_reference(reference)?;
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;
        let id = Self::mail_secret_id(&mut tx, reference, false).await?;
        tx.rollback().await.map_err(CoreError::from)?;
        Ok(id.is_some())
    }

    async fn open(
        &self,
        cx: &Ctx,
        reference: &str,
    ) -> Result<Option<MailSecretValue>, IntegrationsError> {
        if !matches!(
            cx.principal().kind,
            PrincipalKind::System | PrincipalKind::ServiceAccount
        ) {
            return Err(IntegrationsError::Forbidden);
        }
        check_reference(reference)?;
        let caller = cx.principal().user_id.as_uuid();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;
        let id = Self::mail_secret_id(&mut tx, reference, false).await?;
        let secret = match id {
            Some(id) => {
                self.0
                    .credentials
                    .newest_active(
                        &mut tx,
                        ConnectionId::from_uuid(id),
                        CredentialKind::MailSecret,
                        "mail_secret_open",
                    )
                    .await?
            }
            None => None,
        };
        tracing::info!(
            target: "wrapt_integrations::audit",
            reference,
            caller = %caller,
            found = secret.is_some(),
            "mail secret opened"
        );
        let mut draft = AuditDraft::new(
            AuditCategory::SensitiveRead,
            "integrations.mail_secret_open",
            AuditOutcome::Success,
        )
        .details(json!({
            "reference": reference,
            "caller": caller.to_string(),
            "found": secret.is_some(),
        }));
        if let Some(id) = id {
            draft = draft.subject(connection_subject(id)?.reference, id);
        }
        Self::record(&mut tx, cx, draft).await?;
        tx.commit().await.map_err(CoreError::from)?;
        Ok(secret.map(|s| MailSecretValue::new(s.secret)))
    }
}
