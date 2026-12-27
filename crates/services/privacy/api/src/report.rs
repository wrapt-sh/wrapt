//! Results of the C15 operations. All of them are stored as `jsonb` in `privacy.request_task`
//! and `privacy.sweep`, so they serialize and compare.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Timestamp;

use crate::handler::LegalHolds;

/// What a module holds about a subject in one store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// The store, `<module>.<table>` (for example `tasks.task`).
    pub store: String,
    /// `assignee` (an id reference) or `text` (an identifier in free text), or another short
    /// relation name.
    pub relation: String,
    /// How many rows.
    pub count: u64,
}

/// Who can see an entity exist; the export's copy of `graph.entity.visibility`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowVisibility {
    /// Every member of the organisation.
    Org,
    /// Only the listed principals.
    Restricted,
}

/// The source entity's access rules, attached to an exported row so the download can withhold
/// what the downloading admin may not read (plan D12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowAcl {
    /// `org` or `restricted`.
    pub visibility: RowVisibility,
    /// The principals allowed when restricted.
    #[serde(default)]
    pub principals: Vec<Uuid>,
    /// The data classes the row needs a grant for.
    #[serde(default)]
    pub data_classes: Vec<DataClass>,
    /// The graph entity the row comes from. The download re-checks its current ACL and classes
    /// (ADR-0009), so an access revoked after assembly withholds the row. `None` when the row
    /// has no single graph entity; the snapshot above then decides alone.
    #[serde(default)]
    pub entity_id: Option<Uuid>,
}

/// One exported row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportRow {
    /// The entity's ACL; `None` for a personal record with no entity ACL (profile, preferences),
    /// readable by admins.
    pub acl: Option<RowAcl>,
    /// The row's content. Never a secret.
    pub data: serde_json::Value,
}

/// The rows of one store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportSection {
    /// The store, `<module>.<table>`.
    pub store: String,
    /// The rows.
    pub rows: Vec<ExportRow>,
}

/// A module's part of an access export.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportBundle {
    /// The module.
    pub module: String,
    /// The module's stores.
    pub sections: Vec<ExportSection>,
}

impl ExportBundle {
    /// An empty bundle for `module`.
    #[must_use]
    pub fn new(module: impl Into<String>) -> Self {
        Self {
            module: module.into(),
            sections: Vec::new(),
        }
    }

    /// The number of rows over all sections.
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.sections.iter().map(|s| s.rows.len()).sum()
    }
}

/// How the subject's data is treated by an erasure request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EraseMode {
    /// Delete the subject's own records.
    Delete,
    /// Keep own records, which are id-keyed and so pseudonymous, once identifiers are gone.
    Pseudonymize,
}

impl EraseMode {
    /// The stored value (`privacy.request.erase_mode`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delete => "delete",
            Self::Pseudonymize => "pseudonymize",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "delete" => Some(Self::Delete),
            "pseudonymize" => Some(Self::Pseudonymize),
            _ => None,
        }
    }
}

/// What erasure did to one store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EraseAction {
    /// Rows deleted.
    Deleted,
    /// Identifiers replaced by pseudonyms.
    Pseudonymized,
    /// Names and emails in text replaced by `[erased]`.
    Redacted,
    /// Rows kept on purpose (audit, legal hold, proof of consent).
    Retained {
        /// Why.
        reason: String,
    },
}

/// One line of an erase report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EraseEntry {
    /// The store, `<module>.<table>`.
    pub store: String,
    /// What was done.
    pub action: EraseAction,
    /// How many rows (or objects).
    pub count: u64,
}

/// A deletion that was started but is not confirmed yet (for example file bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCleanup {
    /// The store.
    pub store: String,
    /// How many items are unconfirmed.
    pub count: u64,
    /// When the task gives up waiting.
    pub until: Option<Timestamp>,
}

/// The result of [`PrivacyHandler::erase`](crate::PrivacyHandler::erase).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EraseReport {
    /// What was done per store.
    #[serde(default)]
    pub entries: Vec<EraseEntry>,
    /// Cleanups that are not confirmed yet.
    #[serde(default)]
    pub pending: Vec<PendingCleanup>,
}

impl EraseReport {
    /// An empty report.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records `count` rows of `store` treated with `action`. A zero count is kept out of the
    /// report except for `Retained`, which explains a decision.
    pub fn add(&mut self, store: impl Into<String>, action: EraseAction, count: u64) {
        if count == 0 && !matches!(action, EraseAction::Retained { .. }) {
            return;
        }
        let store = store.into();
        if let Some(e) = self
            .entries
            .iter_mut()
            .find(|e| e.store == store && e.action == action)
        {
            e.count += count;
        } else {
            self.entries.push(EraseEntry {
                store,
                action,
                count,
            });
        }
    }

    /// Records a cleanup that is not confirmed yet. A zero count is ignored.
    pub fn add_pending(&mut self, store: impl Into<String>, count: u64, until: Option<Timestamp>) {
        if count == 0 {
            return;
        }
        self.pending.push(PendingCleanup {
            store: store.into(),
            count,
            until,
        });
    }

    /// Adds another report's entries (counts of the same store and action are summed); its
    /// pending cleanups replace this report's (a later run supersedes an earlier one).
    pub fn merge(&mut self, other: Self) {
        for e in other.entries {
            self.add(e.store, e.action, e.count);
        }
        self.pending = other.pending;
    }

    /// The rows changed or deleted, not counting `Retained`.
    #[must_use]
    pub fn total_changed(&self) -> u64 {
        self.entries
            .iter()
            .filter(|e| !matches!(e.action, EraseAction::Retained { .. }))
            .map(|e| e.count)
            .sum()
    }

    /// The rows kept on purpose.
    #[must_use]
    pub fn total_retained(&self) -> u64 {
        self.entries
            .iter()
            .filter(|e| matches!(e.action, EraseAction::Retained { .. }))
            .map(|e| e.count)
            .sum()
    }

    /// True when some cleanup is not confirmed yet.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.pending.iter().any(|p| p.count > 0)
    }
}

/// What the sweeper passes to [`PrivacyHandler::expire`](crate::PrivacyHandler::expire).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cutoffs {
    /// The sweep's clock reading.
    pub now: Timestamp,
    /// Rule key to cutoff: rows older than it expire. `Sweeper` rules only.
    pub before: BTreeMap<String, Timestamp>,
    /// The legal-hold snapshot.
    #[serde(default)]
    pub holds: LegalHolds,
}

impl Cutoffs {
    /// The cutoff of `rule`, when the sweep carries one.
    #[must_use]
    pub fn cutoff(&self, rule: &str) -> Option<Timestamp> {
        self.before.get(rule).copied()
    }
}

/// One line of an expire report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpireEntry {
    /// The retention rule key.
    pub rule: String,
    /// The store.
    pub store: String,
    /// Rows deleted.
    pub deleted: u64,
}

/// The result of [`PrivacyHandler::expire`](crate::PrivacyHandler::expire).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpireReport {
    /// Per rule and store.
    #[serde(default)]
    pub entries: Vec<ExpireEntry>,
}

impl ExpireReport {
    /// An empty report.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records `deleted` rows for `rule` in `store` (summed with an earlier line of the same
    /// rule and store). A zero count is still recorded, so the report shows the rule ran.
    pub fn add(&mut self, rule: impl Into<String>, store: impl Into<String>, deleted: u64) {
        let (rule, store) = (rule.into(), store.into());
        if let Some(e) = self
            .entries
            .iter_mut()
            .find(|e| e.rule == rule && e.store == store)
        {
            e.deleted += deleted;
        } else {
            self.entries.push(ExpireEntry {
                rule,
                store,
                deleted,
            });
        }
    }

    /// Adds another report.
    pub fn merge(&mut self, other: Self) {
        for e in other.entries {
            self.add(e.rule, e.store, e.deleted);
        }
    }

    /// All rows deleted.
    #[must_use]
    pub fn total_deleted(&self) -> u64 {
        self.entries.iter().map(|e| e.deleted).sum()
    }
}
