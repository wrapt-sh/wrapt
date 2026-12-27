//! The integrations service's C15 privacy handler and registry entry (D24, ADR-0019, plan D11
//! "integrations").
//!
//! The subject is a Wrapt user. User connections are *owned* by their user; org connections
//! are *created by* a user. Webhook payloads hold provider logins, not Wrapt user ids; they
//! are only expired (30 days). Credentials are secrets: never exported, and removed with their
//! connection.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Retention, RetentionRule, SubjectIdentifiers,
};

use crate::error::CoreError;
use crate::service::Integrations;
use crate::{DELIVERY_RETENTION_DAYS, INACTIVE_RETENTION_DAYS, SCHEMA};

/// The module name of the entry.
pub const MODULE: &str = "integrations";

const CONNECTION: &str = "integrations.connection";

/// The integrations registry entry: every table of the `integrations` schema, the two purge
/// rules (run by the sweeper) and the handler.
#[must_use]
pub fn privacy_entry(handler: Arc<IntegrationsPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Staff,
            "Connect staff and the organisation to external providers: owner, creator and the account's display name",
            LegalBasis::LegitimateInterest,
            &[CONNECTION],
        ))
        .category(CategoryUse::new(
            Category::Secrets,
            "Call provider APIs and verify webhooks: envelope-encrypted, write-only credentials",
            LegalBasis::LegitimateInterest,
            &["integrations.credential"],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Process and replay provider webhooks; payloads name provider logins",
            LegalBasis::LegitimateInterest,
            &["integrations.webhook_delivery"],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Complete an OAuth consent a person started: who started it and the sealed PKCE verifier, for ten minutes",
            LegalBasis::LegitimateInterest,
            &["integrations.oauth_state"],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Prove an outbound action (a mail sent from a person's own Gmail) ran: provider message and thread ids only, no address, subject or body; deleted with the connection",
            LegalBasis::LegitimateInterest,
            &["integrations.action_receipt"],
        ))
        .category(CategoryUse::new(
            Category::Secrets,
            "Revoke the short-lived provider tokens issued to threads: the sealed token while it can be revoked, then the thread key, installation, repositories, permissions and revocation state",
            LegalBasis::LegitimateInterest,
            &["integrations.issued_token"],
        ))
        .not_personal(&["integrations.sync_cursor", "integrations.provider_state"])
        .rule(RetentionRule::new(
            "integrations.webhook_delivery",
            Category::Staff,
            "received webhook deliveries (headers and payload)",
            Retention::Days(u32::try_from(DELIVERY_RETENTION_DAYS).unwrap_or(u32::MAX)),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            "integrations.inactive_credential",
            Category::Secrets,
            "credential versions after their deactivation",
            Retention::Days(u32::try_from(INACTIVE_RETENTION_DAYS).unwrap_or(u32::MAX)),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            "integrations.oauth_state",
            Category::Staff,
            "OAuth consents never completed, after their ten-minute expiry",
            Retention::Hours(1),
            Enforcement::Sweeper,
        ))
        .rule(
            RetentionRule::new(
                "integrations.issued_token",
                Category::Secrets,
                "issued-token records after the token expired",
                Retention::Days(365),
                Enforcement::Sweeper,
            )
            .hold_exempt(
                "security bookkeeping that references no entity (a thread key, an installation and repository names); every mint and revocation is also an audit entry, which is kept for two years",
            ),
        )
        .handler(handler)
}

/// The privacy operations of the integrations service.
#[derive(Clone)]
pub struct IntegrationsPrivacy {
    svc: Integrations,
}

impl std::fmt::Debug for IntegrationsPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IntegrationsPrivacy")
            .finish_non_exhaustive()
    }
}

#[derive(FromRow)]
struct Raw {
    id: Uuid,
    provider: String,
    scope_kind: String,
    display_name: String,
    status: String,
    owned: bool,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl IntegrationsPrivacy {
    /// The handler over a built service.
    #[must_use]
    pub fn new(svc: Integrations) -> Self {
        Self { svc }
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        if !cx.ctx.principal().is_system() {
            return Err(PrivacyError::Forbidden);
        }
        Tx::begin(self.svc.db(), SCHEMA, &self.svc.system_cx())
            .await
            .map_err(|e| unavailable(&CoreError::from(e)))
    }
}

fn unavailable(error: &CoreError) -> PrivacyError {
    PrivacyError::Unavailable(error.to_string())
}

fn db(error: impl Into<CoreError>) -> PrivacyError {
    unavailable(&error.into())
}

#[async_trait]
impl PrivacyHandler for IntegrationsPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let (owned, created): (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE owner_user_id = ANY($1)), \
             count(*) FILTER (WHERE scope_kind = 'org' AND created_by = ANY($1)) \
             FROM integrations.connection",
        )
        .bind(&s.user_ids)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        tx.rollback().await.map_err(db)?;
        let mut out = Vec::new();
        for (relation, n) in [("owner", owned), ("created_by", created)] {
            if n > 0 {
                out.push(Finding {
                    store: CONNECTION.to_owned(),
                    relation: relation.to_owned(),
                    count: u64::try_from(n).unwrap_or(0),
                });
            }
        }
        Ok(out)
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let rows: Vec<Raw> = sqlx::query_as(
            "SELECT id, provider, scope_kind, \
             CASE WHEN provider IN ('runner_secret', 'mail_secret') THEN '' ELSE display_name END AS display_name, \
             status, \
             COALESCE(owner_user_id = ANY($1), false) AS owned, created_at, updated_at \
             FROM integrations.connection \
             WHERE owner_user_id = ANY($1) OR (scope_kind = 'org' AND created_by = ANY($1)) \
             ORDER BY created_at, id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        tx.rollback().await.map_err(db)?;
        let mut bundle = ExportBundle::new(MODULE);
        if rows.is_empty() {
            return Ok(bundle);
        }
        // Content-free metadata: never a credential, ciphertext, key reference, webhook token
        // or provider metadata.
        let rows = rows
            .into_iter()
            .map(|r| ExportRow {
                acl: None,
                data: json!({
                    "id": r.id,
                    "provider": r.provider,
                    "scope_kind": r.scope_kind,
                    "display_name": r.display_name,
                    "status": r.status,
                    "relation": if r.owned { "owner" } else { "created_by" },
                    "created_at": r.created_at,
                    "updated_at": r.updated_at,
                }),
            })
            .collect();
        bundle.sections.push(ExportSection {
            store: CONNECTION.to_owned(),
            rows,
        });
        Ok(bundle)
    }

    /// Disconnects and deletes the subject's user connections, and pseudonymizes `created_by`
    /// on the org connections they created. Both modes behave the same: a connection is the
    /// subject's own record or a shared record with an id reference.
    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        let system = self.svc.system_cx();
        let owned: Vec<Uuid> = {
            let mut tx = self.begin(cx).await?;
            let ids = sqlx::query_scalar(
                "SELECT id FROM integrations.connection WHERE owner_user_id = ANY($1)",
            )
            .bind(&s.user_ids)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
            tx.rollback().await.map_err(db)?;
            ids
        };
        // Revoke first: events and deactivated credentials, as for any disconnect.
        for id in owned {
            match self
                .svc
                .disconnect_inner(&system, ConnectionId::from_uuid(id))
                .await
            {
                Ok(()) | Err(CoreError::NotFound) => {}
                Err(other) => return Err(unavailable(&other)),
            }
        }
        let mut tx = self.begin(cx).await?;
        let deleted =
            sqlx::query("DELETE FROM integrations.connection WHERE owner_user_id = ANY($1)")
                .bind(&s.user_ids)
                .execute(&mut *tx)
                .await
                .map_err(db)?
                .rows_affected();
        let pseudonymized = sqlx::query(
            "UPDATE integrations.connection SET created_by = $2, updated_at = $3 \
             WHERE created_by = ANY($1)",
        )
        .bind(&s.user_ids)
        .bind(Uuid::nil())
        .bind(self.svc.clock().now())
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        let oauth_states =
            sqlx::query("DELETE FROM integrations.oauth_state WHERE user_id = ANY($1)")
                .bind(&s.user_ids)
                .execute(&mut *tx)
                .await
                .map_err(db)?
                .rows_affected();
        tx.commit().await.map_err(db)?;
        let mut report = EraseReport::new();
        report.add(CONNECTION, EraseAction::Deleted, deleted);
        report.add(CONNECTION, EraseAction::Pseudonymized, pseudonymized);
        report.add(
            "integrations.oauth_state",
            EraseAction::Deleted,
            oauth_states,
        );
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        if !cx.ctx.principal().is_system() {
            return Err(PrivacyError::Forbidden);
        }
        let deliveries = cutoffs.cutoff("integrations.webhook_delivery");
        let credentials = cutoffs.cutoff("integrations.inactive_credential");
        let oauth_states = cutoffs.cutoff("integrations.oauth_state");
        let done = self
            .svc
            .purge_before(deliveries, credentials, oauth_states)
            .await
            .map_err(|e| unavailable(&e))?;
        let issued_tokens = cutoffs.cutoff("integrations.issued_token");
        let issued_deleted = match issued_tokens {
            Some(before) => self
                .svc
                .delete_final_issued_tokens(before)
                .await
                .map_err(|e| unavailable(&e))?,
            None => 0,
        };
        let mut report = ExpireReport::new();
        if issued_tokens.is_some() {
            report.add(
                "integrations.issued_token",
                "integrations.issued_token",
                issued_deleted,
            );
        }
        if deliveries.is_some() {
            report.add(
                "integrations.webhook_delivery",
                "integrations.webhook_delivery",
                done.deliveries,
            );
        }
        if credentials.is_some() {
            report.add(
                "integrations.inactive_credential",
                "integrations.credential",
                done.credentials,
            );
        }
        if oauth_states.is_some() {
            report.add(
                "integrations.oauth_state",
                "integrations.oauth_state",
                done.oauth_states,
            );
        }
        Ok(report)
    }
}
