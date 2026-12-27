//! Version-one event payloads (ADR-0006, CC4 D12). No payload carries an email, phone or
//! LinkedIn URL (CRM-FR-38): person changes report `emails` as counts only. No payload names a
//! next-action task, kind or due date: `deal.next_action_changed` names only the deal.
//!
//! New fields added to a published version must be optional or `#[serde(default)]`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Timestamp;

use crate::{
    CloseOutcome, CompanyStatus, DealStatus, Origin, PersonStatus, Relationship, StageKind,
};

/// One changed field: `{from, to}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FieldChange {
    /// The old value.
    pub from: Value,
    /// The new value.
    pub to: Value,
}

/// A change reported only as counts, for lists whose members are personal data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CountChange {
    /// Members before.
    pub from_count: u32,
    /// Members after.
    pub to_count: u32,
}

/// Bounded snapshot of a company in `crm.company.created`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CompanyCreatedV1 {
    /// Number in the key.
    pub number: i64,
    /// The name.
    #[schemars(length(min = 1, max = 200))]
    pub name: String,
    /// The status.
    pub status: CompanyStatus,
    /// The account owner.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub owner_id: Option<Uuid>,
    /// The website.
    #[serde(default)]
    pub website: Option<String>,
    /// Free source text.
    #[serde(default)]
    pub source: Option<String>,
    /// How the company entered.
    pub origin: Origin,
    /// The hand-set relationship.
    #[serde(default)]
    pub relationship: Option<Relationship>,
    /// The company's domains.
    #[serde(default)]
    pub domains: Vec<String>,
    /// Custom values, at most 16 KiB as stored JSON.
    pub custom: BTreeMap<String, Value>,
}

/// Payload of `crm.company.updated`: changed fields, including `domains` and `contacts`
/// (person keys only), and `custom.<key>` entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompanyUpdatedV1 {
    /// Changed fields.
    pub changes: BTreeMap<String, FieldChange>,
}

/// Payload of `crm.company.hidden`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompanyHiddenV1 {}

/// Payload of `crm.company.deleted`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompanyDeletedV1 {}

/// Payload of `crm.company.restored`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompanyRestoredV1 {}

/// Payload of `crm.company.domain_added`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompanyDomainAddedV1 {
    /// The registrable domain.
    pub domain: String,
    /// Whether it is the primary domain.
    pub primary: bool,
}

/// Payload of `crm.company.domain_removed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompanyDomainRemovedV1 {
    /// The registrable domain.
    pub domain: String,
}

/// Payload of `crm.person.created`. The name is not included: it is erased with the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonCreatedV1 {
    /// Number in the key.
    pub number: i64,
    /// The status.
    pub status: PersonStatus,
    /// How the person entered.
    pub origin: Origin,
    /// How many emails the person has.
    pub email_count: u32,
    /// The company key the person was created for, if any.
    #[serde(default)]
    pub company: Option<String>,
}

/// Changes of a person. Contact details are reported as counts or flags, never as values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonChangesV1 {
    /// Name change presence only; the values are personal data.
    #[serde(default)]
    pub name_changed: bool,
    /// Status change.
    #[serde(default)]
    pub status: Option<FieldChange>,
    /// Email counts before and after.
    #[serde(default)]
    pub emails: Option<CountChange>,
    /// Whether the phone changed.
    #[serde(default)]
    pub phone_changed: bool,
    /// Whether the LinkedIn URL changed.
    #[serde(default)]
    pub linkedin_changed: bool,
    /// Companies affiliated, by key.
    #[serde(default)]
    pub companies: Option<FieldChange>,
    /// Custom keys that changed.
    #[serde(default)]
    pub custom_keys: Vec<String>,
}

/// Payload of `crm.person.updated`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonUpdatedV1 {
    /// What changed.
    pub changes: PersonChangesV1,
}

/// Bounded snapshot of a deal in `crm.deal.created`. It carries no next action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DealCreatedV1 {
    /// Number in the key.
    pub number: i64,
    /// The company key.
    pub company: String,
    /// The company id.
    #[schemars(with = "String")]
    pub company_id: Uuid,
    /// The pipeline slug.
    pub pipeline: String,
    /// The stage key.
    pub stage: String,
    /// The stage kind.
    pub stage_kind: StageKind,
    /// The status.
    pub status: DealStatus,
    /// The owner.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub owner_id: Option<Uuid>,
    /// Free source text.
    #[serde(default)]
    pub source: Option<String>,
    /// The value in minor units.
    #[serde(default)]
    pub value_cents: Option<i64>,
    /// Fractional rank.
    pub rank: String,
    /// When the deal entered its stage.
    #[schemars(with = "String")]
    pub stage_entered_at: Timestamp,
    /// Custom values.
    pub custom: BTreeMap<String, Value>,
}

/// Payload of `crm.deal.updated`: changed fields (`stage`, `owner_id`, `status`, `value_cents`,
/// `source`, `company_name`, `custom.<key>`), never a next-action field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DealUpdatedV1 {
    /// The company id, so the deal's activity also shows under the company.
    #[schemars(with = "String")]
    pub company_id: Uuid,
    /// Changed fields.
    pub changes: BTreeMap<String, FieldChange>,
}

/// Payload of `crm.deal.stage_changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DealStageChangedV1 {
    /// The previous stage key.
    pub from_stage: String,
    /// The new stage key.
    pub to_stage: String,
    /// The previous stage kind.
    pub from_kind: StageKind,
    /// The new stage kind.
    pub to_kind: StageKind,
}

/// Payload of `crm.deal.owner_changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DealOwnerChangedV1 {
    /// The previous owner.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub from: Option<Uuid>,
    /// The new owner.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub to: Option<Uuid>,
}

/// Payload of `crm.deal.closed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DealClosedV1 {
    /// Won or lost.
    pub outcome: CloseOutcome,
    /// The lost reason.
    #[serde(default)]
    pub reason: Option<String>,
    /// The status before: open, or the other outcome when it was changed.
    pub previous_status: DealStatus,
}

/// Payload of `crm.deal.reopened`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DealReopenedV1 {
    /// The stage key the deal returned to.
    pub stage: String,
    /// The outcome it had.
    pub from_outcome: CloseOutcome,
}

/// Payload of `crm.deal.deleted`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DealDeletedV1 {}

/// Payload of `crm.deal.restored`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DealRestoredV1 {}

/// Payload of `crm.deal.next_action_changed`: names only the deal; the board refetches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DealNextActionChangedV1 {
    /// The deal key.
    pub deal: String,
}

/// Payload of `crm.deal.next_action_missing`, emitted by the hygiene job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DealNextActionMissingV1 {
    /// The deal key.
    pub deal: String,
    /// The company key.
    pub company: String,
    /// Since when the deal had no accepted open next action.
    #[schemars(with = "String")]
    pub since: Timestamp,
    /// Who should hear of it: the deal owner, else the pipeline lead. Absent when neither is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub recipient: Option<Uuid>,
}

/// A company named in `crm.company.merged`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MergedCompanyRef {
    /// The company id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The key, `C-n`.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The name (company names are not personal data).
    pub name: String,
}

/// A deal named in a merge event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DealRef {
    /// The deal id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The key, `D-n`.
    #[serde(rename = "ref")]
    pub reference: String,
}

/// A deal that became `merged` into another deal of the survivor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MergedDeal {
    /// The deal that is now merged.
    pub from: DealRef,
    /// The deal it was merged into.
    pub into: DealRef,
}

/// Payload of `crm.company.merged`; the subject is the surviving company (CC6 D7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompanyMergedV1 {
    /// The loser.
    pub from: MergedCompanyRef,
    /// The survivor.
    pub into: MergedCompanyRef,
    /// Deals that changed company, including one that survived a pipeline conflict.
    pub moved_deals: Vec<DealRef>,
    /// Deals that became `merged` into a deal of the survivor.
    pub merged_deals: Vec<MergedDeal>,
    /// The `crm.merge_record` that holds the snapshot.
    #[schemars(with = "String")]
    pub merge_record: Uuid,
}

/// A person named in `crm.person.merged`. No name: it is personal data (ADR-0019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MergedPersonRef {
    /// The person id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The key, `P-n`.
    #[serde(rename = "ref")]
    pub reference: String,
}

/// Payload of `crm.person.merged`; the subject is the surviving person (CC6 D7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonMergedV1 {
    /// The loser.
    pub from: MergedPersonRef,
    /// The survivor.
    pub into: MergedPersonRef,
    /// The `crm.merge_record` that holds the snapshot.
    #[schemars(with = "String")]
    pub merge_record: Uuid,
}

/// The event type of [`PersonTouchRecordedV1`].
pub const PERSON_TOUCH_RECORDED: &str = "crm.person.touch_recorded";

/// A marketing touch in [`PersonTouchRecordedV1`]: channel, source, medium, campaign and time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonTouchV1 {
    /// The channel, for example `Paid Search`.
    pub channel: String,
    /// The source.
    #[serde(default)]
    pub source: Option<String>,
    /// The medium.
    #[serde(default)]
    pub medium: Option<String>,
    /// The campaign slug.
    #[serde(default)]
    pub campaign: Option<String>,
    /// When the touch happened.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub at: Option<Timestamp>,
}

/// Payload of `crm.person.touch_recorded` (CM3a, ADR-0105): an identified visitor's first and
/// last touch and the self-reported answer, recorded for a CRM person. The subject is the person.
///
/// The event holds no email and no name, but `self_reported` is free text the visitor typed, so
/// it is personal: the event is emitted with the `crm.pii` data class and the privacy erasure
/// redacts the stored outbox payload (the person key and any mention of the subject).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonTouchRecordedV1 {
    /// The person key, `P-n`.
    pub person: String,
    /// The person id.
    #[schemars(with = "String")]
    pub person_id: Uuid,
    /// The earliest first touch the CRM holds for the person.
    #[serde(default)]
    pub first_touch: Option<PersonTouchV1>,
    /// The newest last touch the CRM holds for the person.
    #[serde(default)]
    pub last_touch: Option<PersonTouchV1>,
    /// The answer to "how did you hear about us", personal text.
    #[serde(default)]
    pub self_reported: Option<String>,
    /// The `web.visitor.identified` event id that carried this intake.
    #[schemars(with = "String")]
    pub event_id: Uuid,
}
