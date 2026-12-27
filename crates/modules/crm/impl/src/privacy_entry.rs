//! The CRM's C15 handler and registry entry (SV7 G8, plan D11 "crm", ADR-0019). Owned by the CRM
//! crate since PL7 (ADR-0115): the plugin's privacy handler acts in every state, so it lives with
//! the plugin; the composition root only registers it.
//!
//! The CRM merged before the privacy service existed, so it exposes its behaviour as the local
//! trait [`CrmPrivacy`] with its own types. [`CrmPrivacyHandler`] adapts it to
//! [`PrivacyHandler`] without changing the CRM: the identifiers map to the CRM's subject, the
//! findings group by store, every exported row carries the `crm.pii` data class, and the erase
//! report is built from what the CRM found before it erased.
//!
//! Limits, by design of the CRM's interim handler:
//! - A legal hold cannot stop the erasure. The CRM resolves persons itself and the app cannot
//!   know their entity ids beforehand, so a held person is erased like any other. The holds in
//!   [`PrivacyCtx`] are not consulted.
//! - `expire` runs two rules: `crm.person_trash`, people in the trash past the horizon, deleted
//!   with what hangs off them, skipping held and erased people and people affiliated with a held
//!   company; and `crm.trash`, deals and companies in the trash past 30 days, deleted with what
//!   hangs off them, skipping records a legal hold covers (the record, its company, a person or
//!   company its purged timeline links, an affiliated person). Everything else the CRM only
//!   proposes for review (ADR-0019 section 2).
//! - The counts of the redacted stores (`timeline_item`, `field_source`, `apply_ledger`,
//!   `tool_request`) are the rows that matched the subject before the erase; the CRM rewrites
//!   only the ones whose text held the subject's values.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::principal::DataClass;
use wrapt_crm_api::CrmError;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};

/// The module name of the entry.
const MODULE: &str = wrapt_crm_api::MODULE;

/// What the CRM's local types call the privacy contract.
pub type Crm = Arc<dyn wrapt_crm_api::CrmPrivacy>;

/// The C15 handler of the CRM: an adapter over the CRM's own privacy trait.
pub struct CrmPrivacyHandler {
    crm: Crm,
    /// Days a person stays in the trash before the sweeper purges them; 0 keeps them.
    person_trash_days: u32,
}

/// The rule key of the person trash.
pub const PERSON_TRASH_RULE: &str = "crm.person_trash";

/// The rule key of the deal and company trash.
pub const TRASH_RULE: &str = "crm.trash";

impl CrmPrivacyHandler {
    /// Wraps the CRM's handler (`wrapt_crm::privacy(deps)`).
    #[must_use]
    pub fn new(crm: Crm) -> Self {
        Self {
            crm,
            person_trash_days: 0,
        }
    }

    /// The days a person stays in the trash before the sweeper purges them with what hangs off
    /// them; 0 (the default) keeps trashed people.
    #[must_use]
    pub fn with_person_trash_days(mut self, days: u32) -> Self {
        self.person_trash_days = days;
        self
    }
}

/// Handlers act for the system only.
fn system(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

fn failure(error: CrmError) -> PrivacyError {
    match error {
        CrmError::Forbidden => PrivacyError::Forbidden,
        other => PrivacyError::Unavailable(other.to_string()),
    }
}

/// The CRM's subject: its emails and person keys. `None` when the request names neither, so
/// nothing is looked up.
fn subject(s: &SubjectIdentifiers) -> Option<wrapt_crm_api::SubjectIdentifiers> {
    let emails: Vec<String> = s
        .emails
        .iter()
        .filter(|e| !e.trim().is_empty())
        .cloned()
        .collect();
    let person_refs: Vec<String> = s
        .person_refs
        .iter()
        .filter(|p| !p.trim().is_empty())
        .cloned()
        .collect();
    if emails.is_empty() && person_refs.is_empty() {
        return None;
    }
    Some(wrapt_crm_api::SubjectIdentifiers {
        emails,
        person_refs,
    })
}

/// `crm.<table>`, whether the CRM gave a bare table name or the full store.
fn store(table: &str) -> String {
    if table.starts_with("crm.") {
        table.to_owned()
    } else {
        format!("crm.{table}")
    }
}

/// The rows per store, in store order.
fn grouped(found: Vec<wrapt_crm_api::Finding>) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for f in found {
        *out.entry(store(&f.store)).or_insert(0) += 1;
    }
    out
}

/// What the CRM's erase does to the rows of a store it found.
fn action(store: &str) -> EraseAction {
    match store {
        "crm.person" | "crm.match_decision" => EraseAction::Pseudonymized,
        "crm.person_email" | "crm.affiliation" | "crm.match_override" | "crm.person_touch" => {
            EraseAction::Deleted
        }
        _ => EraseAction::Redacted,
    }
}

#[async_trait]
impl PrivacyHandler for CrmPrivacyHandler {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        system(cx)?;
        let Some(subject) = subject(s) else {
            return Ok(Vec::new());
        };
        let found = self.crm.find(&cx.ctx, &subject).await.map_err(failure)?;
        Ok(grouped(found)
            .into_iter()
            .map(|(store, count)| Finding {
                store,
                relation: "person".to_owned(),
                count,
            })
            .collect())
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        system(cx)?;
        let mut bundle = ExportBundle::new(MODULE);
        let Some(subject) = subject(s) else {
            return Ok(bundle);
        };
        let exported = self.crm.export(&cx.ctx, &subject).await.map_err(failure)?;
        for document in exported.documents {
            let Some(table) = document["store"].as_str() else {
                continue;
            };
            let rows: Vec<ExportRow> = document["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| ExportRow {
                    // Persons are org-visible with classed personal fields: the download
                    // withholds them from an admin without `crm.pii`.
                    acl: Some(RowAcl {
                        visibility: RowVisibility::Org,
                        principals: Vec::new(),
                        data_classes: vec![DataClass::CrmPii],
                        // The CRM export documents carry no graph entity id, so the download
                        // checks the snapshot only.
                        entity_id: None,
                    }),
                    data: row.clone(),
                })
                .collect();
            if !rows.is_empty() {
                bundle.sections.push(ExportSection {
                    store: store(table),
                    rows,
                });
            }
        }
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        system(cx)?;
        let mut report = EraseReport::new();
        let Some(subject) = subject(s) else {
            return Ok(report);
        };
        // What the CRM holds now is what the erase touches; the CRM reports only the persons.
        let before = grouped(self.crm.find(&cx.ctx, &subject).await.map_err(failure)?);
        let mode = match mode {
            EraseMode::Delete => wrapt_crm_api::EraseMode::Delete,
            EraseMode::Pseudonymize => wrapt_crm_api::EraseMode::Pseudonymize,
        };
        let erased = self
            .crm
            .erase(&cx.ctx, &subject, mode)
            .await
            .map_err(failure)?;
        for (store, count) in before {
            let count = if store == "crm.person" {
                u64::try_from(erased.subjects.len()).unwrap_or(u64::MAX)
            } else {
                count
            };
            report.add(store.clone(), action(&store), count);
        }
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        system(cx)?;
        let mut report = ExpireReport::new();
        // The review candidates of the CRM's own expiry are proposals, not deletions
        // (ADR-0019 section 2); only the person trash and the deal and company trash delete.
        if let Some(before) = cutoffs.cutoff(PERSON_TRASH_RULE) {
            let held: Vec<uuid::Uuid> = cutoffs.holds.ids().collect();
            match self.crm.purge_person_trash(&cx.ctx, before, &held).await {
                Ok(purged) => report.add(PERSON_TRASH_RULE, "crm.person", purged),
                // The CRM is switched off: the sweep pauses quietly, as `crm.housekeeping` does.
                Err(CrmError::Disabled) => {}
                Err(e) => return Err(failure(e)),
            }
        }
        if let Some(before) = cutoffs.cutoff(TRASH_RULE) {
            let held: Vec<uuid::Uuid> = cutoffs.holds.ids().collect();
            match self.crm.purge_trash(&cx.ctx, before, &held).await {
                Ok(purged) => {
                    report.add(TRASH_RULE, "crm.deal", purged.deals);
                    report.add(TRASH_RULE, "crm.company", purged.companies);
                }
                // Switched off: pauses quietly, like the person trash.
                Err(CrmError::Disabled) => {}
                Err(e) => return Err(failure(e)),
            }
        }
        Ok(report)
    }
}

/// The CRM registry entry: every table of the `crm` schema once, the retention rules and the
/// handler.
///
/// Persons and what hangs off them are `contact` (gated by `crm.pii`); companies, deals and the
/// pipeline configuration are business data. People in the trash are purged by the privacy
/// sweeper after the configured horizon, so legal holds apply: a trashed person who is affiliated
/// with a held company (ended affiliations count) stays, with the affiliation, until the hold
/// ends. Trashed deals and companies are purged by the sweeper after 30 days (`crm.trash`),
/// skipping what a hold covers. Old tool requests are purged by the nightly `crm.housekeeping`
/// job after 30 days. People without a deal or customer link are only proposed for review after
/// 24 months (ADR-0019 section 2).
#[must_use]
pub fn privacy_entry(handler: Arc<CrmPrivacyHandler>) -> PrivacyEntry {
    let person_trash = match handler.person_trash_days {
        0 => Retention::Indefinite,
        days => Retention::Days(days),
    };
    PrivacyEntry::new(MODULE)
        .category(CategoryUse::new(
            Category::Contact,
            "Know the external people the company works with: contact data, affiliations, \
             where each value came from, the timeline and the replayable results of changes",
            LegalBasis::LegitimateInterest,
            &[
                "crm.person",
                "crm.person_email",
                "crm.affiliation",
                // The first and last touch and the self-reported answer of an identified
                // visitor (CM3a); erasure deletes the row.
                "crm.person_touch",
                "crm.field_source",
                "crm.timeline_item",
                // The latest web day as-of per company and day (DT5c M1): a company id and
                // dates only.
                "crm.web_day_asof",
                "crm.match_override",
                "crm.match_decision",
                "crm.apply_ledger",
                "crm.tool_request",
                // Snapshots of both rows of a merge, kept 90 days (CC6 D8).
                "crm.merge_record",
            ],
        ))
        .category(CategoryUse::new(
            Category::Work,
            "Run the sales pipeline: companies, deals, stages, custom fields, matching rules \
             and the tasks linked to them",
            LegalBasis::LegitimateInterest,
            &[
                "crm.company",
                "crm.company_domain",
                "crm.company_suggestion",
                "crm.company_summary",
                "crm.deal",
                "crm.deal_price",
                "crm.deal_stage_entry",
                "crm.pipeline",
                "crm.pipeline_offer",
                "crm.stage",
                "crm.custom_field_def",
                "crm.domain_rule",
                "crm.linked_task",
                // The signals feed (CC5 D13): company-level facts and settings; the delivery
                // counts hold workspace user ids only.
                "crm.feed_event",
                "crm.signal_rule",
                "crm.signal_fire",
                "crm.signal_delivery",
                "crm.company_account",
                "crm.product_account",
                "crm.account_usage",
                "crm.revenue_customer",
            ],
        ))
        .category(CategoryUse::new(
            Category::Secrets,
            "Key the hashes of erased identifiers so a person who was erased is not recreated",
            LegalBasis::LegalObligation,
            &["crm.erasure_key"],
        ))
        .not_personal(&[
            // Fixture names, record keys and versions of the demo dataset (OS6f): no personal data.
            "crm.demo_record",
            // One row and a timestamp: the plugin purge's quiesce fence (PL7).
            "crm.purge_fence",
            // Cursors and timestamps of the copy into the Directory.
            "crm.directory_backfill",
            // The watermark of the adoption reconciler.
            "crm.directory_adopt_state",
            // The watermark of the merge reconciler.
            "crm.directory_merged_state",
            "crm.meeting_state",
            "crm.processed_event",
            "crm.erased_identifier",
        ])
        .rule(RetentionRule::new(
            PERSON_TRASH_RULE,
            Category::Contact,
            "people in the trash, after they were deleted, with their contact details",
            person_trash,
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            TRASH_RULE,
            Category::Work,
            "deals and companies in the trash",
            Retention::Days(30),
            Enforcement::Sweeper,
        ))
        .rule(
            RetentionRule::new(
                "crm.tool_request",
                Category::Contact,
                "replayable results of agent tool calls",
                Retention::Days(30),
                Enforcement::ModuleJob("crm.housekeeping"),
            )
            .hold_exempt("a replay ledger, not evidence about any entity"),
        )
        .rule(RetentionRule::new(
            "crm.merge_record",
            Category::Contact,
            "snapshots of merged people and companies, the data an admin can rebuild from",
            Retention::Days(90),
            Enforcement::ModuleJob("crm.housekeeping"),
        ))
        .rule(RetentionRule::new(
            "crm.person_review",
            Category::Contact,
            "people without a deal or customer link, past their last interaction",
            Retention::Months(24),
            Enforcement::Pending("review candidates only; CC4 follow-up"),
        ))
        // The retention job runs while the plugin is disabled or in maintenance (ADR-0115 A2).
        .maintenance_jobs(&[crate::retention_logs::KIND])
        .handler(handler)
}
