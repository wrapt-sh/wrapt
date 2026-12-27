//! The mail service's C15 privacy handler and registry entry (ADR-0019, plan D11 "mail").

use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_mail_api::{EmailError, EmailStatus, codes};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Retention, RetentionRule, SubjectIdentifiers,
};

use crate::{SCHEMA, purge, repo, service::system_ctx};

/// The module name of the entry.
pub const MODULE: &str = "mail";

/// The store the handler works on.
const STORE: &str = "mail.message";

/// The mail registry entry: every table of the `mail` schema, the message retention rule and the
/// handler.
///
/// Messages are kept for the retention period after they are final; the `mail.purge` job deletes
/// them (it also recovers stale sends), so the rule is a module job, and legal holds do not apply
/// because a message belongs to no entity.
#[must_use]
pub fn privacy_entry(handler: Arc<MailPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Contact,
            "Send outbound email to staff and external recipients, and prove what was sent",
            LegalBasis::LegitimateInterest,
            &[STORE],
        ))
        .rule(
            RetentionRule::new(
                "mail.message",
                Category::Contact,
                "final outbound messages (recipient, template and delivery status)",
                Retention::Days(90),
                Enforcement::ModuleJob("mail.purge"),
            )
            .hold_exempt("not an entity"),
        )
        .handler(handler)
}

/// The C15 handler of the mail service: recipient and requester relations, one transaction per
/// call.
#[derive(Clone)]
pub struct MailPrivacy {
    db: Db,
    clock: Arc<dyn Clock>,
}

fn emails(subject: &SubjectIdentifiers) -> Vec<String> {
    subject
        .emails
        .iter()
        .map(|email| email.to_lowercase())
        .collect()
}

fn unavailable(error: &EmailError) -> PrivacyError {
    PrivacyError::Unavailable(error.to_string())
}

fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

impl MailPrivacy {
    /// Construct the handler.
    #[must_use]
    pub fn new(db: Db, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        if !cx.ctx.principal().is_system() {
            return Err(PrivacyError::Forbidden);
        }
        Tx::begin(&self.db, SCHEMA, &system_ctx(self.clock.clone(), &cx.ctx))
            .await
            .map_err(|e| unavailable(&repo::database(e)))
    }
}

#[async_trait]
impl PrivacyHandler for MailPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let (recipient, requester): (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE lower(recipient) = ANY($1)), \
                    count(*) FILTER (WHERE requested_by_user_id = ANY($2)) \
             FROM mail.message",
        )
        .bind(emails(s))
        .bind(&s.user_ids)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| unavailable(&repo::database(e)))?;
        tx.commit()
            .await
            .map_err(|e| unavailable(&repo::database(e)))?;
        let mut out = Vec::new();
        for (relation, n) in [("recipient", recipient), ("requester", requester)] {
            if n > 0 {
                out.push(Finding {
                    store: STORE.to_owned(),
                    relation: relation.to_owned(),
                    count: count(n),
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
        #[derive(sqlx::FromRow)]
        struct Raw {
            id: Uuid,
            template: String,
            delivery: String,
            status: String,
            recipient: Option<String>,
            created_at: Timestamp,
            sent_at: Option<Timestamp>,
            failed_at: Option<Timestamp>,
        }
        let mut tx = self.begin(cx).await?;
        let rows: Vec<Raw> = sqlx::query_as(
            "SELECT id, template, delivery, status, CASE WHEN lower(recipient) = ANY($1) THEN recipient END AS recipient, created_at, sent_at, failed_at \
             FROM mail.message WHERE lower(recipient) = ANY($1) OR requested_by_user_id = ANY($2) ORDER BY created_at, id")
            .bind(emails(s)).bind(&s.user_ids).fetch_all(&mut *tx).await.map_err(|e| unavailable(&repo::database(e)))?;
        tx.commit()
            .await
            .map_err(|e| unavailable(&repo::database(e)))?;
        let mut bundle = ExportBundle::new(MODULE);
        if rows.is_empty() {
            return Ok(bundle);
        }
        let rows = rows
            .into_iter()
            .map(|row| {
                // Validate the closed lists so a corrupt row fails loudly.
                EmailStatus::parse(&row.status)
                    .ok_or_else(|| PrivacyError::Unavailable("database".to_owned()))?;
                let relation = if row.recipient.is_some() {
                    "recipient"
                } else {
                    "requester"
                };
                Ok(ExportRow {
                    acl: None,
                    data: json!({
                        "id": row.id,
                        "template": row.template,
                        "delivery": row.delivery,
                        "status": row.status,
                        "relation": relation,
                        "recipient": row.recipient,
                        "created_at": row.created_at,
                        "sent_at": row.sent_at,
                        "failed_at": row.failed_at,
                    }),
                })
            })
            .collect::<Result<Vec<_>, PrivacyError>>()?;
        bundle.sections.push(ExportSection {
            store: STORE.to_owned(),
            rows,
        });
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let addresses = emails(s);
        let now = self.clock.now();
        let mut report = EraseReport::new();
        let db = |e| unavailable(&repo::database(e));
        match mode {
            EraseMode::Delete => {
                let deleted =
                    sqlx::query("DELETE FROM mail.message WHERE lower(recipient) = ANY($1)")
                        .bind(&addresses)
                        .execute(&mut *tx)
                        .await
                        .map_err(db)?
                        .rows_affected();
                let pseudonymized = sqlx::query("UPDATE mail.message SET requested_by_kind = 'erased', requested_by_user_id = $2, updated_at = $3 WHERE requested_by_user_id = ANY($1)")
                    .bind(&s.user_ids).bind(Uuid::nil()).bind(now).execute(&mut *tx).await.map_err(db)?.rows_affected();
                report.add(STORE, EraseAction::Deleted, deleted);
                report.add(STORE, EraseAction::Pseudonymized, pseudonymized);
            }
            EraseMode::Pseudonymize => {
                let pseudonymized = sqlx::query(
                    "UPDATE mail.message SET \
                     recipient = CASE WHEN lower(recipient) = ANY($1) THEN 'erased+' || id::text || '@erased.invalid' ELSE recipient END, \
                     recipient_name = CASE WHEN lower(recipient) = ANY($1) THEN NULL ELSE recipient_name END, \
                     subject = CASE WHEN lower(recipient) = ANY($1) THEN NULL ELSE subject END, \
                     body_text = CASE WHEN lower(recipient) = ANY($1) THEN NULL ELSE body_text END, \
                     body_html = CASE WHEN lower(recipient) = ANY($1) THEN NULL ELSE body_html END, \
                     status = CASE WHEN lower(recipient) = ANY($1) AND finished_at IS NULL THEN 'failed' ELSE status END, \
                     last_error_code = CASE WHEN lower(recipient) = ANY($1) AND finished_at IS NULL THEN $5 ELSE last_error_code END, \
                     failed_at = CASE WHEN lower(recipient) = ANY($1) AND finished_at IS NULL THEN $3 ELSE failed_at END, \
                     finished_at = CASE WHEN lower(recipient) = ANY($1) AND finished_at IS NULL THEN $3 ELSE finished_at END, \
                     lease_until = CASE WHEN lower(recipient) = ANY($1) THEN NULL ELSE lease_until END, \
                     requested_by_kind = CASE WHEN requested_by_user_id = ANY($2) THEN 'erased' ELSE requested_by_kind END, \
                     requested_by_user_id = CASE WHEN requested_by_user_id = ANY($2) THEN $4 ELSE requested_by_user_id END, updated_at = $3 \
                     WHERE lower(recipient) = ANY($1) OR requested_by_user_id = ANY($2)")
                    .bind(&addresses).bind(&s.user_ids).bind(now).bind(Uuid::nil()).bind(codes::ERASED).execute(&mut *tx).await.map_err(db)?.rows_affected();
                report.add(STORE, EraseAction::Pseudonymized, pseudonymized);
            }
        }
        tx.commit()
            .await
            .map_err(|e| unavailable(&repo::database(e)))?;
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let mut report = ExpireReport::new();
        // `mail.message` is a module-job rule (`mail.purge`), so the sweeper carries no cutoff
        // for it; the arm exists for a deployment that moves the rule to the sweeper.
        if let Some(cutoff) = cutoffs.cutoff("mail.message") {
            let deleted = purge::expire_in(&mut tx, cutoff)
                .await
                .map_err(|e| unavailable(&e))?;
            report.add("mail.message", STORE, deleted);
        }
        tx.commit()
            .await
            .map_err(|e| unavailable(&repo::database(e)))?;
        Ok(report)
    }
}
