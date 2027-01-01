//! The write side of the Directory: the in-transaction handle of ADR-0126 section 2.

use uuid::Uuid;
use wrapt_core::Timestamp;

use crate::{
    AccountUpsert, AssertIdentifier, AssertOutcome, AssertRelation, ClaimRecord, ClaimedRecord,
    DirectoryError, DomainRule, EnsureOrganization, EnsurePerson, Ensured, EnsuredOrganization,
    IdentifiedEntity, MatchOverride, MergeDone, MergeEntities, MergeMirror, OrganizationUpsert,
    PersonUpsert, PlaceIdentifier, RegisterEntity, RegisteredEntity, RetractIdentifier,
    RetractRelation, RuleSet, SourceEntity, SourceKind, SourceStatement, TrashOutcome,
};

/// Writes into the Directory inside the caller's own database transaction. A handle is bound to
/// one plugin: its id becomes the `source_plugin` of every assertion, and a caller never passes
/// a namespace. Every method takes the caller's `wrapt_db::Tx` type-erased (this crate has no
/// database dependency) and fails with [`DirectoryError::NotATransaction`] for anything else.
/// While the purge fence is set, every method except [`mark_erased`](Self::mark_erased),
/// [`forget_identifiers`](Self::forget_identifiers), [`purge_entity`](Self::purge_entity),
/// [`purge_source`](Self::purge_source) and [`present_entities`](Self::present_entities) fails
/// with [`DirectoryError::Fenced`]. Upserts write the full row and change nothing when it is equal.
#[wrapt_core::contract(
    in_process = "works in the caller's transaction, and its locks last as long as that"
)]
#[async_trait::async_trait]
pub trait DirectoryWrites: Send + Sync {
    /// Registers a person or an organization with the graph (DR5b: the Directory owns the `P` and
    /// `C` prefixes): draws the next number and writes the graph row with module `directory`, in
    /// the caller's transaction. The caller then writes the Directory row. Fails with
    /// [`DirectoryError::Unavailable`] on a handle that was not built with the platform's graph.
    async fn register_entity(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        entity: &RegisterEntity,
    ) -> Result<RegisteredEntity, DirectoryError>;

    /// Finds or creates the person of an address under the CRM's rules, without the CRM (DR5b
    /// design D6): the erasure guard first (the ledgers the composition root configured), the
    /// organization of the address's domain by the CRM's rules (workspace domains, domain rules,
    /// overrides), the existing person by exact address then by normalised key, else a new person
    /// when [`CreationPolicy`](crate::CreationPolicy) allows. An existing person gets the caller's
    /// assertions; a new one is registered, written with the caller as its only source and
    /// reverse-written as the legacy rows the previous release reads, unadopted. It never creates
    /// an organization. A record only a creation source made is unknown to the policies that
    /// always apply; one of them that would have created the person takes it over. Takes
    /// [`MERGE_ERASURE_LOCK`](crate::MERGE_ERASURE_LOCK) shared first, so the caller holds no
    /// row lock yet. Fails with [`DirectoryError::Unavailable`] for a caller without a
    /// delegation or a writer without the resolver configuration.
    async fn ensure_person(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        request: &EnsurePerson,
    ) -> Result<Ensured, DirectoryError>;

    /// Finds or creates the organization of a business domain from a creation source of the
    /// caller's plugin (ADR-0126 section 6): only while the plugin is enabled and an administrator
    /// has the source switched on (as for a person, a plugin change under way is
    /// [`DirectoryError::Transient`]), never for a free-mail, disposable, internal or ignored domain, and with the caller as
    /// its only source. An organization that is known already gains nothing. It is the only way
    /// a plugin other than the one that manages organizations creates one.
    async fn ensure_organization(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        request: &EnsureOrganization,
    ) -> Result<EnsuredOrganization, DirectoryError>;

    /// Since when an administrator has a creation source of the caller's plugin switched on;
    /// `None` while it creates nothing. A plugin that has to look for arrivals asks this first
    /// and reads nothing while the source is off.
    async fn source_on_since(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        source: &str,
    ) -> Result<Option<wrapt_core::Timestamp>, DirectoryError>;

    /// Which of `ids` exist only because a creation source made them, with the source: no rule
    /// that always applies would have created them, and no plugin has taken them over. A plugin
    /// that runs as a program of its own gets an empty name for the source of another plugin.
    async fn source_made(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        ids: &[Uuid],
    ) -> Result<std::collections::BTreeMap<Uuid, String>, DirectoryError>;

    /// Makes a record a creation source made an ordinary one, because the caller creates it by
    /// its own rules: it loses the mark and the data class of the source. Does nothing for
    /// another record.
    async fn take_over(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        id: Uuid,
    ) -> Result<(), DirectoryError>;

    /// Before the caller creates a record: the one that only a creation source made and that
    /// holds one of its addresses or domains, made an ordinary one with the caller's title. The
    /// unadopted legacy rows of it are gone, so the caller writes its own with this id and number
    /// instead of registering a new entity. `None` when there is none.
    async fn claim_source_made(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        claim: &ClaimRecord,
    ) -> Result<Option<ClaimedRecord>, DirectoryError>;

    /// Inserts or updates a person (mirroring the writer's row and standard columns).
    async fn upsert_person(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        person: &PersonUpsert,
    ) -> Result<(), DirectoryError>;

    /// Inserts or updates an organization.
    async fn upsert_organization(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        organization: &OrganizationUpsert,
    ) -> Result<(), DirectoryError>;

    /// Inserts or updates an account and returns its Directory id.
    async fn upsert_account(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        account: &AccountUpsert,
    ) -> Result<Uuid, DirectoryError>;

    /// Asserts that a value identifies an entity. The existing owner stays when the value
    /// belongs to another entity; the conflict is recorded as a decision.
    async fn assert_identifier(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        assertion: &AssertIdentifier,
    ) -> Result<AssertOutcome, DirectoryError>;

    /// Withdraws this plugin's assertion; the owner row closes with its last assertion.
    async fn retract_identifier(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        retraction: &RetractIdentifier,
    ) -> Result<(), DirectoryError>;

    /// Asserts a relation.
    async fn assert_relation(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        assertion: &AssertRelation,
    ) -> Result<(), DirectoryError>;

    /// Withdraws this plugin's assertion of a relation.
    async fn retract_relation(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        retraction: &RetractRelation,
    ) -> Result<(), DirectoryError>;

    /// Records a relation that already ended, so the Directory knows the link existed (an account
    /// the CRM unlinked before the copy started): a closed relation and this plugin's closed
    /// assertion, ending at `ended`. Does nothing when the Directory holds any relation, current
    /// or closed, between the two entities.
    async fn record_closed_relation(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        relation: &AssertRelation,
        ended: Timestamp,
    ) -> Result<(), DirectoryError>;

    /// Makes this plugin's identifier assertions of `kind` on `entity` exactly `values`: asserts
    /// the given ones, retracts its other current ones. It never touches other plugins' rows.
    async fn sync_identifiers(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        entity: Uuid,
        kind: crate::IdentifierKind,
        values: &[AssertIdentifier],
    ) -> Result<(), DirectoryError>;

    /// Puts values of the identifier kinds this plugin declared (ADR-0126 section 7) where they
    /// belong now, and answers how many moved. Only the plugin writes its kinds, so a value that
    /// another record of the project holds moves to the named one; nothing conflicts. Fails with
    /// [`DirectoryError::Invalid`] for a kind this plugin did not declare or a value that does not
    /// have the declared form. A call that fails, for whatever reason, has written nothing.
    async fn place_identifiers(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        placements: &[PlaceIdentifier],
    ) -> Result<u64, DirectoryError>;

    /// Deletes values of a kind this plugin declared, their history included: an erasure, or the
    /// end of the plugin's own retention.
    async fn forget_identifiers(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        kind: &str,
        values: &[String],
    ) -> Result<(), DirectoryError>;

    /// The addresses of people that the creation sources of this plugin wrote (ADR-0126 section
    /// 10), after `after` in id order, ended ones and those of a record another plugin took over
    /// included. The plugin compares them with the data they came from and ends the others
    /// ([`end_source_statements`](Self::end_source_statements)) in the same transaction, which
    /// holds them until it ends. Takes [`MERGE_ERASURE_LOCK`](crate::MERGE_ERASURE_LOCK) shared
    /// first, so the caller holds no row lock yet.
    async fn source_statements_after(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<SourceStatement>, DirectoryError>;

    /// Deletes statements of this plugin's creation sources with their evidence, and what
    /// followed from them: an address nobody else names goes, and where the person works ends
    /// with the last address the sources named. The statements of other plugins and of this
    /// plugin's other rules stay, and so does the record, without this plugin among its sources
    /// when nothing else of it is left. Answers how many ended.
    async fn end_source_statements(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        ids: &[Uuid],
    ) -> Result<u64, DirectoryError>;

    /// The live records a kind this plugin declared can identify, after `after` in id order, each
    /// with what the plugin matches on and the values of `kind` it has now. One query.
    async fn identified_after(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        kind: &str,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<IdentifiedEntity>, DirectoryError>;

    /// The values of a kind this plugin declared, ended ones included, after `after` in value
    /// order: what a plugin compares with its own data to forget what it no longer has.
    async fn identifier_values_after(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        kind: &str,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<String>, DirectoryError>;

    /// Sets the fields this plugin declared (ADR-0126 section 7) on a person, an organization or
    /// an account; a `null` removes one. Values follow the declared type. Answers whether anything
    /// changed. Fails with [`DirectoryError::Invalid`] naming the fields, never a value, and
    /// writes nothing then.
    async fn write_attributes(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        entity: Uuid,
        values: &std::collections::BTreeMap<String, serde_json::Value>,
    ) -> Result<bool, DirectoryError>;

    /// Makes this plugin's relation assertions of `kind` from `from` exactly `targets`.
    async fn sync_relations(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        from: Uuid,
        kind: crate::RelationKind,
        targets: &[AssertRelation],
    ) -> Result<(), DirectoryError>;

    /// Merges two people or two organizations inside the caller's transaction (ADR-0126 section 8,
    /// DR5b): locks both rows in id order, refuses a loser or survivor that is merged, erased or
    /// trashed, of another project or visible to different people, moves identifiers and
    /// relations (closing the loser's rows, keeping each source's assertion), merges the two graph
    /// rows, turns the loser into a tombstone, writes the merge record with the id in `merge` and
    /// emits `directory.person.merged` or `directory.organization.merged`. Plugin facets are not
    /// touched: each plugin moves its own from the event. Fails with
    /// [`DirectoryError::NotFound`] when the Directory holds no row for either end.
    async fn merge(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        merge: &MergeEntities,
    ) -> Result<MergeDone, DirectoryError>;

    /// Records a merge of the writing plugin (until the Directory owns merges). It touches no
    /// entity: the status and redirect of both ends come from their own upserts.
    async fn mirror_merge(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        merge: &MergeMirror,
    ) -> Result<(), DirectoryError>;

    /// Marks an entity erased and drops its personal values and identifiers. Idempotent; works
    /// while the fence is set.
    async fn mark_erased(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        entity: Uuid,
    ) -> Result<(), DirectoryError>;

    /// Mirrors a hard delete: retracts this plugin's assertions on the entity and deletes its
    /// rows when no other source remains. An organization that stood in the trash and that another
    /// plugin asserts is active again, with its graph entity. Works while the fence is set.
    async fn purge_entity(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        entity: Uuid,
    ) -> Result<(), DirectoryError>;

    /// Deletes every assertion of this plugin and the entities left with no source. Exempt from
    /// the gate and the fence; used by the plugin's own purge.
    ///
    /// It takes [`MERGE_ERASURE_LOCK`](crate::MERGE_ERASURE_LOCK) shared as its first statement,
    /// before it changes a row, so call it first in a transaction of its own: a running C15
    /// erasure (which holds the lock exclusively) makes it wait, and the two never deadlock.
    async fn purge_source(&self, tx: &mut (dyn std::any::Any + Send))
    -> Result<(), DirectoryError>;

    /// Which of `ids` the Directory still holds a person, organization or account row for. A
    /// read in the caller's transaction that works while the fence is set: the plugin purge asks
    /// it after [`purge_source`](Self::purge_source) which entities another plugin kept alive
    /// (their graph entities must stay), and the person trash which person the Directory still
    /// holds.
    async fn present_entities(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        ids: &[Uuid],
    ) -> Result<Vec<Uuid>, DirectoryError>;

    /// The plugin deleted the person (`person.status` is `Trashed`, release R2, ADR-0126 section
    /// 10). When another plugin still asserts the person, this plugin's assertions and its source
    /// are retracted and the person stays as it is ([`TrashOutcome::Kept`]: the graph entity must
    /// stay active too). Otherwise the row is written as trashed with this plugin as its source
    /// and its assertions kept, so nobody can claim its identifiers and a restore (an active
    /// [`upsert_person`](Self::upsert_person)) brings it back; the Directory's trash rule purges
    /// it ([`TrashOutcome::Trashed`]).
    async fn trash_person(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        person: &PersonUpsert,
    ) -> Result<TrashOutcome, DirectoryError>;

    /// The plugin deleted the organization (`organization.status` is `Trashed`): the rule of
    /// [`trash_person`](Self::trash_person). When another plugin still asserts it, this plugin's
    /// assertions and its source are retracted and the organization and its graph entity stay
    /// active ([`TrashOutcome::Kept`]). The Directory remembers that the plugin holds it in its
    /// trash: until an active [`upsert_organization`](Self::upsert_organization) restores it or
    /// [`purge_entity`](Self::purge_entity) ends the trash, the plugin's relations to it are not
    /// written, and a purge of the last plugin that asserts it hands it to this plugin's trash.
    /// Otherwise the row is written as trashed with this plugin as its source and its assertions
    /// kept ([`TrashOutcome::Trashed`]: the caller deletes the graph entity).
    async fn trash_organization(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        organization: &OrganizationUpsert,
    ) -> Result<TrashOutcome, DirectoryError>;

    /// Records that the copy from this plugin's existing rows is complete.
    async fn mark_backfill_complete(
        &self,
        tx: &mut (dyn std::any::Any + Send),
    ) -> Result<(), DirectoryError>;

    /// Whether the copy from this plugin's existing rows has to run: it never completed, or a
    /// full drift check after the last completion found rows that differ (rows a previous binary
    /// wrote without the mirror). A read in the caller's transaction; the back-fill job asks it
    /// before every run.
    async fn backfill_needed(
        &self,
        tx: &mut (dyn std::any::Any + Send),
    ) -> Result<bool, DirectoryError>;

    /// A page of the entities of `kind` this plugin asserts, in id order after `after`. Lets the
    /// plugin find Directory rows its own table no longer has (a hard delete by a binary that did
    /// not write the Directory). A read in the caller's transaction.
    async fn source_entities_after(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        kind: SourceKind,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<SourceEntity>, DirectoryError>;

    /// Inserts or updates a domain rule by its pattern (plan DR4 task 7).
    async fn upsert_domain_rule(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        rule: &DomainRule,
    ) -> Result<(), DirectoryError>;

    /// Deletes a domain rule. Works while the fence is set (an erasure must not wait for it).
    async fn delete_domain_rule(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        pattern: &str,
    ) -> Result<(), DirectoryError>;

    /// Inserts or updates a match override by its id; another row of the same subject in the
    /// same project goes (the subject is unique).
    async fn upsert_match_override(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        row: &MatchOverride,
    ) -> Result<(), DirectoryError>;

    /// Deletes a match override by id. Works while the fence is set (the erasure of an address
    /// deletes its overrides).
    async fn delete_match_override(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        id: Uuid,
    ) -> Result<(), DirectoryError>;

    /// Makes the Directory's rules and overrides exactly `rules` (the CRM is the only writer in
    /// DR4, so rows it no longer has are removed) and records that the copy is complete
    /// (`rules_copied_at`). Idempotent.
    async fn copy_rules(
        &self,
        tx: &mut (dyn std::any::Any + Send),
        rules: &RuleSet,
    ) -> Result<(), DirectoryError>;

    /// Whether the rules copy has to run: it never ran, or a full drift check after it found
    /// differences. A read in the caller's transaction.
    async fn rules_copy_needed(
        &self,
        tx: &mut (dyn std::any::Any + Send),
    ) -> Result<bool, DirectoryError>;
}
