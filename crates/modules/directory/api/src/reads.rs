//! The read side of the Directory: its own transactions, with batch variants (PF2).

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;

use crate::{
    AssertionRecord, DecisionRecord, DirectoryError, Identifier, IdentifierKind, MergeMirror,
    MergeRecord, MergeWatermark, Organization, Person, Relation, UnmergeMirror,
};

/// Everything the Directory knows about one entity: current and historical values, each with the
/// plugin that asserted it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lineage {
    /// The entity.
    pub entity_id: Uuid,
    /// Identifier owner rows.
    pub identifiers: Vec<Identifier>,
    /// Their assertions.
    pub identifier_assertions: Vec<AssertionRecord>,
    /// Relation owner rows touching the entity.
    pub relations: Vec<Relation>,
    /// Their assertions.
    pub relation_assertions: Vec<AssertionRecord>,
    /// Decisions about the entity's values.
    pub decisions: Vec<DecisionRecord>,
    /// Merges the entity took part in.
    pub merges: Vec<MergeRecord>,
}

/// Whether the copy from the CRM (rows and rules) is complete and was last found clean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Readiness {
    /// The copy finished, the rules were copied and the last full drift check found nothing.
    pub ready: bool,
    /// When the copy finished.
    pub backfill_completed_at: Option<Timestamp>,
    /// When the CRM's domain rules and match overrides were copied (plan DR4 task 7).
    pub rules_copied_at: Option<Timestamp>,
    /// When the last full drift check ran.
    pub last_drift_full_at: Option<Timestamp>,
    /// What the last full drift check found.
    pub last_drift_count: Option<i64>,
}

/// What a plugin's purge would do to the people and organizations it asserts (ADR-0126 section
/// 11, "a dependent is purged"): the ones no other plugin asserts are deleted, the rest stay.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeCounts {
    /// People the purge deletes.
    pub people_deleted: i64,
    /// Organizations the purge deletes.
    pub organizations_deleted: i64,
    /// People that stay because another plugin still asserts them.
    pub people_kept: i64,
    /// Organizations that stay because another plugin still asserts them.
    pub organizations_kept: i64,
    /// The plugins that keep them, by plugin id.
    pub kept_by: Vec<PurgeKeeper>,
}

/// One plugin that keeps entities of a purged plugin alive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeKeeper {
    /// The plugin id.
    pub plugin: String,
    /// Kept people it asserts.
    pub people: i64,
    /// Kept organizations it asserts.
    pub organizations: i64,
}

/// A position in the order of [`DirectoryReads::changed_since`]: the row's last change and its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watermark {
    /// `updated_at` of the last row handled.
    pub updated_at: Timestamp,
    /// Its id (the tie-breaker; ids are unique across people and organizations).
    pub id: Uuid,
}

/// A person or an organization the Directory changed, as stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Changed {
    /// A person.
    Person(Person),
    /// An organization.
    Organization(Organization),
}

impl Changed {
    /// The row's position in the order of [`DirectoryReads::changed_since`].
    #[must_use]
    pub fn watermark(&self) -> Watermark {
        match self {
            Self::Person(p) => Watermark {
                updated_at: p.row.standard.updated_at,
                id: p.row.id,
            },
            Self::Organization(o) => Watermark {
                updated_at: o.row.standard.updated_at,
                id: o.row.id,
            },
        }
    }
}

/// Reads from the Directory in its own transactions. A read of an entity the Directory does not
/// hold returns `None` or an empty list; batch reads equal a loop of single reads.
#[wrapt_core::contract(remote = "directory")]
#[async_trait::async_trait]
pub trait DirectoryReads: Send + Sync {
    /// A person by id.
    async fn person(&self, cx: &Ctx, id: Uuid) -> Result<Option<Person>, DirectoryError>;

    /// People by id, in one query; missing ids are absent.
    async fn people(&self, cx: &Ctx, ids: &[Uuid]) -> Result<Vec<Person>, DirectoryError>;

    /// An organization by id.
    async fn organization(
        &self,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<Option<Organization>, DirectoryError>;

    /// Organizations by id, in one query.
    async fn organizations(
        &self,
        cx: &Ctx,
        ids: &[Uuid],
    ) -> Result<Vec<Organization>, DirectoryError>;

    /// The current owner of an identifier value in a project.
    async fn find_by_identifier(
        &self,
        cx: &Ctx,
        project_id: Uuid,
        kind: IdentifierKind,
        value: &str,
    ) -> Result<Option<Identifier>, DirectoryError>;

    /// Every current and historical assertion, decision and merge of an entity.
    async fn lineage(&self, cx: &Ctx, entity: Uuid) -> Result<Lineage, DirectoryError>;

    /// People and organizations whose row changed after `after` (`None`: from the start), in
    /// `(updated_at, id)` order, at most `limit`, in one query per kind (PF2). Merged, erased and
    /// trashed rows are included: the caller decides what to do with each.
    async fn changed_since(
        &self,
        cx: &Ctx,
        after: Option<Watermark>,
        limit: i64,
    ) -> Result<Vec<Changed>, DirectoryError>;

    /// Merge records after `after` (`None`: from the start), in `(at, id)` order, at most `limit`
    /// (1 to 1000): what a plugin's facet-move reconciler pages when events are lost or trimmed.
    async fn merges_since(
        &self,
        cx: &Ctx,
        after: Option<MergeWatermark>,
        limit: i64,
    ) -> Result<Vec<MergeMirror>, DirectoryError>;

    /// The merge record `merge_record` as the Directory holds it, `None` when there is none: the
    /// field choices of a merge a plugin applies from its event (`choices`) and its undo state.
    async fn merge_record(
        &self,
        cx: &Ctx,
        merge_record: Uuid,
    ) -> Result<Option<MergeMirror>, DirectoryError>;

    /// When the merge record `merge_record` was undone: `None` while it stands or when the
    /// Directory holds no such record. The guard of every plugin's merge consumer and reconciler:
    /// a merge that is already undone is never applied (a plugin that was off through both the
    /// merge and its undo must not apply the merge when it comes back).
    async fn merge_undone(
        &self,
        cx: &Ctx,
        merge_record: Uuid,
    ) -> Result<Option<Timestamp>, DirectoryError>;

    /// Merges undone after `after` (`None`: from the start), in `(undone_at, id)` order (the
    /// watermark's `at` is `undone_at`), at most `limit` (1 to 1000): what a plugin's reconciler
    /// pages to restore its facets when `directory.*.unmerged` events are lost or trimmed.
    async fn unmerges_since(
        &self,
        cx: &Ctx,
        after: Option<MergeWatermark>,
        limit: i64,
    ) -> Result<Vec<UnmergeMirror>, DirectoryError>;

    /// Which of `ids` (people, organizations or accounts) the plugin `source` asserts: the plugin
    /// is among the entity's sources. One query; ids the Directory does not hold are absent. The
    /// purge safeguards ask it which held or linked entities count as the plugin's data (release
    /// R2, ADR-0126 section 10). Answers while the Directory is switched off.
    async fn sourced_among(
        &self,
        cx: &Ctx,
        source: &str,
        ids: &[Uuid],
    ) -> Result<Vec<Uuid>, DirectoryError>;

    /// What [`DirectoryWrites::purge_source`](crate::DirectoryWrites::purge_source) would do for
    /// `source`, as a read: among the people and organizations (not merged, not erased) that
    /// `source` asserts, those no other plugin asserts are deleted and the rest are kept.
    /// `kept_by` counts each kept entity once under every other plugin that asserts it, so its
    /// numbers may add up to more than the kept totals; it is ordered by plugin id. One query per
    /// kind, in a read-only transaction; answers while the Directory is switched off.
    async fn purge_counts(&self, cx: &Ctx, source: &str) -> Result<PurgeCounts, DirectoryError>;

    /// Whether the plugin `source` asserts any person, organization or account.
    async fn has_source(&self, cx: &Ctx, source: &str) -> Result<bool, DirectoryError>;

    /// The state of the copy from the CRM.
    async fn readiness(&self, cx: &Ctx) -> Result<Readiness, DirectoryError>;
}
