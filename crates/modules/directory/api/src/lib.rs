//! The Directory contract (ADR-0126 sections 2 to 4): the module id, the domain types (people,
//! organizations, accounts, identifiers and relations with their per-plugin assertions), the error
//! type and the two traits other plugins use, [`DirectoryWrites`] inside the caller's own
//! transaction and [`DirectoryReads`] on its own. This crate has no database or HTTP dependency
//! (ADR-0002), so the caller's transaction travels type-erased.
#![warn(missing_docs)]

mod backfill;
mod error;
mod events;
mod exports;
mod extensions;
mod lock;
mod merges;
mod mirror;
mod plugins;
mod reads;
mod resolver;
mod rules;
mod search;
mod types;
mod writes;

pub use backfill::{BackfillCandidate, BackfillCandidates, BackfillPage, BackfillRequest};
pub use error::DirectoryError;
pub use events::{
    EntityCreatedV1, EntityErasedV1, EntityMergedV1, EntityUnmergedV1, EntityUpdatedV1,
    IdentifierAssertedV1, IdentifierRetractedV1, RelationAssertedV1, RelationRetractedV1,
};
pub use exports::{
    AccountCompanyRow, CompanyBaseRow, CompanyDomainRow, DirectoryDimensionsPurge,
    DirectoryExports, ExportBatch, ExportCompanyStatus, ExportPage, MAX_EXPORT_PAGE, PersonKeyRow,
    ProjectCompanyDomainRow, RedirectRow,
};
pub use extensions::{
    IdentifiedEntity, PlaceIdentifier, SectionField, SectionProvider, SectionValue,
};
pub use lock::MERGE_ERASURE_LOCK;
pub use merges::DirectoryMerges;
pub use mirror::{MirrorSelect, MirrorSource, MirroredLink, OrganizationMirror, PersonMirror};
pub use plugins::{PluginLabel, PluginLabels};
pub use reads::{
    Changed, DirectoryReads, Lineage, PurgeCounts, PurgeKeeper, Readiness, RemoteDirectoryReads,
    Watermark, serve_directory_reads,
};
pub use resolver::{
    DirectoryResolver, EntityLookup, ErasedLedger, ErasedProbe, KeyedOrganization, KeyedPerson,
    MAX_BRIEFS, MeetingOverride, OrganizationBrief, OrganizationResolution, PersonResolution,
    ProjectFilter, ResolvedRef, SentErasedProbe,
};
pub use rules::{DomainRule, MatchOverride, RuleSet};
pub use search::{OrganizationSearchFacets, PersonSearchFacets, SearchFacets};
pub use types::{
    Account, AccountUpsert, AssertIdentifier, AssertOutcome, AssertRelation, AssertionMethod,
    AssertionRecord, ClaimRecord, ClaimedRecord, CreationPolicy, DecisionRecord, DomainRuleKind,
    EnsureOrganization, EnsurePerson, Ensured, EnsuredOrganization, EnsuredPerson, EntityKind,
    Identifier, IdentifierKind, KeptRow, MergeChoices, MergeDone, MergeEntities, MergeMirror,
    MergeRecord, MergeSide, MergeWatermark, Organization, OrganizationLink, OrganizationStatus,
    OrganizationUpsert, Person, PersonStatus, PersonUpsert, RegisterEntity, RegisteredEntity,
    Relation, RelationKind, ResolveRule, RetractIdentifier, RetractRelation, SourceArrival,
    SourceEntity, SourceKind, SourceStatement, StandardColumns, TrashOutcome, UnmergeCounts,
    UnmergeDone, UnmergeMirror, Visibility,
};
pub use writes::DirectoryWrites;

/// The module id, the plugin id and the schema name.
pub const MODULE: &str = "directory";
