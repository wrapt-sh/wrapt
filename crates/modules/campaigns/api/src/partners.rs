//! Partners (PRD-12 CMP-FR-28 to 33; plan `2026-11-02-campaigns-partners.md`): the read DTOs, the
//! commands, the version-one event payload and the [`PartnersService`] trait. A partner is a CRM
//! person on one campaign. Names are shown, never bare ids (working rule 6); an erased person
//! reads "Erased partner".

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Date, Timestamp, Version};

use crate::{
    AccessKind, CampaignsError, DeliverableKind, DeliverableStatus, FeedbackRoute, Money,
    PartnerChange, PartnerEventKind, PartnerStage, ProposalRef, TrackedLink, UserRef,
};

/// A person by name; the key is `null` after the person was erased.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PartnerPersonRef {
    /// The CRM key, `P-n`.
    pub key: Option<String>,
    /// The name.
    pub name: String,
}

/// A company by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PartnerCompanyRef {
    /// The CRM key, `C-n`.
    pub key: String,
    /// The name.
    pub name: String,
}

/// What we gave a partner (CMP-FR-30).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Access {
    /// What kind.
    pub kind: AccessKind,
    /// How many days, when it is time-limited.
    pub length_days: Option<i32>,
    /// The workspace the access is in.
    pub workspace: String,
    /// A note.
    pub note: String,
    /// The day it was granted.
    pub granted_at: Date,
    /// The day it ends.
    pub expires_at: Option<Date>,
}

/// One thing a partner owes us.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Deliverable {
    /// The id.
    pub id: Uuid,
    /// What it is.
    pub kind: DeliverableKind,
    /// A title, 1 to 200 characters.
    pub title: String,
    /// When it is due.
    pub due: Option<Date>,
    /// Where it was published; http or https.
    pub url: Option<String>,
    /// The day it was published.
    pub published_on: Option<Date>,
    /// Where it is.
    pub status: DeliverableStatus,
}

/// The audience of the partner's outlet, with where the number comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Reach {
    /// People reached.
    pub audience: i64,
    /// Where the number comes from, 1 to 500 characters.
    pub source: String,
    /// The day it was true.
    pub as_of: Date,
}

/// The partner's tracked link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PartnerLink {
    /// The code.
    pub code: String,
    /// The full address with its UTM parameters.
    pub url: String,
}

/// What the partner's link brought. Sign-ups per link are not available: `signups` is `null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PartnerTraffic {
    /// Visits (sessions); `null` when nothing is known.
    pub visits: Option<i64>,
    /// Always `null` for now.
    pub signups: Option<i64>,
    /// The instant the counts are complete to.
    pub data_through: Option<Timestamp>,
}

/// An access grant waiting for review (an agent's proposal).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AccessProposal {
    /// The proposal key, `PC-n`.
    pub proposal_key: String,
    /// Where it is reviewed.
    pub review_url: String,
}

/// The campaign a partner belongs to, as a reader of that campaign sees it (the Mail module reads
/// it to check a partner as the source of a message).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PartnerCampaign {
    /// The campaign id.
    pub id: Uuid,
    /// The campaign key, `MC-n`.
    pub key: String,
}

/// A partner of a campaign.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Partner {
    /// The id.
    pub id: Uuid,
    /// The `ETag`.
    pub version: Version,
    /// The campaign, `MC-n`.
    pub campaign_key: String,
    /// The person.
    pub person: PartnerPersonRef,
    /// The person's company.
    pub company: Option<PartnerCompanyRef>,
    /// The outlet, such as a blog or channel name.
    pub outlet: String,
    /// The outlet's address.
    pub outlet_url: Option<String>,
    /// The stage.
    pub stage: PartnerStage,
    /// The day the stage was entered.
    pub stage_since: Date,
    /// What we gave.
    pub access: Option<Access>,
    /// What they owe us.
    pub deliverables: Vec<Deliverable>,
    /// The outlet's reach.
    pub reach: Option<Reach>,
    /// What we paid, by hand.
    pub fee: Option<Money>,
    /// The value of what we gave, by hand.
    pub value_given: Option<Money>,
    /// The sum of the fee and the value given, per currency; nothing is converted.
    pub cost: Vec<Money>,
    /// The tracked link.
    pub link: Option<PartnerLink>,
    /// What the link brought; `null` when no link exists.
    pub traffic: Option<PartnerTraffic>,
    /// Leads credited to the link by its code.
    pub leads: i64,
    /// An access grant under review.
    pub access_proposal: Option<AccessProposal>,
    /// Notes.
    pub notes: String,
    /// How many feedback quotes the partner gave.
    pub feedback_count: i64,
    /// Creation instant.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
}

/// One entry of a partner's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PartnerEvent {
    /// The id.
    pub id: Uuid,
    /// When.
    pub at: Timestamp,
    /// Who.
    pub actor: UserRef,
    /// Whether an agent acted for that person.
    pub by_agent: bool,
    /// What happened.
    pub kind: PartnerEventKind,
    /// The stage before, for a stage change.
    pub from_stage: Option<PartnerStage>,
    /// The stage after, for a stage change.
    pub to_stage: Option<PartnerStage>,
    /// A short description or the mover's note.
    pub detail: String,
}

/// A quote from a partner, optionally routed to a task and to the product feedback space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PartnerFeedback {
    /// The id.
    pub id: Uuid,
    /// The partner.
    pub partner_id: Uuid,
    /// The quote, at most 2000 characters.
    pub quote: String,
    /// Where it came from, at most 500 characters.
    pub source: String,
    /// The task made from it.
    pub task_key: Option<String>,
    /// Whether it was sent to the product feedback space.
    pub product_feedback: bool,
    /// The product feedback page.
    pub product_note_key: Option<String>,
    /// Who recorded it.
    pub created_by: UserRef,
    /// When.
    pub created_at: Timestamp,
}

/// A partner with its history and feedback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PartnerDetail {
    /// The partner.
    pub partner: Partner,
    /// The history, newest first.
    pub events: Vec<PartnerEvent>,
    /// The feedback, newest first.
    pub feedback: Vec<PartnerFeedback>,
    /// People credited to the partner's link, at most 20.
    pub lead_persons: Vec<PartnerPersonRef>,
}

/// A page of partners.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PartnerPage {
    /// The partners, oldest first.
    pub items: Vec<Partner>,
    /// Pass as `after` for the next page; `null` at the end.
    pub next: Option<Uuid>,
}

/// A person to create in the CRM when the partner is added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewPartnerPerson {
    /// The full name, 1 to 200 characters.
    pub full_name: String,
    /// The email; with it an existing person is found.
    #[serde(default)]
    pub email: Option<String>,
    /// The LinkedIn address.
    #[serde(default)]
    pub linkedin_url: Option<String>,
}

/// `POST /campaigns/{key}/partners`: exactly one of `person_key` and `new_person`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewPartner {
    /// An existing CRM person.
    #[serde(default)]
    pub person_key: Option<String>,
    /// A person to find or create.
    #[serde(default)]
    pub new_person: Option<NewPartnerPerson>,
    /// The person's company; it must exist.
    #[serde(default)]
    pub company_key: Option<String>,
    /// The outlet, at most 200 characters.
    pub outlet: String,
    /// The outlet's address.
    #[serde(default)]
    pub outlet_url: Option<String>,
    /// The first stage; defaults to `researching`, never `access_granted`.
    #[serde(default)]
    pub stage: Option<PartnerStage>,
    /// Notes, at most 5000 characters.
    #[serde(default)]
    pub notes: Option<String>,
    /// Makes a retry safe: the REST layer sets it from the `Idempotency-Key`.
    #[serde(default)]
    pub request_key: Option<String>,
}

/// A deliverable to store; an `id` of an existing one edits it, no `id` adds one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliverableInput {
    /// The id of a deliverable of this partner.
    #[serde(default)]
    pub id: Option<Uuid>,
    /// What it is.
    pub kind: DeliverableKind,
    /// A title, 1 to 200 characters.
    pub title: String,
    /// When it is due.
    #[serde(default)]
    pub due: Option<Date>,
    /// Where it was published; http or https.
    #[serde(default)]
    pub url: Option<String>,
    /// The day it was published.
    #[serde(default)]
    pub published_on: Option<Date>,
    /// Where it is; defaults to `planned`.
    #[serde(default)]
    pub status: Option<DeliverableStatus>,
}

/// `PATCH /campaigns/{key}/partners/{id}`: a merge patch. `deliverables` is the whole list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PartnerPatch {
    /// A new company, or `null` to clear.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub company_key: Option<Option<String>>,
    /// A new outlet.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub outlet: Option<String>,
    /// A new outlet address, or `null` to clear.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub outlet_url: Option<Option<String>>,
    /// New notes.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub notes: Option<String>,
    /// The deliverables, replacing the list (at most 20).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub deliverables: Option<Vec<DeliverableInput>>,
    /// The reach, or `null` to clear.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub reach: Option<Option<Reach>>,
    /// The fee, or `null` to clear.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub fee: Option<Option<Money>>,
    /// The value given, or `null` to clear.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub value_given: Option<Option<Money>>,
}

/// `POST .../partners/{id}:move`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveStage {
    /// The new stage.
    pub stage: PartnerStage,
    /// A note for the history, at most 500 characters.
    #[serde(default)]
    pub note: Option<String>,
}

/// `POST .../partners/{id}:recordAccess` (and the payload of an access proposal).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AccessInput {
    /// What kind.
    pub kind: AccessKind,
    /// How many days (1 to 3650); `expires_at` defaults to `granted_at` plus this.
    #[serde(default)]
    pub length_days: Option<i32>,
    /// The workspace, at most 200 characters.
    #[serde(default)]
    pub workspace: Option<String>,
    /// A note, at most 2000 characters.
    #[serde(default)]
    pub note: Option<String>,
    /// The day it was granted.
    pub granted_at: Date,
    /// The day it ends.
    #[serde(default)]
    pub expires_at: Option<Date>,
}

/// `POST .../partners/{id}:createLink`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewPartnerLink {
    /// Where the link leads; the campaign's host rules apply.
    pub destination_url: String,
}

/// The answer of `:createLink`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PartnerLinkResult {
    /// The partner with its link.
    pub partner: Partner,
    /// The tracked link.
    pub link: TrackedLink,
    /// Warnings of the destination check.
    pub warnings: Vec<String>,
}

/// `POST .../partners/{id}/feedback`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewFeedback {
    /// The quote, 1 to 2000 characters.
    pub quote: String,
    /// Where it came from, at most 500 characters.
    #[serde(default)]
    pub source: Option<String>,
}

/// `POST .../feedback/{id}:toTask`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FeedbackToTask {
    /// A title instead of the derived one, 1 to 255 characters.
    #[serde(default)]
    pub title: Option<String>,
}

/// Query of [`PartnersService::list_partners`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartnerQuery {
    /// Only this stage.
    pub stage: Option<PartnerStage>,
    /// The page size; defaults to 100, at most 200.
    pub limit: Option<u32>,
    /// The `next` of the previous page.
    pub after: Option<Uuid>,
}

/// One changed field in [`PartnerUpdatedV1`]: enum, date, boolean and id values only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PartnerFieldChange {
    /// The field name.
    pub field: String,
    /// The old value, `null` when it was empty or is free text.
    pub from: Value,
    /// The new value, `null` when it is empty or is free text.
    pub to: Value,
}

/// Payload of `campaigns.partner.updated`: no names, quotes, addresses or other free text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PartnerUpdatedV1 {
    /// The campaign, `MC-n`.
    pub campaign: String,
    /// The partner.
    #[schemars(with = "String")]
    pub partner_id: Uuid,
    /// What changed.
    pub change: PartnerChange,
    /// The stage before a stage change.
    #[serde(default)]
    pub from_stage: Option<PartnerStage>,
    /// The stage after a stage change.
    #[serde(default)]
    pub to_stage: Option<PartnerStage>,
    /// Changed fields.
    #[serde(default)]
    pub fields: Vec<PartnerFieldChange>,
    /// The deliverable a deliverable change is about.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub deliverable_id: Option<Uuid>,
    /// The feedback a feedback change is about.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub feedback_id: Option<Uuid>,
    /// Where routed feedback went.
    #[serde(default)]
    pub route: Option<FeedbackRoute>,
}

/// The Partners service. Besides the errors noted, every call can return `Disabled` and
/// `Unavailable`; a campaign the caller cannot read is `NotFound`; every mutation of a closed
/// campaign is `Closed`. Agents write directly except where noted.
#[wrapt_core::contract]
#[async_trait]
pub trait PartnersService: Send + Sync {
    /// The partners of a campaign, oldest first.
    ///
    /// # Errors
    /// `NotFound`.
    async fn list_partners(
        &self,
        cx: &Ctx,
        campaign: &str,
        query: PartnerQuery,
    ) -> Result<PartnerPage, CampaignsError>;

    /// The campaign a partner belongs to, by the partner's id alone: a campaign the caller cannot
    /// read, a missing partner and a missing campaign are all `NotFound`.
    ///
    /// # Errors
    /// `NotFound`.
    async fn partner_campaign(&self, cx: &Ctx, id: Uuid)
    -> Result<PartnerCampaign, CampaignsError>;

    /// A partner with its history and feedback.
    ///
    /// # Errors
    /// `NotFound`.
    async fn partner(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
    ) -> Result<PartnerDetail, CampaignsError>;

    /// Adds a partner.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `UnknownPerson`, `PartnerExists`,
    /// `PartnerStageNeedsAccess` (stage `access_granted`), `Closed`.
    async fn create_partner(
        &self,
        cx: &Ctx,
        campaign: &str,
        input: NewPartner,
    ) -> Result<Partner, CampaignsError>;

    /// Merge patch; `expected` is the `If-Match` version (required for agents).
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `VersionConflict`, `PreconditionRequired`, `Closed`.
    async fn update_partner(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        patch: PartnerPatch,
        expected: Option<Version>,
    ) -> Result<Partner, CampaignsError>;

    /// Removes a partner; people only.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `AgentUnsupported`, `Closed`.
    async fn delete_partner(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
    ) -> Result<(), CampaignsError>;

    /// Moves a partner to a stage. Agents may not move into `access_granted`.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `VersionConflict`, `PreconditionRequired`,
    /// `PartnerStageNeedsAccess`, `AgentUnsupported`, `Closed`.
    async fn move_partner(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        input: MoveStage,
        expected: Option<Version>,
    ) -> Result<Partner, CampaignsError>;

    /// Records the access a person granted by hand; people only.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `VersionConflict`, `AgentUnsupported`, `Closed`.
    async fn record_access(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        input: AccessInput,
        expected: Option<Version>,
    ) -> Result<Partner, CampaignsError>;

    /// Makes the partner's tracked link; one per partner.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `PartnerLinkExists`, `Closed`.
    async fn create_partner_link(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        input: NewPartnerLink,
    ) -> Result<PartnerLinkResult, CampaignsError>;

    /// Records a quote of the partner.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `Closed`.
    async fn add_feedback(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        input: NewFeedback,
    ) -> Result<PartnerFeedback, CampaignsError>;

    /// Removes a quote; people only.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `AgentUnsupported`, `Closed`.
    async fn delete_feedback(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        feedback: Uuid,
    ) -> Result<(), CampaignsError>;

    /// Makes a task from a quote; a second call returns the first task.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `Unavailable`, `Closed`.
    async fn feedback_to_task(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        feedback: Uuid,
        input: FeedbackToTask,
    ) -> Result<PartnerFeedback, CampaignsError>;

    /// Sends a quote to the product feedback space as a page attached to the campaign; a second
    /// call returns the first page.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `FeedbackSpaceMissing`, `Unavailable`, `Closed`.
    async fn feedback_to_product(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        feedback: Uuid,
    ) -> Result<PartnerFeedback, CampaignsError>;

    /// Shows (or, with `None`, clears) the access grant of an agent that waits for review.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Closed`.
    async fn set_access_proposal(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        proposal: Option<ProposalRef>,
    ) -> Result<Partner, CampaignsError>;
}

/// The partner history entry for a mail a person sent from Wrapt (Outreach, ML1b). Outreach
/// calls it once the mail left; it runs as the system actor and writes no subject or text.
#[wrapt_core::contract]
#[async_trait]
pub trait PartnerMailLog: Send + Sync {
    /// Writes "Mail sent by <name>" (kind `mail_sent`, actor the sender) in the partner's
    /// history, once per `receipt_id`. Returns whether an entry was written; a replayed receipt
    /// or an unknown or deleted partner writes nothing and is `false`. Records also while the
    /// module is off, like the other feeds.
    ///
    /// # Errors
    /// `Unavailable` when the store fails; the caller retries (the call is idempotent).
    async fn record(
        &self,
        cx: &Ctx,
        partner: Uuid,
        sender: wrapt_core::id::UserId,
        at: Timestamp,
        receipt_id: Uuid,
    ) -> Result<bool, CampaignsError>;
}
