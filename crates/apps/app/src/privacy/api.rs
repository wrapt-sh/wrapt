//! The `api` handler and entry (plan D11 "api"): stored idempotent responses, a derived store,
//! phase 2.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_db::Db;
use wrapt_http::idempotency::privacy;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseMode, EraseReport, ExpireReport,
    ExportBundle, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry, PrivacyError,
    PrivacyHandler, Retention, RetentionRule, SubjectIdentifiers,
};

use super::{Needles, add_done, authorize, failure, findings};

/// The module name of the entry.
pub(crate) const MODULE: &str = "api";

/// The registry entry: every table of the `api` schema.
pub(crate) fn entry(handler: Arc<ApiPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Derived)
        .category(CategoryUse::new(
            Category::Work,
            "Replay an idempotent request's stored response",
            LegalBasis::LegitimateInterest,
            &["api.idempotency"],
        ))
        .rule(
            RetentionRule::new(
                "api.idempotency",
                Category::Work,
                "stored responses of idempotent requests",
                Retention::Hours(24),
                Enforcement::ModuleJob("http.idempotency.purge"),
            )
            .hold_exempt("request ledger"),
        )
        .handler(handler)
}

/// The C15 handler over the idempotency privacy functions.
pub(crate) struct ApiPrivacy {
    db: Db,
}

impl ApiPrivacy {
    pub(crate) fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl PrivacyHandler for ApiPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        authorize(cx)?;
        let needles = Needles::new(s)?;
        let found = privacy::find(&self.db, &cx.ctx, &needles.patterns)
            .await
            .map_err(failure)?;
        Ok(findings(found))
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        _s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        authorize(cx)?;
        Ok(ExportBundle::new(MODULE))
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        authorize(cx)?;
        let needles = Needles::new(s)?;
        let done = privacy::erase(&self.db, &cx.ctx, &needles.patterns)
            .await
            .map_err(failure)?;
        let mut report = EraseReport::new();
        add_done(&mut report, done);
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        _cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        // `api.idempotency` is a module job (`http.idempotency.purge`).
        Ok(ExpireReport::new())
    }
}
