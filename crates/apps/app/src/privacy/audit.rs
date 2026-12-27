//! The audit handler and entry (plan D11 "audit"): a source store whose writes run on the `ddl`
//! pool as `harness_migrator`, because the audit schema is append-only for its own role.

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::PgPool;
use wrapt_db::Db;
use wrapt_events::audit_privacy;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry, PrivacyError,
    PrivacyHandler, Retention, RetentionRule, SubjectIdentifiers,
};

use super::{add_done, authorize, bundle, failure, findings};

/// The module name of the entry.
pub(crate) const MODULE: &str = "audit";

const KEEP_REASON: &str = "audit entries keep staff ids under legitimate interest (ADR-0019 §2)";

/// The registry entry: every table of the `audit` schema.
pub(crate) fn entry(handler: Arc<AuditPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Staff,
            "Keep a tamper-evident record of who did what (content-free details)",
            LegalBasis::LegitimateInterest,
            &["audit.entry", "audit.agent_call"],
        ))
        .not_personal(&["audit.processed_event"])
        .rule(
            RetentionRule::new(
                "audit.network",
                Category::Staff,
                "IP address and user agent on audit entries and agent calls",
                Retention::Days(90),
                Enforcement::Sweeper,
            )
            .hold_exempt("not an entity"),
        )
        .rule(
            RetentionRule::new(
                "audit.entry",
                Category::Staff,
                "audit entries and agent calls (staff ids, actions, outcomes)",
                Retention::Years(2),
                Enforcement::Pending("S3 Object Lock archive, production track"),
            )
            .hold_exempt("not an entity"),
        )
        .handler(handler)
}

/// The C15 handler over the audit privacy functions.
pub(crate) struct AuditPrivacy {
    db: Db,
    ddl: PgPool,
}

impl AuditPrivacy {
    pub(crate) fn new(db: Db, ddl: PgPool) -> Self {
        Self { db, ddl }
    }
}

#[async_trait]
impl PrivacyHandler for AuditPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        authorize(cx)?;
        let found = audit_privacy::find(&self.db, &cx.ctx, &s.user_ids)
            .await
            .map_err(failure)?;
        Ok(findings(found))
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        authorize(cx)?;
        let sections = audit_privacy::export(&self.db, &cx.ctx, &s.user_ids)
            .await
            .map_err(failure)?;
        Ok(bundle(MODULE, sections))
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        authorize(cx)?;
        let kept = audit_privacy::find(&self.db, &cx.ctx, &s.user_ids)
            .await
            .map_err(failure)?;
        let done = audit_privacy::erase_network(&self.ddl, &s.user_ids)
            .await
            .map_err(failure)?;
        let mut report = EraseReport::new();
        add_done(&mut report, done);
        for f in kept {
            report.add(
                f.store,
                EraseAction::Retained {
                    reason: KEEP_REASON.to_owned(),
                },
                f.count,
            );
        }
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        let mut report = ExpireReport::new();
        if let Some(before) = cutoffs.cutoff("audit.network") {
            let (entries, calls) = audit_privacy::trim_network(&self.ddl, before)
                .await
                .map_err(failure)?;
            report.add("audit.network", "audit.entry", entries);
            report.add("audit.network", "audit.agent_call", calls);
        }
        Ok(report)
    }
}
