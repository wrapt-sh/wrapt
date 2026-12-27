//! Version-one event payloads (ADR-0006). `*.created` carries a bounded snapshot and `*.updated`
//! carries `changes`. No payload carries descriptions, verdict text, notes or spend notes.
//!
//! New fields added to a published version must be optional or `#[serde(default)]`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    CampaignStatus, CampaignType, Decision, GoalModel, OpenTasks, StopReason, Visibility, WindowKey,
};

/// One changed field: `{from, to}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FieldChange {
    /// The old value.
    pub from: Value,
    /// The new value.
    pub to: Value,
}

/// Bounded snapshot of a campaign in `campaigns.campaign.created`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CampaignCreatedV1 {
    /// Number in the key.
    pub number: i64,
    /// The slug.
    pub slug: String,
    /// The name.
    #[schemars(length(min = 1, max = 200))]
    pub name: String,
    /// The kind.
    #[serde(rename = "type")]
    pub campaign_type: CampaignType,
    /// The status, `draft`.
    pub status: CampaignStatus,
    /// The owner.
    #[schemars(with = "String")]
    pub owner_id: Uuid,
    /// Who can read it.
    pub visibility: Visibility,
    /// The start date, `YYYY-MM-DD`.
    #[serde(default)]
    pub start: Option<String>,
    /// The end date, `YYYY-MM-DD`.
    #[serde(default)]
    pub end: Option<String>,
    /// The channels.
    #[serde(default)]
    pub channels: Vec<String>,
    /// The planned budget in minor units.
    #[serde(default)]
    pub budget_planned_minor: Option<i64>,
    /// The budget's currency.
    #[serde(default)]
    pub budget_currency: Option<String>,
    /// The template it started from.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub template_id: Option<Uuid>,
}

/// Payload of `campaigns.campaign.updated`: changed fields. The description is a document of up
/// to 100 KB, so it never travels in `changes`: only that it changed and its sizes (ADR-0006).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CampaignUpdatedV1 {
    /// Changed fields, except the description.
    pub changes: BTreeMap<String, FieldChange>,
    /// Whether the description changed.
    #[serde(default)]
    pub description_changed: bool,
    /// The description's size in bytes before the change (0 when it was empty).
    #[serde(default)]
    pub description_bytes_before: u64,
    /// The description's size in bytes after the change (0 when it was cleared).
    #[serde(default)]
    pub description_bytes_after: u64,
}

/// Payload of `campaigns.campaign.launched`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CampaignLaunchedV1 {
    /// The status before.
    pub from: CampaignStatus,
}

/// Payload of `campaigns.campaign.paused`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CampaignPausedV1 {
    /// Whether a note was given (the note itself stays in the record).
    #[serde(default)]
    pub has_note: bool,
}

/// Payload of `campaigns.campaign.resumed`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CampaignResumedV1 {}

/// Payload of `campaigns.campaign.stopped`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CampaignStoppedV1 {
    /// The status before.
    pub from: CampaignStatus,
    /// The reason.
    pub reason: StopReason,
    /// What happens to open tasks.
    pub open_tasks: OpenTasks,
}

/// Payload of `campaigns.campaign.completed`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CampaignCompletedV1 {}

/// Payload of `campaigns.campaign.measuring`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CampaignMeasuringV1 {
    /// The status before, `stopped` or `completed`.
    pub from: CampaignStatus,
}

/// Payload of `campaigns.campaign.closed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CampaignClosedV1 {
    /// Whether the goal was met.
    pub met: bool,
    /// The decision.
    pub decision: Decision,
    /// Windows waived at closing.
    #[serde(default)]
    pub waived: Vec<WindowKey>,
}

/// Payload of `campaigns.campaign.reopened`: an audited administrator action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CampaignReopenedV1 {
    /// Why the campaign was reopened, at most 500 characters.
    #[schemars(length(max = 500))]
    pub reason: String,
}

/// Payload of `campaigns.campaign.deleted`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CampaignDeletedV1 {}

/// Payload of `campaigns.agent.engaged`: an agent made its first write to the campaign. The
/// source is the thread, loop-run or `pat` reference; no content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentEngagedV1 {
    /// The agent source, `TH-n`, `L-n/run-m` or `pat`.
    pub source: String,
    /// The tool that wrote first, `campaigns.update` and the like.
    pub tool: String,
}

/// Payload of `campaigns.goal.set`: the first goal of a campaign.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GoalSetV1 {
    /// The goal version.
    pub version: i32,
    /// The catalog metric.
    pub metric_key: String,
    /// How leads are credited.
    pub model: GoalModel,
    /// The target.
    pub target: f64,
    /// When it is judged, `YYYY-MM-DD`.
    pub due_date: String,
}

/// Payload of `campaigns.goal.changed`: a later version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GoalChangedV1 {
    /// The new goal version.
    pub version: i32,
    /// The changed fields.
    pub changes: BTreeMap<String, FieldChange>,
}

/// Payload of `campaigns.readout.recorded`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReadoutRecordedV1 {
    /// The readout id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The window.
    pub window: WindowKey,
    /// `human`, `waiver` or `agent_draft`.
    pub kind: String,
}

/// Payload of `campaigns.link.created`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkCreatedV1 {
    /// The code.
    pub code: String,
    /// The channel.
    pub channel: String,
}

/// Payload of `campaigns.link.archived`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkArchivedV1 {
    /// The code.
    pub code: String,
}

/// Payload of `campaigns.spend.recorded`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpendRecordedV1 {
    /// The entry id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// Minor units.
    pub amount_minor: i64,
    /// The currency.
    pub currency: String,
    /// The ad platform the entry was imported from (`meta`, `google`, `linkedin`); absent for a
    /// hand entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<String>,
}

/// Payload of `campaigns.spend.updated`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpendUpdatedV1 {
    /// The entry id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The changed fields.
    pub changes: BTreeMap<String, FieldChange>,
    /// The ad platform the entry was imported from; absent for a hand entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<String>,
}

/// Payload of `campaigns.spend.deleted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpendDeletedV1 {
    /// The entry id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The ad platform the entry was imported from; absent for a hand entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<String>,
}

/// Payload of `campaigns.lead.linked`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LeadLinkedV1 {
    /// The campaign key, `MC-n`.
    pub campaign: String,
    /// The person key, `P-n`.
    pub person: String,
    /// The basis.
    pub basis: crate::Basis,
    /// The models credited.
    pub models: Vec<crate::LeadModel>,
}

/// Payload of `campaigns.lead.unlinked`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LeadUnlinkedV1 {
    /// The campaign key, `MC-n`.
    pub campaign: String,
    /// The person key, `P-n`.
    pub person: String,
    /// The basis.
    pub basis: crate::Basis,
    /// Why.
    pub reason: String,
}

/// Payload of `campaigns.import.run_completed`: one ad-spend import run was promoted. Counts only;
/// no account, object or campaign name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImportRunCompletedV1 {
    /// The run id.
    #[schemars(with = "String")]
    pub run_id: Uuid,
    /// The ad account id.
    #[schemars(with = "String")]
    pub account_id: Uuid,
    /// The platform: `meta`, `google` or `linkedin`.
    pub platform: String,
    /// The run kind: `daily`, `backfill`, `resync`, `remap` or `monthly`.
    pub kind: String,
    /// First day of the window, `YYYY-MM-DD`.
    pub window_from: String,
    /// Last day of the window, `YYYY-MM-DD`.
    pub window_to: String,
    /// Days the platform reported.
    pub days_read: i64,
    /// Days whose numbers changed.
    pub days_changed: i64,
    /// Spend entries created, changed or removed.
    pub entries_written: i64,
}

/// Payload of `campaigns.import.account_status_changed`: an ad account moved between `off`,
/// `active` and the problem states.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImportAccountStatusChangedV1 {
    /// The ad account id.
    #[schemars(with = "String")]
    pub account_id: Uuid,
    /// The platform: `meta`, `google` or `linkedin`.
    pub platform: String,
    /// The status before.
    pub from: String,
    /// The status after.
    pub to: String,
}

/// Payload of `campaigns.import.object_mapped`: an ad object was mapped to a campaign, moved to
/// another or unmapped. The subject is the campaign it was mapped to (`mapped`) or left
/// (`unmapped`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImportObjectMappedV1 {
    /// The platform object id (the Campaigns id, not the platform's).
    #[schemars(with = "String")]
    pub object_id: Uuid,
    /// The platform: `meta`, `google` or `linkedin`.
    pub platform: String,
    /// The object kind: `campaign` or `adset`.
    pub object_kind: String,
    /// `mapped` or `unmapped`.
    pub action: String,
    /// Who decided a mapping: `manual`, `utm` or `naming`; absent for `unmapped`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub how: Option<String>,
    /// The campaign key it left, `MC-n`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The campaign key it moved to, `MC-n`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}
