//! Commands and request bodies. Input objects refuse unknown members (ADR-0004). Merge
//! patches: absence keeps a value, null clears a nullable one, and a null custom value removes
//! that key.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use utoipa::ToSchema;
use wrapt_core::Date;
use wrapt_core::id::UserId;

use crate::{
    CloseOutcome, CompanyStatus, NextActionKind, NextActionsOnClose, Origin, Relationship,
    SubjectKind,
};

/// An email given on input; the address is `crm.pii` and needs `dc:crm.pii` to write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EmailInput {
    /// The address.
    pub email: String,
    /// The primary address; exactly one per person.
    #[serde(default)]
    pub primary: bool,
}

/// Creates the deal together with a new company.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewCompanyDeal {
    /// The stage key; defaults to `inbound`, at the top of the column.
    #[serde(default)]
    pub stage: Option<String>,
    /// The deal owner.
    #[serde(default)]
    pub owner_id: Option<UserId>,
}

/// `POST /companies` (CRM-FR-04): the company, its domains and optionally its deal, in one transaction.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateCompany {
    /// The name, 1 to 200 characters.
    pub name: String,
    /// `http(s)://...` or a bare domain; its registrable domain becomes the primary domain.
    #[serde(default)]
    pub website: Option<String>,
    /// Further domains.
    #[serde(default)]
    pub domains: Vec<String>,
    /// The account owner.
    #[serde(default)]
    pub owner_id: Option<UserId>,
    /// Free source text.
    #[serde(default)]
    pub source: Option<String>,
    /// How the company entered; defaults by caller.
    #[serde(default)]
    pub origin: Option<Origin>,
    /// The hand-set relationship.
    #[serde(default)]
    pub relationship: Option<Relationship>,
    /// Custom values.
    #[serde(default)]
    pub custom: Map<String, Value>,
    /// Create the deal too.
    #[serde(default)]
    pub deal: Option<NewCompanyDeal>,
    /// The project to create in, a slug or id; the `project` query parameter wins. Absent: the
    /// caller's only project, or the Default project while isolation is off (ADR-0112).
    #[serde(default)]
    pub project: Option<String>,
}

/// `PATCH /companies/{key}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CompanyPatch {
    /// A new name.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub name: Option<String>,
    /// A new website, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub website: Option<Option<String>>,
    /// The account owner, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub owner_id: Option<Option<UserId>>,
    /// Free source text, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub source: Option<Option<String>>,
    /// The hand-set relationship, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub relationship: Option<Option<Relationship>>,
    /// `active` or `hidden` (`merged` is Phase 4).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub status: Option<CompanyStatus>,
    /// Custom values merged by key.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub custom: Option<Map<String, Value>>,
}

/// `POST /companies/{key}/domains`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddDomain {
    /// The domain; normalised to its registrable ASCII form.
    pub domain: String,
    /// Make it the primary domain.
    #[serde(default)]
    pub primary: bool,
}

/// `POST /deals`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateDeal {
    /// The company key, `C-n`.
    pub company: String,
    /// The pipeline slug; defaults to the only pipeline.
    #[serde(default)]
    pub pipeline: Option<String>,
    /// The open stage key; defaults to `inbound`.
    #[serde(default)]
    pub stage: Option<String>,
    /// The deal owner.
    #[serde(default)]
    pub owner_id: Option<UserId>,
    /// Free source text.
    #[serde(default)]
    pub source: Option<String>,
    /// Custom values.
    #[serde(default)]
    pub custom: Map<String, Value>,
    /// The project to create in, a slug or id; the `project` query parameter wins. Absent: the
    /// caller's only project, or the Default project while isolation is off (ADR-0112).
    #[serde(default)]
    pub project: Option<String>,
}

/// `PATCH /deals/{key}`. A `stage` moves the deal to the top of that open column.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DealPatch {
    /// An open stage key.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub stage: Option<String>,
    /// The owner, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub owner_id: Option<Option<UserId>>,
    /// A manual value in minor units; null returns to the pipeline rule.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub value_cents: Option<Option<i64>>,
    /// Free source text, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub source: Option<Option<String>>,
    /// Custom values merged by key.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub custom: Option<Map<String, Value>>,
    /// The Stripe price to value the deal with (a `price_...` id the pipeline offers, or the
    /// deal's own price); null removes the price. Refused with `price_not_offered` otherwise.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub price_id: Option<Option<String>>,
    /// The quantity typed on the deal; null returns to the counted field.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub quantity: Option<Option<i64>>,
}

/// `POST /deals/{key}:move` between open stages. The anchors are deal keys in the target column.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveDeal {
    /// The target open stage key; the current stage when absent (a reorder).
    #[serde(default)]
    pub stage: Option<String>,
    /// Place after this deal.
    #[serde(default)]
    pub after: Option<String>,
    /// Place before this deal.
    #[serde(default)]
    pub before: Option<String>,
}

/// `POST /deals/{key}:close`. Closing an already closed deal changes its outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CloseDeal {
    /// Won or lost.
    pub outcome: CloseOutcome,
    /// A lost reason from the pipeline list or free text; never required.
    #[serde(default)]
    pub reason: Option<String>,
    /// What to do with open next-action tasks; defaults to `keep`.
    #[serde(default = "keep")]
    pub next_actions: NextActionsOnClose,
}

fn keep() -> NextActionsOnClose {
    NextActionsOnClose::Keep
}

/// `POST /deals/{key}:reopen`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReopenDeal {
    /// The open stage key to return to.
    pub stage: String,
}

/// `POST /deals/{key}:setNextAction` (ADR-0086).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetNextAction {
    /// Follow-up or meeting.
    pub kind: NextActionKind,
    /// The due date.
    pub due: Date,
    /// A task title; defaults to "Follow-up: <company>" or "Meeting: <company>".
    #[serde(default)]
    pub title: Option<String>,
    /// Makes the call idempotent: it is part of the Tasks idempotency key.
    pub request_id: String,
    /// The task description (Markdown) the Tasks call carries; absent keeps Tasks' template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `POST /people`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePerson {
    /// The full name, 1 to 200 characters.
    pub full_name: String,
    /// Emails (`dc:crm.pii`).
    #[serde(default)]
    pub emails: Vec<EmailInput>,
    /// The phone (`dc:crm.pii`).
    #[serde(default)]
    pub phone: Option<String>,
    /// The LinkedIn URL (`dc:crm.pii`).
    #[serde(default)]
    pub linkedin_url: Option<String>,
    /// How the person entered; defaults by caller.
    #[serde(default)]
    pub origin: Option<Origin>,
    /// Custom values.
    #[serde(default)]
    pub custom: Map<String, Value>,
    /// The project to create in, a slug or id; the `project` query parameter wins. Absent: the
    /// caller's only project, or the Default project while isolation is off (ADR-0112).
    #[serde(default)]
    pub project: Option<String>,
}

/// `CrmService::ensure_person` (in-process only): finds the active person for an email, or
/// creates one. Never creates a company.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EnsurePerson {
    /// The full name used when the person is created, 1 to 200 characters.
    pub full_name: String,
    /// The email (`dc:crm.pii`); with it the match is exact after normalisation.
    #[serde(default)]
    pub email: Option<String>,
    /// The LinkedIn URL (`dc:crm.pii`), stored when the person is created.
    #[serde(default)]
    pub linkedin_url: Option<String>,
    /// Makes a retry safe: a call with a key already seen returns the same person, created false.
    #[serde(default)]
    pub request_key: Option<String>,
}

/// The answer of `ensure_person`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct EnsuredPerson {
    /// The person, the survivor when the match was merged.
    pub person: crate::Person,
    /// True when this call created the person.
    pub created: bool,
}

/// `PATCH /people/{key}`. `emails` is a full replacement list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PersonPatch {
    /// A new full name.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub full_name: Option<String>,
    /// The full list of emails (`dc:crm.pii`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub emails: Option<Vec<EmailInput>>,
    /// The phone, clearable (`dc:crm.pii`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub phone: Option<Option<String>>,
    /// The LinkedIn URL, clearable (`dc:crm.pii`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub linkedin_url: Option<Option<String>>,
    /// Custom values merged by key.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub custom: Option<Map<String, Value>>,
}

/// A person given by key or created on the spot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
#[schema(as = CrmPersonRef)]
pub enum PersonRef {
    /// An existing person, `P-n`.
    Existing(String),
    /// A new person.
    New(Box<CreatePerson>),
}

/// `POST /companies/{key}/contacts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddContact {
    /// The person.
    pub person: PersonRef,
    /// The role at the company.
    #[serde(default)]
    pub title: Option<String>,
    /// Make the person the company's primary contact.
    #[serde(default)]
    pub is_primary_contact: bool,
}

/// `PATCH /companies/{key}/contacts/{person}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContactPatch {
    /// The role, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub title: Option<Option<String>>,
    /// The primary contact flag.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub is_primary_contact: Option<bool>,
    /// Whether the person still works there.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub is_current: Option<bool>,
}

/// `PATCH /crm/pipelines/{slug}` (admin).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PipelinePatch {
    /// Receives reminders for unowned deals, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub lead_user_id: Option<Option<UserId>>,
    /// Lost reasons offered on closing.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub lost_reasons: Option<Vec<String>>,
    /// The pricing rule, replaced as a whole (ADR-0111). Invalid rules are `422
    /// pricing_invalid` and change nothing; saving recomputes the pipeline's open deals.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub pricing: Option<crate::PricingRule>,
}

/// `POST /crm/pipelines/{slug}:previewPricing` (admin): what saving `pricing` would change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewPricing {
    /// The draft rule.
    pub pricing: crate::PricingRule,
}

/// `POST /crm/pipelines/{slug}:linkDeals` (admin): link unpriced deals to a Stripe price without
/// changing any value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkDeals {
    /// The offered Stripe price id.
    pub price_id: String,
    /// The deal keys to link, `D-n`.
    pub deals: Vec<String>,
    /// Only report what would be linked.
    #[serde(default)]
    pub dry_run: bool,
}

/// `PATCH /crm/pipelines/{slug}/stages/{key}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RenameStage {
    /// The new name, 1 to 40 characters.
    pub name: String,
}

/// `POST /crm/match-overrides`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetMatchOverride {
    /// What the override is about.
    pub subject_kind: SubjectKind,
    /// The email, domain or meeting key.
    pub subject_key: String,
    /// The company key; null means "not a customer call".
    #[serde(default)]
    pub target: Option<String>,
}

/// `POST /crm/suggestions/{domain}:add`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddSuggestion {
    /// The company name; defaults to the derived name.
    #[serde(default)]
    pub name: Option<String>,
    /// Also create an Inbound deal.
    #[serde(default)]
    pub create_deal: bool,
}

/// Which list `GET /crm/export` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExportEntity {
    /// One row per readable company.
    Companies,
    /// One row per readable person.
    Contacts,
    /// One row per readable deal.
    Deals,
}

/// The side whose value a merged field keeps (CC6 D10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MergeSide {
    /// Keep the merged-away entity's value.
    Loser,
    /// Keep the surviving entity's value.
    Survivor,
}

/// The surviving deal when both companies have an open deal in one pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DealSurvivor {
    /// The pipeline slug.
    pub pipeline: String,
    /// The key of the deal that survives (`D-40`).
    pub deal: String,
}

/// `POST /companies/{key}:merge`: merges the addressed company (the loser) into `into`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeCompany {
    /// The survivor's key (`C-7`).
    pub into: String,
    /// Per-field choices; a field not named keeps the default shown by the preview.
    #[serde(default)]
    pub fields: Option<BTreeMap<String, MergeSide>>,
    /// The surviving deal per conflicting pipeline; the default is the survivor's deal.
    #[serde(default)]
    pub deal_survivors: Option<Vec<DealSurvivor>>,
}

/// `POST /people/{key}:merge`: merges the addressed person (the loser) into `into`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MergePerson {
    /// The survivor's key (`P-9`).
    pub into: String,
    /// Per-field choices; a field not named keeps the default shown by the preview.
    #[serde(default)]
    pub fields: Option<BTreeMap<String, MergeSide>>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{AddContact, PersonRef};

    #[test]
    fn a_newer_program_may_add_a_field_to_a_new_person_and_rest_may_not() {
        let sent = json!({
            "person": {
                "full_name": "Maya Chen", "pronouns": "she",
                "emails": [{"email": "maya@wrapt.example", "checked": true}]
            },
            "title": "Engineer", "since": "2026-12-31"
        });
        assert!(serde_json::from_value::<AddContact>(sent.clone()).is_err());
        let person = sent["person"].clone();
        assert!(serde_json::from_value::<PersonRef>(person.clone()).is_err());

        let read: AddContact = wrapt_core::wire::from_value(sent).unwrap();
        assert_eq!(read.title.as_deref(), Some("Engineer"));
        let PersonRef::New(new) = &read.person else {
            panic!("{read:?}");
        };
        assert_eq!(new.full_name, "Maya Chen");
        assert_eq!(new.emails[0].email, "maya@wrapt.example");
        assert_eq!(
            wrapt_core::wire::from_value::<PersonRef>(person).unwrap(),
            read.person
        );
    }
}
