//! Matching contracts C4 and C6 (ADR-0082): in-process calls for Meetings and later Revenue.
//! While `crm.enabled` is off these answer `Disabled` and the caller proceeds without matching.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::id::UserId;

use crate::{EntityRef, Relationship};

/// Why a resolution gave the answer it gave. Stored as `match_decision.rule`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MatchRule {
    /// A free-mail domain; never a company.
    FreeMail,
    /// A disposable domain.
    Disposable,
    /// One of the company's own domains.
    Internal,
    /// A service domain such as a calendar or conferencing host.
    Ignored,
    /// A hand-made override.
    Override,
    /// The domain is one of a company's domains.
    DomainExact,
    /// The address is held by a person.
    EmailExact,
    /// The address matched after normalisation.
    EmailNormalised,
    /// A person was created from an address whose company is known.
    Created,
    /// A business domain the CRM does not know; a suggestion is raised.
    UnknownBusinessDomain,
    /// The address belongs to an erased person and is never recreated (ADR-0019).
    Erased,
    /// Nothing matched and nothing was created.
    NoMatch,
}

/// The answer of `resolve_company` (C4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanyResolution {
    /// The company, if any.
    pub company: Option<EntityRef>,
    /// The rule that decided.
    pub rule: MatchRule,
    /// The company's relationship, which Meetings copies into its `category`.
    pub relationship: Option<Relationship>,
}

/// Whether `resolve_person` may create a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CreatePolicy {
    /// Only look.
    Never,
    /// Create when the email's domain resolves to a company.
    IfCompanyKnown,
    /// Create or match for any address that is not an internal, ignored or disposable domain;
    /// the affiliation follows only when the domain resolves to a company, and no company is
    /// ever created (Web forms, DT5c D7).
    Always,
}

/// The answer of `resolve_person` (C4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PersonResolution {
    /// The person, if any.
    pub person: Option<EntityRef>,
    /// The person's company for this address, if any.
    pub company: Option<EntityRef>,
    /// The rule that decided.
    pub rule: MatchRule,
    /// True when this call created the person.
    pub created: bool,
}

/// One participant of a meeting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Participant {
    /// The address; personal data, never logged or echoed in events.
    pub email: String,
    /// The display name from the calendar or transcript.
    #[serde(default)]
    pub display_name: Option<String>,
}

/// Meeting flags that skip matching.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MatchFlags {
    /// A private meeting: nothing is matched.
    #[serde(default)]
    pub private: bool,
    /// A recruiting meeting: nothing is matched.
    #[serde(default)]
    pub recruiting: bool,
}

/// The request of `match_participants` (C6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MatchRequest {
    /// The meeting, for example `M-41`.
    pub meeting_ref: String,
    /// The meeting owner, who receives company suggestions.
    pub owner_id: UserId,
    /// The participants.
    pub participants: Vec<Participant>,
    /// Flags that skip matching.
    #[serde(default)]
    pub flags: MatchFlags,
}

/// A domain the CRM does not know, offered as a new company.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SuggestedDomain {
    /// The registrable domain.
    pub domain: String,
    /// The name derived from the domain.
    pub derived_name: String,
}

/// A company the participants belong to, with the persons matched to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MatchedCompany {
    /// The company.
    pub company: EntityRef,
    /// Its relationship.
    pub relationship: Option<Relationship>,
    /// How many external participants belong to it.
    pub participants: u32,
    /// Whether it has an open deal.
    pub has_open_deal: bool,
}

/// The answer of `match_participants` (C6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Matches {
    /// Persons matched or created.
    pub persons: Vec<EntityRef>,
    /// Companies matched, most participants first.
    pub companies: Vec<MatchedCompany>,
    /// The company with most external participants; on a tie the one with an open deal.
    pub primary_company: Option<EntityRef>,
    /// Unknown business domains; each raised one Inbox suggestion for the meeting owner.
    pub suggestions: Vec<SuggestedDomain>,
}

/// The answer of `GET /crm/resolve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Resolution {
    /// The company, if any.
    pub company: Option<EntityRef>,
    /// The person, if any (only when looked up by email).
    pub person: Option<EntityRef>,
    /// The rule that decided.
    pub rule: MatchRule,
}
