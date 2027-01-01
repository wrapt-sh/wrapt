//! The domain types of ADR-0126 section 3. Records carry every column of the tables, so an
//! implementation maps them one to one; inputs carry what a writer may set.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::HumanKey;
use wrapt_core::time::Timestamp;

macro_rules! text_enum {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $($(#[$vm])* #[serde(rename = $text)] $variant),+
        }

        impl $name {
            /// The stored text.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }

            /// Parses the stored text.
            #[must_use]
            pub fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

text_enum! {
    /// Who may see a row (ADR-0009).
    Visibility {
        /// Every non-guest member.
        Org => "org",
        /// Only the principals in `acl_principals`.
        Restricted => "restricted",
    }
}

text_enum! {
    /// The core identifier kinds mirrored in this release.
    IdentifierKind {
        /// A normalised email address.
        Email => "email",
        /// A normalised domain name.
        Domain => "domain",
    }
}

text_enum! {
    /// The relation kinds.
    RelationKind {
        /// A person works at an organization.
        WorksAt => "works_at",
        /// A person or account belongs to an organization.
        BelongsTo => "belongs_to",
        /// An organization is billed as an account.
        BilledAs => "billed_as",
    }
}

text_enum! {
    /// How an assertion was made; `manual` beats every automatic method (ADR-0082).
    AssertionMethod {
        /// Entered by a person.
        Manual => "manual",
        /// Submitted through a form.
        Form => "form",
        /// A guest of a meeting (the CRM's meeting match, without the CRM).
        Meeting => "meeting",
        /// An exact domain match.
        DomainExact => "domain_exact",
        /// A trait of a product account.
        ProductTrait => "product_trait",
        /// Stripe metadata.
        StripeMetadata => "stripe_metadata",
        /// The same email address.
        EmailExact => "email_exact",
        /// The plugin's own data, set through its own field.
        Plugin => "plugin",
    }
}

text_enum! {
    /// The lifecycle of a person.
    PersonStatus {
        /// A live person.
        Active => "active",
        /// Merged into another person (`merged_into`).
        Merged => "merged",
        /// Personal values removed on request.
        Erased => "erased",
        /// In the trash (`deleted_at` is set).
        Trashed => "trashed",
    }
}

text_enum! {
    /// The lifecycle of an organization.
    OrganizationStatus {
        /// A live organization.
        Active => "active",
        /// Hidden from suggestions.
        Hidden => "hidden",
        /// Merged into another organization.
        Merged => "merged",
        /// Values removed on request.
        Erased => "erased",
        /// In the trash.
        Trashed => "trashed",
    }
}

text_enum! {
    /// The entity kinds a merge record can name.
    EntityKind {
        /// A person.
        Person => "person",
        /// An organization.
        Organization => "organization",
    }
}

text_enum! {
    /// The kinds of entity a plugin can list among the ones it asserts.
    SourceKind {
        /// A person.
        Person => "person",
        /// An organization.
        Organization => "organization",
        /// An account.
        Account => "account",
    }
}

/// An entity the asking plugin asserts, as little as the plugin needs to find out whether its own
/// row still exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceEntity {
    /// The entity id (equal to the writing plugin's own id for people and organizations).
    pub id: Uuid,
    /// The external key of an account (`<namespace>:<account id>`), `None` for the other kinds.
    pub external_key: Option<String>,
}

/// What a creation source of the asking plugin says about the address of a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStatement {
    /// The statement.
    pub id: Uuid,
    /// The person it is about.
    pub person: Uuid,
    /// The address, as the Directory keeps it.
    pub address: String,
}

/// The ADR-0003 standard columns, copied from the writing plugin's own row so that the Directory
/// mirrors them exactly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StandardColumns {
    /// Row version.
    pub version: i64,
    /// Who may see the row.
    pub visibility: Visibility,
    /// The principals of a restricted row.
    pub acl_principals: Vec<Uuid>,
    /// The data class, for example `crm.pii`.
    pub data_class: Option<String>,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
    /// Creator.
    pub created_by: Uuid,
    /// Last editor.
    pub updated_by: Uuid,
    /// How it was created (actor kind, correlation).
    pub created_via: Value,
    /// How it was last changed.
    pub updated_via: Value,
    /// Archive time.
    pub archived_at: Option<Timestamp>,
    /// Trash time.
    pub deleted_at: Option<Timestamp>,
}

/// What a plugin writes for a person: the full row, so a repeated write is a no-op.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersonUpsert {
    /// The person's id, equal to the graph entity id.
    pub id: Uuid,
    /// The `P-n` number.
    pub number: i64,
    /// The project.
    pub project_id: Uuid,
    /// The standard columns.
    pub standard: StandardColumns,
    /// The display name; `None` once erased.
    pub display_name: Option<String>,
    /// The lifecycle state.
    pub status: PersonStatus,
    /// The surviving person of a merge.
    pub merged_into: Option<Uuid>,
}

/// A stored person.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Person {
    /// The row as written.
    pub row: PersonUpsert,
    /// The plugins with a current assertion on this person, maintained by the Directory.
    pub sources: Vec<String>,
}

/// What a plugin writes for an organization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrganizationUpsert {
    /// The organization's id, equal to the graph entity id.
    pub id: Uuid,
    /// The `C-n` number.
    pub number: i64,
    /// The project.
    pub project_id: Uuid,
    /// The standard columns.
    pub standard: StandardColumns,
    /// The name.
    pub name: String,
    /// The website.
    pub website: Option<String>,
    /// The lifecycle state.
    pub status: OrganizationStatus,
    /// The surviving organization of a merge.
    pub merged_into: Option<Uuid>,
}

/// A stored organization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Organization {
    /// The row as written.
    pub row: OrganizationUpsert,
    /// The plugins with a current assertion on this organization.
    pub sources: Vec<String>,
}

/// What a plugin writes for an account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountUpsert {
    /// The project, when the source has one.
    pub project_id: Option<Uuid>,
    /// The account namespace (a product).
    pub namespace: String,
    /// The account id within the namespace; the external key is `<namespace>:<account_id>`.
    pub account_id: String,
    /// The display name.
    pub name: Option<String>,
}

/// A stored account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    /// The Directory's own id.
    pub id: Uuid,
    /// The project, when known.
    pub project_id: Option<Uuid>,
    /// The namespace.
    pub namespace: String,
    /// `<namespace>:<account_id>`.
    pub external_key: String,
    /// The display name.
    pub name: Option<String>,
    /// The plugins asserting the account.
    pub sources: Vec<String>,
}

/// An assertion that a value identifies an entity. The writer's plugin id is not a field: the
/// handle carries it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssertIdentifier {
    /// The project.
    pub project_id: Uuid,
    /// The entity the value identifies.
    pub entity_id: Uuid,
    /// The kind.
    pub kind: IdentifierKind,
    /// The normalised value, as `wrapt-identifiers` produces it.
    pub value: String,
    /// The matching key for emails.
    pub match_key: Option<String>,
    /// Whether it is the entity's primary value of this kind.
    pub is_primary: bool,
    /// How it was asserted.
    pub method: AssertionMethod,
    /// Confidence between 0 and 1, when the method is automatic.
    pub confidence: Option<f32>,
    /// Evidence for the decision; never personal text.
    pub evidence: Value,
    /// The data class of the asserted value.
    pub data_class: Option<String>,
}

/// What an identifier assertion did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssertOutcome {
    /// A new owner row and assertion.
    Added,
    /// The value already identified this entity: an assertion was added or refreshed.
    Supported,
    /// The value belongs to another entity; nothing was added and a decision was recorded.
    Conflict {
        /// The current owner; not told to a plugin that runs as a program of its own.
        owner: Option<Uuid>,
    },
}

/// Withdraws this plugin's assertion of an identifier value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetractIdentifier {
    /// The project.
    pub project_id: Uuid,
    /// The kind.
    pub kind: IdentifierKind,
    /// The normalised value.
    pub value: String,
}

/// An assertion that two entities are related.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssertRelation {
    /// The project.
    pub project_id: Uuid,
    /// The kind.
    pub kind: RelationKind,
    /// The source entity.
    pub from_id: Uuid,
    /// The target entity.
    pub to_id: Uuid,
    /// How it was asserted.
    pub method: AssertionMethod,
    /// Confidence between 0 and 1.
    pub confidence: Option<f32>,
    /// Evidence; never personal text.
    pub evidence: Value,
    /// The data class.
    pub data_class: Option<String>,
    /// When it started, when the source knows.
    pub valid_from: Option<Timestamp>,
}

/// Withdraws this plugin's assertion of a relation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetractRelation {
    /// The project.
    pub project_id: Uuid,
    /// The kind.
    pub kind: RelationKind,
    /// The source entity.
    pub from_id: Uuid,
    /// The target entity.
    pub to_id: Uuid,
    /// When it ended, when the source knows.
    pub valid_to: Option<Timestamp>,
}

/// A merge to mirror before the Directory's own merges exist (the plugin's `merge_record`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeMirror {
    /// The writing plugin's merge record id.
    pub id: Uuid,
    /// The project.
    pub project_id: Uuid,
    /// The kind of entity.
    pub entity: EntityKind,
    /// The merged-away entity.
    pub from_id: Uuid,
    /// Its key, when the merge was read from the Directory.
    #[serde(default)]
    pub from_ref: Option<String>,
    /// The survivor.
    pub into_id: Uuid,
    /// Its key, when the merge was read from the Directory.
    #[serde(default)]
    pub into_ref: Option<String>,
    /// Both rows before the merge.
    pub snapshot: Value,
    /// What moved.
    pub moved: Value,
    /// The choices made.
    pub choices: Value,
    /// Who merged.
    pub actor: Uuid,
    /// When.
    pub at: Timestamp,
    /// Until when the merge can be undone.
    pub undo_until: Option<Timestamp>,
    /// When the merge was undone, `None` while it stands. A plugin that applies merges skips a
    /// record that is already undone: it was off through both the merge and its undo.
    #[serde(default)]
    pub undone_at: Option<Timestamp>,
}

/// A merge the Directory performs (ADR-0126 section 8, DR5b): the loser becomes a tombstone that
/// points at the survivor, its identifiers and relations move, the graph merges the two `P`/`C`
/// rows and the Directory emits `directory.person.merged` or `directory.organization.merged`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeEntities {
    /// Whether two people or two organizations merge.
    pub kind: EntityKind,
    /// The entity that goes.
    pub loser: Uuid,
    /// The entity that stays.
    pub survivor: Uuid,
    /// The id of the merge record: the plugin that starts the merge passes its own record's id, so
    /// both records share one id and every consumer is idempotent by it.
    pub merge_record: Uuid,
    /// The choices made (field choices, deal survivors), kept with the record.
    pub choices: Value,
}

/// Which side of a merge a field is taken from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeSide {
    /// The entity that goes (the loser).
    From,
    /// The entity that stays (the survivor): what a merge does without a choice.
    Into,
}

/// The field choices of a merge started in the Directory (sides only, never values). A field
/// left `None` keeps the survivor's value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeChoices {
    /// A person's display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<MergeSide>,
    /// A person's primary email: `From` makes the loser's primary email the survivor's primary
    /// one (the other stays as another identifier).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_email: Option<MergeSide>,
    /// An organization's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<MergeSide>,
}

/// What a merge did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeDone {
    /// The merge record.
    pub merge_record: Uuid,
    /// The key of the entity that went (`P-12`).
    pub loser_ref: String,
    /// The key of the entity that stays.
    pub survivor_ref: String,
}

/// A position in the order of [`DirectoryReads::merges_since`](crate::DirectoryReads): the record's
/// time and id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeWatermark {
    /// `at` of the last record handled.
    pub at: Timestamp,
    /// Its id (the tie-breaker).
    pub id: Uuid,
}

impl MergeMirror {
    /// The record's position in the order of `merges_since`.
    #[must_use]
    pub const fn watermark(&self) -> MergeWatermark {
        MergeWatermark {
            at: self.at,
            id: self.id,
        }
    }
}

/// One thing an undo left as it is now, because it changed after the merge (ids and the reason
/// only; never a value).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptRow {
    /// `identifier`, `identifier_assertion`, `relation`, `relation_assertion`, `graph_link`,
    /// `attribute` (a field a plugin added) or `field`.
    pub table: String,
    /// The row, for every table but `attribute` and `field`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
    /// The field (`display_name`, `name`, `sources`), for `field`; its key, for `attribute`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// `changed_after_merge` or `deleted_after_merge`.
    pub reason: String,
}

/// How many rows an undo brought back, by kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmergeCounts {
    /// Identifier rows reopened on the entity that went.
    pub identifiers: i64,
    /// Identifier and relation assertions reopened.
    pub assertions: i64,
    /// Relation rows reopened.
    pub relations: i64,
    /// Graph links moved back or re-inserted.
    pub graph_links: i64,
    /// Graph aliases moved back to the entity that went.
    pub aliases: i64,
    /// Fields of plugins given back to the entity that went.
    #[serde(default)]
    pub attributes: i64,
}

/// What an undo did (ids and counts only, no values).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmergeDone {
    /// The merge record that was undone.
    pub merge_record: Uuid,
    /// The key of the entity that came back (`P-12`).
    pub from_ref: String,
    /// The key of the survivor.
    pub into_ref: String,
    /// What was left as it is now.
    pub kept: Vec<KeptRow>,
    /// What was restored.
    pub restored: UnmergeCounts,
}

/// A merge that was undone, as a plugin's reconciler reads it
/// ([`DirectoryReads::unmerges_since`](crate::DirectoryReads)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmergeMirror {
    /// The merge record.
    pub merge_record: Uuid,
    /// The project of the merge.
    pub project_id: Uuid,
    /// The kind of entity.
    pub kind: EntityKind,
    /// The entity that came back.
    pub from_id: Uuid,
    /// Its key.
    pub from_ref: String,
    /// The survivor.
    pub into_id: Uuid,
    /// Its key.
    pub into_ref: String,
    /// When the merge was undone.
    pub undone_at: Timestamp,
}

impl UnmergeMirror {
    /// The undo's position in the order of `unmerges_since` (`at` is `undone_at`).
    #[must_use]
    pub const fn watermark(&self) -> MergeWatermark {
        MergeWatermark {
            at: self.undone_at,
            id: self.merge_record,
        }
    }
}

/// A stored identifier owner row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Identifier {
    /// The row id.
    pub id: Uuid,
    /// The project.
    pub project_id: Uuid,
    /// The kind, as stored (core kinds and `<plugin>.<kind>`).
    pub kind: String,
    /// The normalised value; absent in an export of an erased entity.
    pub value: String,
    /// The owner.
    pub entity_id: Uuid,
    /// Primary flag.
    pub is_primary: bool,
    /// Start of the link.
    pub valid_from: Timestamp,
    /// End of the link; `None` while current.
    pub valid_to: Option<Timestamp>,
}

/// A stored relation owner row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Relation {
    /// The row id.
    pub id: Uuid,
    /// The project.
    pub project_id: Uuid,
    /// The kind.
    pub kind: RelationKind,
    /// The source entity.
    pub from_id: Uuid,
    /// The target entity.
    pub to_id: Uuid,
    /// Start.
    pub valid_from: Timestamp,
    /// End; `None` while current.
    pub valid_to: Option<Timestamp>,
}

/// One plugin's assertion of an identifier or relation, current or historical.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssertionRecord {
    /// The identifier or relation it supports.
    pub subject_id: Uuid,
    /// The asserting plugin.
    pub source_plugin: String,
    /// The method, as stored.
    pub method: String,
    /// Confidence.
    pub confidence: Option<f32>,
    /// Evidence.
    pub evidence: Value,
    /// The actor.
    pub asserted_by: Option<Uuid>,
    /// The data class.
    pub data_class: Option<String>,
    /// Start.
    pub valid_from: Timestamp,
    /// End; `None` while current.
    pub valid_to: Option<Timestamp>,
}

/// A recorded decision (a resolver decision or an identifier conflict).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionRecord {
    /// The row id.
    pub id: Uuid,
    /// The project.
    pub project_id: Uuid,
    /// What was decided on (`email`, `domain`, `meeting`, ...).
    pub subject_kind: String,
    /// The subject key.
    pub subject_key: String,
    /// The deciding caller.
    pub caller: String,
    /// The rule that fired.
    pub rule: String,
    /// The resulting entity ref.
    pub result_ref: Option<String>,
    /// When.
    pub at: Timestamp,
}

/// A stored merge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeRecord {
    /// The mirrored merge.
    pub merge: MergeMirror,
}

text_enum! {
    /// What a normalisation rule says about a domain (ADR-0082).
    DomainRuleKind {
        /// A free-mail provider: never an organization.
        FreeMail => "free_mail",
        /// A disposable-address provider.
        Disposable => "disposable",
        /// The workspace's own domain.
        Internal => "internal",
        /// A service domain such as a calendar or conferencing host.
        Ignored => "ignored",
    }
}

text_enum! {
    /// Why a resolution gave the answer it gave. The same rules as the CRM's `MatchRule`, without
    /// `created` (the Directory resolver creates nothing).
    ResolveRule {
        /// A free-mail domain; never an organization.
        FreeMail => "free_mail",
        /// A disposable domain.
        Disposable => "disposable",
        /// One of the workspace's own domains.
        Internal => "internal",
        /// A service domain.
        Ignored => "ignored",
        /// A hand-made override.
        Override => "override",
        /// The domain is one of an organization's domains.
        DomainExact => "domain_exact",
        /// The address is held by a person.
        EmailExact => "email_exact",
        /// The address matched after normalisation.
        EmailNormalised => "email_normalised",
        /// A business domain no organization holds.
        UnknownBusinessDomain => "unknown_business_domain",
        /// The address belongs to an erased person.
        Erased => "erased",
        /// Nothing matched.
        NoMatch => "no_match",
        /// The creation source is switched off, or was when this arrived: nothing was looked up.
        SourceOff => "source_off",
    }
}

/// A person or an organization to register with the graph (ADR-0126 sections 2 and 15, DR5b): the
/// Directory owns the `P` and `C` prefixes, so it draws the number and writes the graph row with
/// module `directory`. The fields mirror the graph's own entity input plus the project; the
/// caller writes the Directory row afterwards (`upsert_person`, `upsert_organization`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegisterEntity {
    /// The id the caller uses for its own row too.
    pub id: Uuid,
    /// A person (`P`) or an organization (`C`).
    pub kind: EntityKind,
    /// The title shown in chips and backlinks.
    pub title: String,
    /// The state label of the chip.
    pub chip_state: Option<String>,
    /// The home project.
    pub project_id: Option<Uuid>,
    /// Who can see it.
    pub visibility: Visibility,
    /// The principals of a restricted entity.
    pub acl_principals: Vec<Uuid>,
    /// The data class gating its content.
    pub data_class: Option<DataClass>,
}

/// What registering an entity returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredEntity {
    /// The key the graph drew (`P-12`, `C-7`).
    pub key: HumanKey,
}

/// When [`DirectoryWrites::ensure_person`](crate::DirectoryWrites::ensure_person) may create a
/// person (the CRM's `CreatePolicy`, ADR-0126 section 5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreationPolicy {
    /// Only look and assert; create nothing.
    Never,
    /// Create when the address's domain resolves to an organization the Directory knows.
    IfOrgKnown,
    /// Create for any address that is not erased and not an internal, ignored or disposable
    /// domain; the `works_at` relation follows only when the domain resolves to an
    /// organization.
    Always,
    /// Create as [`Always`](Self::Always) while an administrator has the creation source
    /// switched on (ADR-0126 section 6). While it is off, and for what arrived before it was
    /// switched on, nothing is looked up or asserted, so nothing differs from a caller that did
    /// not ask. The same holds while the caller's plugin is not enabled. Both are read in the
    /// caller's transaction and stay as they are until it ends. While a plugin is being changed
    /// the call fails with [`DirectoryError::Transient`](crate::DirectoryError::Transient) and
    /// does not wait. A person who is known already gains nothing.
    IfSourceEnabled {
        /// The source, one the caller's plugin declares.
        source: String,
        /// When what the caller reports arrived.
        arrival: SourceArrival,
        /// What the source keeps with the address, an object: ids, sites, touches and times, as
        /// its statement says; never a value the statement does not name. The Directory adds
        /// which source it is, so that the plugin finds the statement again when it has to end
        /// ([`source_statements_after`](crate::DirectoryWrites::source_statements_after)).
        evidence: Value,
    },
}

/// When what a creation source reports arrived. A plugin may look at the same thing many times
/// (a nightly mapping, a meeting matched again), so the time says whether it is new.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceArrival {
    /// It happened then. Switching a source on affects only what arrives afterwards.
    At(Timestamp),
    /// It existed before, and an administrator asked for the earlier ones too.
    Backfill,
}

/// Which organization [`EnsurePerson`] links a new person to (and whether the domain rules
/// apply). Callers differ in what the CRM does for them: the web intake and Meetings resolve the
/// organization by the address's domain, a meeting's own override names one, and Campaigns'
/// `ensure_person` links none and applies no domain rule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganizationLink {
    /// The organization that holds the address's domain, under the workspace domains, the domain
    /// rules and the overrides (an internal, ignored or disposable domain creates nothing).
    #[default]
    ByDomain,
    /// This organization, whatever the domain says (a meeting's override); no domain rule applies.
    Forced(Uuid),
    /// No organization is looked up or linked and no domain rule applies.
    None,
}

/// A request to find or create the person of an address, under the CRM's rules, without the CRM
/// (design D6). The caller's plugin id is the `source_plugin` of everything it asserts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnsurePerson {
    /// The project.
    pub project: Uuid,
    /// The address, as written.
    pub email: String,
    /// The name to give a new person; the local part of the address when absent or blank.
    pub display_name: Option<String>,
    /// Whether a person may be created.
    pub policy: CreationPolicy,
    /// How the caller asserts the address and the `works_at` relation.
    pub method: AssertionMethod,
    /// The organization to link and whether the domain rules apply.
    pub organization: OrganizationLink,
}

/// The person [`ensure_person`](crate::DirectoryWrites::ensure_person) found or created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnsuredPerson {
    /// The id (the graph entity id).
    pub id: Uuid,
    /// The `P-n` number.
    pub number: i64,
    /// Whether this call created the person.
    pub created: bool,
}

/// What [`ensure_person`](crate::DirectoryWrites::ensure_person) did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ensured {
    /// The person, or `None` when the address is erased, the policy forbade creating or the
    /// found person is not readable.
    pub person: Option<EnsuredPerson>,
    /// The organization of the address's domain, if one is known.
    pub organization: Option<crate::ResolvedRef>,
    /// The rule that decided.
    pub rule: ResolveRule,
}

/// A request to find or create the organization of a domain from a creation source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnsureOrganization {
    /// The project.
    pub project: Uuid,
    /// The domain as written, or an address at it (nothing of the address is kept).
    pub hint: String,
    /// The name to give a new organization; the domain when blank.
    pub name: String,
    /// The creation source, one the caller's plugin declares.
    pub source: String,
    /// When the customer, or whatever names the organization, arrived.
    pub arrival: SourceArrival,
    /// What the source keeps with the domain: ids and times, as its statement says.
    pub evidence: Value,
}

/// What [`ensure_organization`](crate::DirectoryWrites::ensure_organization) did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnsuredOrganization {
    /// The organization, or `None` when the source is off or the domain is no business domain of
    /// its own.
    pub organization: Option<crate::ResolvedRef>,
    /// Whether this call created it.
    pub created: bool,
    /// The rule that decided.
    pub rule: ResolveRule,
}

/// The person or organization a plugin is about to create by its own rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimRecord {
    /// The project.
    pub project: Uuid,
    /// A person or an organization.
    pub kind: EntityKind,
    /// The title it gets.
    pub title: String,
    /// Its addresses or domains, normalised.
    pub values: Vec<String>,
    /// The matching keys of its addresses.
    pub match_keys: Vec<String>,
}

/// The record a plugin [claimed](crate::DirectoryWrites::claim_source_made).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimedRecord {
    /// The id (the graph entity id).
    pub id: Uuid,
    /// The number of its key.
    pub number: i64,
}

/// What [`trash_person`](crate::DirectoryWrites::trash_person) did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrashOutcome {
    /// No other plugin asserts the person: the Directory's person is trashed and the Directory's
    /// trash rule owns the 30 days.
    Trashed,
    /// Another plugin still asserts the person: the deleting plugin's assertions and source are
    /// retracted and the person (and its graph entity) stays active.
    Kept,
}
