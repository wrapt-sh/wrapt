//! The plugins service's C15 privacy handler and registry entry (ADR-0019, PL8 amendment A3).
//!
//! **What the service holds about a person.** Install state holds staff user ids only (who
//! installed, added or approved), the service credentials, delivery log and health hold none, and
//! `plugins.plugin_data` holds documents a service plugin keeps. A plugin may attach a document to
//! one person (`subject_user_id`); those documents are the personal data this handler finds,
//! exports, erases and expires.
//!
//! **States.** The handler reads the table and nothing else: it does not look at a plugin's state,
//! so it keeps working while the plugin is disabled or removed (`maintenance`) and until its
//! purge deletes the rows. The registry runs it for every plugin, not only for enabled ones.
//!
//! **Erasure** deletes the documents (a plugin-defined document cannot be pseudonymized); both
//! erase modes do the same. **Retention** (rule `plugins.plugin_data_subject`, a sweeper rule)
//! deletes documents attached to a person that were last written before the cutoff; documents
//! with no subject are plugin content and never expire here.
//!
//! **The call ledger** (`plugins.service_call_ledger`) records the calls of a service plugin that
//! a person approved. It holds proposal ids, status, time and the core's own `Applied` record
//! (plugin and tool names), never the plugin's answer, and no subject, so find, export and erase
//! do not change. A call whose tool carries a data class is classified work data: rule
//! `plugins.service_call_ledger_result` (a sweeper rule, 7 days after the call settled)
//! **redacts** the result of such a `done` row to ids and times. It never deletes the row, since a
//! deleted `done` row would let the reconciler repeat an external write.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use wrapt_core::principal::DataClass;
use wrapt_db::{Db, Tx};
use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};

use crate::SCHEMA;
use crate::repo;
use crate::service_tier::repo as tier_repo;

/// The module name of the entry.
pub const MODULE: &str = "plugins";
/// The store of the documents, as the registry, findings and reports name it.
const STORE: &str = "plugins.plugin_data";
/// The sweeper rule that expires documents attached to a person.
pub const RULE_SUBJECT_DATA: &str = "plugins.plugin_data_subject";
/// The sweeper rule that redacts the results of forwarded calls that carry a data class.
pub const RULE_LEDGER_RESULT: &str = "plugins.service_call_ledger_result";
/// The ledger of forwarded calls, as reports name it.
const LEDGER_STORE: &str = "plugins.service_call_ledger";

/// The registry entry of the plugins service: its tables, the retention rule and the handler.
#[must_use]
pub fn privacy_entry(handler: Arc<PluginsPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .category(CategoryUse::new(
            Category::Staff,
            "Record which plugins are installed and who installed, added or approved them",
            LegalBasis::LegitimateInterest,
            &[
                "plugins.plugin",
                "plugins.marketplace",
                "plugins.approval",
                "plugins.pending_build",
            ],
        ))
        .category(CategoryUse::new(
            Category::Work,
            "Keep the documents a service plugin stores through plugin_data, which may be \
             attached to one person (subject_user_id) for access, erasure and retention",
            LegalBasis::LegitimateInterest,
            &[STORE],
        ))
        .category(CategoryUse::new(
            Category::Work,
            "Keep the ledger of approved plugin tool calls (proposal ids, status, times, the \
             tool called); a call whose tool carries a data class has its result redacted \
             after the retention window, the row stays so a call is never repeated",
            LegalBasis::LegitimateInterest,
            &[LEDGER_STORE],
        ))
        .not_personal(&[
            "plugins.plugin_version",
            // How far the installation of a plugin's program is, and what the program can do.
            "plugins.program",
            "plugins.service_credential",
            "plugins.webhook_delivery",
            "plugins.service_health",
            // The approved tools of a service plugin (names, schemas): no subject is kept, they
            // are deleted with the plugin's purge. The ledger of forwarded calls is a Work use
            // above (it holds no subject either, but its result is classified).
            "plugins.service_tool",
        ])
        .rule(RetentionRule::new(
            RULE_SUBJECT_DATA,
            Category::Work,
            "plugin_data documents a plugin attached to one person, after their last write",
            Retention::Months(25),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            RULE_LEDGER_RESULT,
            Category::Work,
            "results of forwarded plugin tool calls that carry a data class, after the call settled",
            Retention::Days(7),
            Enforcement::Sweeper,
        ))
        .handler(handler)
}

/// The plugins side of the C15 operations.
#[derive(Clone)]
pub struct PluginsPrivacy {
    db: Db,
}

impl std::fmt::Debug for PluginsPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginsPrivacy").finish_non_exhaustive()
    }
}

fn unavailable(error: impl std::fmt::Display) -> PrivacyError {
    // The cause is logged; it can name identifiers, so it is not repeated to the caller.
    tracing::error!(error = %error, "plugins privacy store error");
    PrivacyError::Unavailable("the plugins store is unavailable".to_owned())
}

fn authorize(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

impl PluginsPrivacy {
    /// A handler over the plugins database.
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        authorize(cx)?;
        Tx::begin(&self.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)
    }
}

#[async_trait]
impl PrivacyHandler for PluginsPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        for user in &s.user_ids {
            for row in tier_repo::data_of_subject(&mut tx, *user)
                .await
                .map_err(unavailable)?
            {
                *counts.entry(row.plugin_id).or_default() += 1;
            }
        }
        tx.rollback().await.map_err(unavailable)?;
        Ok(counts
            .into_iter()
            .map(|(relation, count)| Finding {
                store: STORE.to_owned(),
                relation,
                count,
            })
            .collect())
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let mut rows = Vec::new();
        for user in &s.user_ids {
            rows.extend(
                tier_repo::data_of_subject(&mut tx, *user)
                    .await
                    .map_err(unavailable)?,
            );
        }
        // The class of each collection, from the approved manifest of the installed version.
        let manifests = repo::installed_manifests(&mut tx)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut classes: BTreeMap<(String, String), String> = BTreeMap::new();
        for (plugin, manifest) in manifests {
            if let Ok(m) = serde_json::from_value::<Manifest>(manifest) {
                for c in m.permissions.data_collections {
                    classes.insert((plugin.clone(), c.name), c.data_class);
                }
            }
        }
        let mut bundle = ExportBundle::new(MODULE);
        if rows.is_empty() {
            return Ok(bundle);
        }
        let export = rows
            .into_iter()
            .map(|r| {
                // `internal` needs no class; a class the registry does not know is withheld
                // behind every class (restricted, no principal) rather than shown.
                let class = classes.get(&(r.plugin_id.clone(), r.collection.clone()));
                let (visibility, data_classes) = match class.map(String::as_str) {
                    Some("internal") => (RowVisibility::Org, Vec::new()),
                    Some(c) => c
                        .parse::<DataClass>()
                        .map_or((RowVisibility::Restricted, Vec::new()), |c| {
                            (RowVisibility::Org, vec![c])
                        }),
                    None => (RowVisibility::Restricted, Vec::new()),
                };
                ExportRow {
                    acl: Some(RowAcl {
                        visibility,
                        principals: Vec::new(),
                        data_classes,
                        entity_id: None,
                    }),
                    data: json!({
                        "plugin": r.plugin_id,
                        "project_id": r.project_id,
                        "collection": r.collection,
                        "key": r.key,
                        "doc": r.doc,
                        "version": r.version,
                        "created_at": r.created_at.to_string(),
                        "updated_at": r.updated_at.to_string(),
                    }),
                }
            })
            .collect();
        bundle.sections.push(ExportSection {
            store: STORE.to_owned(),
            rows: export,
        });
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let mut deleted = 0;
        for user in &s.user_ids {
            deleted += tier_repo::erase_subject(&mut tx, *user)
                .await
                .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)?;
        let mut report = EraseReport::new();
        report.add(STORE, EraseAction::Deleted, deleted);
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        let mut report = ExpireReport::new();
        authorize(cx)?;
        let subject_cutoff = cutoffs.cutoff(RULE_SUBJECT_DATA);
        let ledger_cutoff = cutoffs.cutoff(RULE_LEDGER_RESULT);
        if let Some(cutoff) = subject_cutoff {
            let mut tx = self.begin(cx).await?;
            let deleted = tier_repo::expire_subject_data_before(&mut tx, cutoff)
                .await
                .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)?;
            report.add(RULE_SUBJECT_DATA, STORE, deleted);
        }
        if let Some(cutoff) = ledger_cutoff {
            // A held proposal keeps its result until the hold is released (the next run).
            let held: Vec<uuid::Uuid> = cutoffs.holds.ids().collect();
            let mut tx = self.begin(cx).await?;
            let redacted = tier_repo::ledger_redact_before(&mut tx, cutoff, &held)
                .await
                .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)?;
            report.add(RULE_LEDGER_RESULT, LEDGER_STORE, redacted);
        }
        Ok(report)
    }
}
