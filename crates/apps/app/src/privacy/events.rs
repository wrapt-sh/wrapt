//! The events handler and entry (plan D11 "events"): a derived store, phase 2.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_db::Db;
use wrapt_events::privacy;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseMode, EraseReport, ExpireReport,
    ExportBundle, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry, PrivacyError,
    PrivacyHandler, Retention, RetentionRule, SubjectIdentifiers,
};

use super::{Needles, add_done, authorize, bundle, failure, findings};

/// The module name of the entry.
pub(crate) const MODULE: &str = "events";

/// The registry entry: every table of the `events` schema.
pub(crate) fn entry(handler: Arc<EventsPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Derived)
        .category(CategoryUse::new(
            Category::Staff,
            "Show the company's activity feed",
            LegalBasis::LegitimateInterest,
            &["events.activity"],
        ))
        .category(CategoryUse::new(
            Category::Work,
            "Carry domain events to their consumers",
            LegalBasis::LegitimateInterest,
            &["events.outbox", "events.dead_letter", "events.consumer"],
        ))
        .not_personal(&[
            "events.processed_event",
            "events.activity_purged",
            "events.consumer_gap",
        ])
        .rule(
            RetentionRule::new(
                "events.outbox",
                Category::Work,
                "outbox events (payloads and facets)",
                Retention::Described("4 to 5 weeks"),
                Enforcement::ModuleJob("events.partitions"),
            )
            .hold_exempt("transient change feed"),
        )
        .rule(
            RetentionRule::new(
                "events.dead_letter",
                Category::Work,
                "resolved dead letters (the consumer, the event id and the error text)",
                Retention::Days(90),
                Enforcement::ModuleJob("events.retention_logs"),
            )
            .hold_exempt("not an entity"),
        )
        .rule(RetentionRule::new(
            "events.activity",
            Category::Staff,
            "activity feed entries (summaries and data)",
            Retention::Indefinite,
            Enforcement::Pending("ADR-0006 sets no retention; owner and legal to decide"),
        ))
        .handler(handler)
}

/// The C15 handler over the events privacy functions.
pub(crate) struct EventsPrivacy {
    db: Db,
}

impl EventsPrivacy {
    pub(crate) fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl PrivacyHandler for EventsPrivacy {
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
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        authorize(cx)?;
        let sections = privacy::export(&self.db, &cx.ctx, &s.user_ids)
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
        // Free text a person wrote about themselves is removed whole, not only where it names them.
        let wiped = privacy::erase_free_text(
            &self.db,
            &cx.ctx,
            &[privacy::FreeText {
                event_type: "crm.person.touch_recorded",
                subject_field: "person",
                marker: wrapt_privacy_api::REPLACEMENT,
                fields: &["self_reported"],
            }],
        )
        .await
        .map_err(failure)?;
        let mut report = EraseReport::new();
        add_done(&mut report, done);
        add_done(&mut report, wiped);
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        _cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        // `events.outbox` is a module job (`events.partitions`); activity has no retention.
        Ok(ExpireReport::new())
    }
}
