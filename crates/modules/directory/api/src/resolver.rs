//! The Directory resolver (ADR-0126 sections 3 and 8, plan DR4): the reads callers need so they
//! can work while the CRM is off. Every answer equals the CRM's for the same input and the same
//! caller, because the Directory holds the same rows (same ids, numbers, standard columns,
//! identifiers, rules) and applies the same visibility predicate.
//!
//! **Authorization.** Until DR5b the people and organizations still belong to the CRM module for
//! authorization (design D2): the implementation filters rows with the visibility predicate of
//! the module its composition root names (`crm`) for the caller's principal, exactly as the CRM
//! does. The caller still checks module access once (`module_access(cx, Read)` of the CRM's
//! adapter) and may check each returned row's standard columns again.
//!
//! **Project.** Resolutions take the project: the Default project while the caller's principal
//! reaches every project (isolation off, or the system), else the one project the principal's
//! registry lookup for the module `crm` names. Keyed reads and listings carry no project term of
//! their own, as the CRM's: the predicate's project term of the principal does the scoping.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;

use crate::{DirectoryError, Organization, Person, ResolveRule};

/// The most keys one [`DirectoryResolver::organization_briefs`] call takes (the CRM's limit).
pub const MAX_BRIEFS: usize = 500;

/// How an entity is addressed: by number (`C-12` is `Number(12)`) or by id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EntityLookup {
    /// The key's number.
    Number(i64),
    /// The entity id.
    Id(Uuid),
}

/// Which projects a listing covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectFilter {
    /// All of them.
    Any,
    /// One.
    One(Uuid),
    /// These.
    Many(Vec<Uuid>),
}

/// An entity a resolution found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedRef {
    /// The id.
    pub id: Uuid,
    /// The key's number (`C-n` or `P-n`).
    pub number: i64,
    /// The display name (empty when the row has none).
    pub name: String,
}

/// The answer to "which organization is this domain or address?".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizationResolution {
    /// The organization, if any.
    pub organization: Option<ResolvedRef>,
    /// The rule that decided.
    pub rule: ResolveRule,
}

/// The answer to "who is this address?", for a lookup that creates nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonResolution {
    /// The person, if any (and readable).
    pub person: Option<ResolvedRef>,
    /// The organization of the address's domain, if any.
    pub organization: Option<ResolvedRef>,
    /// The rule that decided.
    pub rule: ResolveRule,
}

/// What a meeting's own override says (the CRM's `match_override` of kind `meeting`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MeetingOverride {
    /// No override, or one whose organization is gone or unreadable: match the participants.
    None,
    /// The meeting belongs to no organization.
    NoCompany,
    /// Every external participant counts for this organization.
    Company(ResolvedRef),
}

/// An organization read by key, after following a merge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyedOrganization {
    /// The organization asked for, or its survivor when it was merged.
    pub organization: Organization,
    /// The number asked for when the answer is the survivor of a merge.
    pub redirected_from: Option<i64>,
    /// The merged organization that was asked for, as stored, when the answer is its survivor, so
    /// a caller that authorizes rows can check the asked row as well (the CRM checks both).
    pub asked: Option<Organization>,
}

/// A person read by key, after following a merge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyedPerson {
    /// The person asked for, or the survivor.
    pub person: Person,
    /// The number asked for when the answer is the survivor of a merge.
    pub redirected_from: Option<i64>,
    /// The merged person that was asked for, as stored, when the answer is its survivor, so a
    /// caller that authorizes rows can check the asked row as well (the CRM checks both).
    pub asked: Option<Person>,
}

/// The name of an organization, for lists of keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizationBrief {
    /// The id (the survivor's when the asked key was merged).
    pub id: Uuid,
    /// The key's number.
    pub number: i64,
    /// The name.
    pub name: String,
    /// The number asked for when it was merged and this is its survivor.
    pub redirected_from: Option<i64>,
}

/// An address as each ledger of erased addresses needs it (ADR-0126 section 10: every ledger
/// keeps its own format, so each reads the form it hashes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ErasedProbe<'a> {
    /// The normalised address (`normalize_email(..).email`): the form the privacy service and
    /// Analytics hash.
    pub email: &'a str,
    /// The match key (plus-tag and Gmail-dot folding): the form the CRM hashes.
    pub match_key: &'a str,
}

/// An [`ErasedProbe`] as a ledger in another program gets it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentErasedProbe {
    /// See [`ErasedProbe::email`].
    pub email: String,
    /// See [`ErasedProbe::match_key`].
    pub match_key: String,
}

impl SentErasedProbe {
    /// What to ask the ledger.
    #[must_use]
    pub fn probe(&self) -> ErasedProbe<'_> {
        ErasedProbe {
            email: &self.email,
            match_key: &self.match_key,
        }
    }
}

/// A ledger of erased addresses a plugin keeps, read through a port (ADR-0126 section 10: the
/// legacy tombstone formats are never converted, so the resolver asks every ledger).
#[wrapt_core::contract]
#[async_trait]
pub trait ErasedLedger: Send + Sync {
    /// Whether the address belongs to an erased person, in this ledger's own format.
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] while the ledger cannot be read.
    async fn is_erased(
        &self,
        cx: &Ctx,
        #[sent_as(SentErasedProbe)] probe: &ErasedProbe<'_>,
    ) -> Result<bool, DirectoryError>;
}

/// The resolver reads. Every method answers [`DirectoryError::Unavailable`] while the
/// implementation has not been given its configuration.
#[wrapt_core::contract]
#[async_trait]
pub trait DirectoryResolver: Send + Sync {
    /// Which organization a domain or an address belongs to: the CRM's `resolve_company`.
    ///
    /// # Errors
    /// [`DirectoryError::Invalid`] when `hint` is neither a domain nor an address.
    async fn resolve_organization(
        &self,
        cx: &Ctx,
        project: Uuid,
        hint: &str,
    ) -> Result<OrganizationResolution, DirectoryError>;

    /// As [`resolve_organization`](Self::resolve_organization), for the plugin whose creation
    /// sources make organizations: it also finds the ones only its own sources made. Every other
    /// answer treats a record only a source made as unknown.
    ///
    /// # Errors
    /// As [`resolve_organization`](Self::resolve_organization).
    async fn resolve_organization_for(
        &self,
        cx: &Ctx,
        project: Uuid,
        hint: &str,
        plugin: &str,
    ) -> Result<OrganizationResolution, DirectoryError>;

    /// Who an address is, creating nothing: the CRM's `resolve_person` with `CreatePolicy::Never`.
    ///
    /// # Errors
    /// [`DirectoryError::Invalid`] when `email` is not an address.
    async fn resolve_person(
        &self,
        cx: &Ctx,
        project: Uuid,
        email: &str,
    ) -> Result<PersonResolution, DirectoryError>;

    /// The meeting's own override (`meeting_ref` is its `M-n` key), as the CRM's participant match
    /// reads it: the target organization is looked up by number in `project`, following a merge,
    /// and a missing, trashed or unreadable one gives [`MeetingOverride::None`].
    async fn meeting_override(
        &self,
        cx: &Ctx,
        project: Uuid,
        meeting_ref: &str,
    ) -> Result<MeetingOverride, DirectoryError>;

    /// An organization by number or id, the survivor when it was merged; `None` for a missing,
    /// trashed or unreadable one: the CRM's `company(key)`.
    async fn organization_by(
        &self,
        cx: &Ctx,
        which: EntityLookup,
    ) -> Result<Option<KeyedOrganization>, DirectoryError>;

    /// A person by number or id, as [`organization_by`](Self::organization_by).
    async fn person_by(
        &self,
        cx: &Ctx,
        which: EntityLookup,
    ) -> Result<Option<KeyedPerson>, DirectoryError>;

    /// The names of the readable organizations among `which`, in the order of the first key that
    /// names each, merged ones answered by their survivor: the CRM's `company_names`.
    ///
    /// # Errors
    /// [`DirectoryError::Invalid`] for more than [`MAX_BRIEFS`] keys.
    async fn organization_briefs(
        &self,
        cx: &Ctx,
        which: &[EntityLookup],
    ) -> Result<Vec<OrganizationBrief>, DirectoryError>;

    /// A page of the organizations the CRM's company export holds for this caller (readable,
    /// not trashed, in the projects of `filter`), by number after `after`.
    async fn organization_page(
        &self,
        cx: &Ctx,
        filter: &ProjectFilter,
        after: Option<i64>,
        limit: i64,
    ) -> Result<Vec<Organization>, DirectoryError>;

    /// The organization an account is currently billed as (the current `billed_as` relation to
    /// the account with this external key, `<namespace>:<account id>`), the latest link when
    /// several are current; `None` when the account is unknown or unlinked. The organization is
    /// not filtered by status (a trashed one stays linked, as the CRM keeps its links) but by the
    /// caller's visibility, which holds for the system.
    async fn account_organization(
        &self,
        cx: &Ctx,
        account_key: &str,
    ) -> Result<Option<ResolvedRef>, DirectoryError>;
}
