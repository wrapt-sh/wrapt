//! The registry: build refusals, categories, retention cutoffs, the RoPA.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Timestamp;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseMode, EraseReport, ExpireReport,
    ExportBundle, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry, PrivacyError,
    PrivacyHandler, PrivacyRegistry, Retention, RetentionRule, RopaActivity, RopaActivityState,
    SubjectIdentifiers,
};

struct Fake(&'static str);

#[async_trait]
impl PrivacyHandler for Fake {
    fn module(&self) -> &'static str {
        self.0
    }
    async fn find(
        &self,
        _: &PrivacyCtx,
        _: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        Ok(vec![])
    }
    async fn export(
        &self,
        _: &PrivacyCtx,
        _: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        Ok(ExportBundle::new(self.0))
    }
    async fn erase(
        &self,
        _: &PrivacyCtx,
        _: &SubjectIdentifiers,
        _: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        Ok(EraseReport::new())
    }
    async fn expire(&self, _: &PrivacyCtx, _: &Cutoffs) -> Result<ExpireReport, PrivacyError> {
        Ok(ExpireReport::new())
    }
}

fn entry(module: &'static str) -> PrivacyEntry {
    PrivacyEntry::new(module).handler(Arc::new(Fake(module)))
}

fn sweeper(key: &'static str) -> RetentionRule {
    RetentionRule::new(
        key,
        Category::Work,
        "x",
        Retention::Days(30),
        Enforcement::Sweeper,
    )
}

fn problems(entries: Vec<PrivacyEntry>) -> Vec<String> {
    let mut b = PrivacyRegistry::builder();
    for e in entries {
        b = b.entry(e);
    }
    b.build().expect_err("registry must be refused")
}

#[test]
fn accepts_a_valid_registry() {
    let r = PrivacyRegistry::builder()
        .entry(entry("tasks").rule(sweeper("tasks.trash")))
        .entry(PrivacyEntry::new("settings").no_handler("actor ids only"))
        .entry(entry("events").phase(Phase::Derived))
        .build()
        .unwrap();
    let modules: Vec<_> = r.entries().iter().map(|e| e.module).collect();
    assert_eq!(modules, ["events", "settings", "tasks"]);
    assert!(r.handler("tasks").is_some());
    assert!(r.handler("settings").is_none());
    assert_eq!(r.handlers_in(Phase::Derived).len(), 1);
    assert_eq!(r.handlers_in(Phase::Source).len(), 1);
    assert_eq!(r.rule("tasks.trash").unwrap().default, Retention::Days(30));
    assert_eq!(r.rules().count(), 1);
}

#[test]
fn refuses_duplicate_modules() {
    let p = problems(vec![entry("tasks"), entry("tasks")]);
    assert!(p.iter().any(|m| m.contains("registered twice")), "{p:?}");
}

#[test]
fn refuses_a_handler_of_another_module() {
    let p = problems(vec![
        PrivacyEntry::new("tasks").handler(Arc::new(Fake("notes"))),
    ]);
    assert!(
        p.iter().any(|m| m.contains("reports module `notes`")),
        "{p:?}"
    );
}

#[test]
fn refuses_sweeper_rules_without_a_handler() {
    let p = problems(vec![
        PrivacyEntry::new("tasks")
            .no_handler("none")
            .rule(sweeper("tasks.trash")),
    ]);
    assert!(p.iter().any(|m| m.contains("needs a handler")), "{p:?}");
}

#[test]
fn refuses_entries_with_neither_handler_nor_reason() {
    let p = problems(vec![PrivacyEntry::new("tasks")]);
    assert!(p.iter().any(|m| m.contains("neither a handler")), "{p:?}");
    let p = problems(vec![PrivacyEntry::new("tasks").no_handler("  ")]);
    assert!(p.iter().any(|m| m.contains("neither a handler")), "{p:?}");
}

#[test]
fn refuses_rule_keys_outside_the_module() {
    let p = problems(vec![entry("tasks").rule(sweeper("notes.trash"))]);
    assert!(p.iter().any(|m| m.contains("not prefixed")), "{p:?}");
    let p = problems(vec![entry("tasks").rule(sweeper("tasksx.trash"))]);
    assert!(p.iter().any(|m| m.contains("not prefixed")), "{p:?}");
}

#[test]
fn refuses_duplicate_rule_keys() {
    let p = problems(vec![
        entry("tasks")
            .rule(sweeper("tasks.trash"))
            .rule(sweeper("tasks.trash")),
    ]);
    assert!(p.iter().any(|m| m.contains("defined twice")), "{p:?}");
}

#[test]
fn reports_every_problem_at_once() {
    let p = problems(vec![
        PrivacyEntry::new("a"),
        PrivacyEntry::new("b").no_handler("x").rule(sweeper("c.k")),
    ]);
    assert!(p.len() >= 3, "{p:?}");
}

#[test]
fn grant_classes_follow_the_adr_table() {
    assert_eq!(
        Category::MeetingMedia.grant_class(),
        Some(DataClass::RecordingsPrivate)
    );
    assert_eq!(
        Category::MeetingText.grant_class(),
        Some(DataClass::RecordingsPrivate)
    );
    assert_eq!(Category::Contact.grant_class(), Some(DataClass::CrmPii));
    assert_eq!(Category::Revenue.grant_class(), Some(DataClass::Revenue));
    assert_eq!(
        Category::AnalyticsIdentified.grant_class(),
        Some(DataClass::AnalyticsPii)
    );
    assert_eq!(Category::Secrets.grant_class(), Some(DataClass::Secrets));
    for c in [
        Category::Staff,
        Category::Work,
        Category::AnalyticsPseudonymous,
        Category::AgentTranscripts,
        Category::LlmLogs,
        Category::OpsTelemetry,
    ] {
        assert_eq!(c.grant_class(), None, "{c}");
    }
    assert_eq!(Category::ALL.len(), 12);
    assert_eq!(
        Category::AnalyticsPseudonymous.as_str(),
        "analytics.pseudonymous"
    );
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

#[test]
fn retention_cutoffs_use_calendar_arithmetic() {
    let now = ts("2026-03-31T12:30:00Z");
    assert_eq!(
        Retention::Hours(48).cutoff_from(now),
        Some(ts("2026-03-29T12:30:00Z"))
    );
    assert_eq!(
        Retention::Days(30).cutoff_from(now),
        Some(ts("2026-03-01T12:30:00Z"))
    );
    // 31 March minus one month clamps to the end of February.
    assert_eq!(
        Retention::Months(1).cutoff_from(now),
        Some(ts("2026-02-28T12:30:00Z"))
    );
    assert_eq!(
        Retention::Months(12).cutoff_from(now),
        Some(ts("2025-03-31T12:30:00Z"))
    );
    assert_eq!(
        Retention::Years(2).cutoff_from(now),
        Some(ts("2024-03-31T12:30:00Z"))
    );
    // Leap day minus a year clamps to 28 February.
    assert_eq!(
        Retention::Years(1).cutoff_from(ts("2028-02-29T00:00:00Z")),
        Some(ts("2027-02-28T00:00:00Z"))
    );
    assert_eq!(Retention::Indefinite.cutoff_from(now), None);
    assert_eq!(
        Retention::Described("life of the processing").cutoff_from(now),
        None
    );
}

#[test]
fn enforcement_overridable_only_for_the_sweeper() {
    assert!(Enforcement::Sweeper.overridable());
    assert!(!Enforcement::ModuleJob("mail.purge").overridable());
    assert!(!Enforcement::StorageLifecycle("7 d").overridable());
    assert!(!Enforcement::Vendor("x").overridable());
    assert!(!Enforcement::Pending("x").overridable());
}

#[test]
fn ropa_lists_categories_retention_and_stores() {
    let r = PrivacyRegistry::builder()
        .entry(
            entry("crm")
                .category(CategoryUse::new(
                    Category::Contact,
                    "sales pipeline",
                    LegalBasis::LegitimateInterest,
                    &["crm.person"],
                ))
                .not_personal(&["crm.stage"])
                .rule(
                    RetentionRule::new(
                        "crm.person",
                        Category::Contact,
                        "persons without a deal",
                        Retention::Months(24),
                        Enforcement::Sweeper,
                    )
                    .hold_exempt("reviewed by a person"),
                ),
        )
        .build()
        .unwrap();
    let switched = RopaActivity {
        id: "web.visitors".to_owned(),
        module: "web".to_owned(),
        label: "Visitors".to_owned(),
        purpose: "follow up".to_owned(),
        legal_basis: "consent".to_owned(),
        data: vec!["Email".to_owned()],
        grant_class: None,
        state: RopaActivityState::NeedsConfirmation,
        since: None,
    };
    let ropa = r.ropa(vec![switched]);
    let m = &ropa.modules[0];
    assert_eq!(m.module, "crm");
    assert!(m.has_handler);
    assert_eq!(m.categories[0].category, "contact");
    assert_eq!(m.categories[0].legal_basis, "legitimate_interest");
    assert_eq!(m.categories[0].grant_class.as_deref(), Some("crm.pii"));
    assert_eq!(m.retention[0].default, "24 months");
    assert_eq!(m.retention[0].enforcement, "sweeper");
    assert!(m.retention[0].overridable);
    assert_eq!(
        m.retention[0].hold_exempt_reason.as_deref(),
        Some("reviewed by a person")
    );
    let json = serde_json::to_value(&ropa).unwrap();
    assert_eq!(json["modules"][0]["phase"], "source");
    assert_eq!(json["activities"][0]["state"], "needs_confirmation");

    let stores = r.stores();
    assert_eq!(stores["crm.person"], vec!["crm"]);
    assert_eq!(stores["crm.stage"], vec!["crm"]);
}
