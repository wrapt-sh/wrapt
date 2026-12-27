//! The graph handler and entry (plan D11 "graph"): a derived store, phase 2. Titles are exported
//! by their modules, so the export is empty.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_db::Db;
use wrapt_graph::privacy;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, EraseMode, EraseReport, ExpireReport, ExportBundle, Finding,
    LegalBasis, Phase, PrivacyCtx, PrivacyEntry, PrivacyError, PrivacyHandler, SubjectIdentifiers,
};

use super::{Needles, add_done, authorize, failure, findings};

/// The module name of the entry.
pub(crate) const MODULE: &str = "graph";

/// The registry entry: every table of the `graph` schema.
pub(crate) fn entry(handler: Arc<GraphPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Derived)
        .category(CategoryUse::new(
            Category::Work,
            "Give every entity a key, a title, links and mentions",
            LegalBasis::LegitimateInterest,
            &[
                "graph.entity",
                "graph.alias",
                "graph.link",
                "graph.user_mention",
            ],
        ))
        .not_personal(&["graph.prefix", "graph.link_kind", "graph.child_counter"])
        .handler(handler)
}

/// The C15 handler over the graph privacy functions.
pub(crate) struct GraphPrivacy {
    db: Db,
}

impl GraphPrivacy {
    pub(crate) fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl PrivacyHandler for GraphPrivacy {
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
        let found = privacy::find(&self.db, &cx.ctx, &needles.patterns, &s.user_ids)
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
        let done = privacy::erase(&self.db, &cx.ctx, &needles.patterns, &|t: &str| {
            needles.text(t)
        })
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
        Ok(ExpireReport::new())
    }
}
