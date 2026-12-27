//! The jobs handler and entry (plan D11 "jobs"): a derived store, phase 2. Finished
//! rows that name the subject are deleted; pending and running ones are redacted in place.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_db::Db;
use wrapt_jobs::privacy;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseMode, EraseReport, ExpireReport,
    ExportBundle, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry, PrivacyError,
    PrivacyHandler, Retention, RetentionRule, SubjectIdentifiers,
};

use super::{Needles, add_done, authorize, failure, findings};

/// The module name of the entry.
pub(crate) const MODULE: &str = "jobs";

/// The registry entry: every table of the `jobs` schema.
pub(crate) fn entry(handler: Arc<JobsPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Derived)
        .category(CategoryUse::new(
            Category::Work,
            "Run background work and durable workflows (arguments, errors, workflow data)",
            LegalBasis::LegitimateInterest,
            &[
                "jobs.job",
                "jobs.workflow_run",
                "jobs.workflow_step",
                "jobs.workflow_signal",
            ],
        ))
        .not_personal(&[
            "jobs.queue",
            "jobs.rate_bucket",
            "jobs.reconcile",
            "jobs.schedule",
            "jobs.singleton",
        ])
        .rule(
            RetentionRule::new(
                "jobs.job",
                Category::Work,
                "finished jobs",
                Retention::Described("7 days (completed), 30 days (failed)"),
                Enforcement::ModuleJob("jobs.purge"),
            )
            .hold_exempt("not an entity"),
        )
        .rule(
            RetentionRule::new(
                "jobs.workflow_run",
                Category::Work,
                "finished workflow runs with their steps and signals",
                Retention::Days(30),
                Enforcement::ModuleJob("jobs.retention_logs"),
            )
            .hold_exempt("not an entity"),
        )
        .handler(handler)
}

/// The C15 handler over the jobs privacy functions.
pub(crate) struct JobsPrivacy {
    db: Db,
}

impl JobsPrivacy {
    pub(crate) fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl PrivacyHandler for JobsPrivacy {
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
        let done = privacy::erase(
            &self.db,
            &cx.ctx,
            &needles.patterns,
            &|t: &str| needles.text(t),
            &|v: &mut serde_json::Value| needles.json(v),
        )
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
        // `jobs.job` is a module job (`jobs.purge`).
        Ok(ExpireReport::new())
    }
}
