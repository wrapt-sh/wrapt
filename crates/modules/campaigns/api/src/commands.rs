//! Commands and request bodies. Input objects refuse unknown members (ADR-0004). Merge patches:
//! absence keeps a value and null clears a nullable one.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Date, id::UserId};

use crate::{
    CampaignLink, CampaignType, Decision, Direction, GoalModel, Money, OpenTasks, StopReason,
    TaskMode, Visibility,
};

/// The primary goal: a catalog metric, a target and a date.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetGoal {
    /// The catalog metric, `MET-n`.
    pub metric_key: String,
    /// How leads are credited; defaults to `first` (CMP-FR-12).
    #[serde(default)]
    pub model: Option<GoalModel>,
    /// The target value.
    pub target: f64,
    /// Which way the metric must move; defaults to `up`.
    #[serde(default)]
    pub direction: Option<Direction>,
    /// When the target is judged.
    pub due_date: Date,
    /// Thirty or ninety days; defaults to 30.
    #[serde(default)]
    pub window_days: Option<i32>,
    /// How many days before a conversion a touch counts, 1 to 180; defaults to the setting
    /// `campaigns.lookback_days`.
    #[serde(default)]
    pub lookback_days: Option<i32>,
    /// The expected curve; absent keeps linear.
    #[serde(default)]
    pub curve: Option<crate::GoalCurve>,
    /// Secondary metrics.
    #[serde(default)]
    pub secondary: Option<Vec<Value>>,
    /// Guardrail metrics.
    #[serde(default)]
    pub guardrails: Option<Vec<Value>>,
    /// Why the goal changes; required once the campaign has left draft and planned.
    #[serde(default)]
    pub reason: Option<String>,
}

/// A tracked link to create. `utm_content` is the code and cannot be supplied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewTrackedLink {
    /// Where the link leads; http or https.
    pub destination_url: String,
    /// `utm_source`.
    pub utm_source: String,
    /// `utm_medium`.
    pub utm_medium: String,
    /// `utm_term`.
    #[serde(default)]
    pub utm_term: Option<String>,
    /// The channel.
    #[serde(default)]
    pub channel: Option<String>,
    /// The placement.
    #[serde(default)]
    pub placement: Option<String>,
    /// A partner reference.
    #[serde(default)]
    pub partner_ref: Option<String>,
    /// A wanted code, when free; otherwise one is generated.
    #[serde(default)]
    pub code: Option<String>,
}

/// `POST /campaigns`: a draft. Everyone creates.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateCampaign {
    /// The name, 1 to 200 characters.
    pub name: String,
    /// The kind; defaults to `other`, or the template's.
    #[serde(default, rename = "type")]
    #[schema(rename = "type")]
    pub campaign_type: Option<CampaignType>,
    /// The owner; defaults to the caller.
    #[serde(default)]
    pub owner: Option<UserId>,
    /// The start date.
    #[serde(default)]
    pub start: Option<Date>,
    /// The end date.
    #[serde(default)]
    pub end: Option<Date>,
    /// The planned budget.
    #[serde(default)]
    pub budget_planned: Option<Money>,
    /// The audience.
    #[serde(default)]
    pub audience: Option<String>,
    /// The channels.
    #[serde(default)]
    pub channels: Option<Vec<String>>,
    /// The slug; derived from the name when absent.
    #[serde(default)]
    pub slug: Option<String>,
    /// The description, an editor document.
    #[serde(default)]
    pub description: Option<Value>,
    /// Who can read it; defaults to `org`.
    #[serde(default)]
    pub visibility: Option<Visibility>,
    /// A template; it fills only the fields not sent.
    #[serde(default)]
    pub template_id: Option<Uuid>,
    /// The primary goal.
    #[serde(default)]
    pub goal: Option<SetGoal>,
    /// Tracked links to create with the campaign.
    #[serde(default)]
    pub links: Option<Vec<NewTrackedLink>>,
    /// Create the template's suggested tasks.
    #[serde(default)]
    pub seed_tasks: Option<bool>,
    /// The project to create in, a slug or id; the `project` query parameter wins. Absent: the
    /// caller's only project, or the Default project while isolation is off (ADR-0112).
    #[serde(default)]
    pub project: Option<String>,
}

/// One planned message of a campaign plan: the text for a channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanMessage {
    /// The channel the message is for.
    pub channel: String,
    /// The message text.
    pub text: String,
}

/// The `plan` object of an agent's `campaigns.create`: a whole draft campaign with its goal,
/// budget, seed tasks, tracked links, messages and measurement plan, held for a person's yes as one
/// `campaigns.plan` proposal (plan decision D8 and amendment A1). The campaign fields are those of
/// [`CreateCampaign`]; a goal and a planned budget are allowed here only.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CampaignPlan {
    /// The name, 1 to 200 characters.
    pub name: String,
    /// The kind; defaults to `other`.
    #[serde(default, rename = "type")]
    #[schema(rename = "type")]
    pub campaign_type: Option<CampaignType>,
    /// The owner; defaults to the person the agent acts for.
    #[serde(default)]
    pub owner: Option<UserId>,
    /// The start date; not in the past.
    #[serde(default)]
    pub start: Option<Date>,
    /// The end date; not before the start.
    #[serde(default)]
    pub end: Option<Date>,
    /// The planned budget.
    #[serde(default)]
    pub budget_planned: Option<Money>,
    /// The audience.
    #[serde(default)]
    pub audience: Option<String>,
    /// The channels.
    #[serde(default)]
    pub channels: Option<Vec<String>>,
    /// The description, an editor document.
    #[serde(default)]
    pub description: Option<Value>,
    /// Who can read it; defaults to `org`.
    #[serde(default)]
    pub visibility: Option<Visibility>,
    /// The primary goal; the metric is read as the caller, which needs `product:read`.
    #[serde(default)]
    pub goal: Option<SetGoal>,
    /// Seed tasks, created through Tasks when the plan is approved (at most 30).
    #[serde(default)]
    pub tasks: Option<Vec<NewCampaignTask>>,
    /// Tracked links (at most 20).
    #[serde(default)]
    pub links: Option<Vec<NewTrackedLink>>,
    /// The planned messages per channel (at most 30).
    #[serde(default)]
    pub messages: Option<Vec<PlanMessage>>,
    /// How the campaign will be measured, free text.
    #[serde(default)]
    pub measurement_plan: Option<String>,
    /// The project the campaign is created in, a slug or id (ADR-0112); absent: the approver's
    /// only project, or the Default project while isolation is off.
    #[serde(default)]
    pub project: Option<String>,
}

/// `PATCH /campaigns/{key}`: a merge patch.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CampaignPatch {
    /// A new name.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub name: Option<String>,
    /// A new type; only while the campaign is a draft.
    #[serde(
        default,
        rename = "type",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    #[schema(rename = "type")]
    pub campaign_type: Option<CampaignType>,
    /// A new owner.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub owner: Option<UserId>,
    /// The whole team, replacing the old one.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub team: Option<Vec<UserId>>,
    /// The start date, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub start: Option<Option<Date>>,
    /// The end date, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub end: Option<Option<Date>>,
    /// The planned budget, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub budget_planned: Option<Option<Money>>,
    /// The audience.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub audience: Option<String>,
    /// The channels, replacing the old list.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub channels: Option<Vec<String>>,
    /// The description, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub description: Option<Option<Value>>,
    /// The links and assets, replacing the old list.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub links: Option<Vec<CampaignLink>>,
    /// Who can read it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub visibility: Option<Visibility>,
    /// A new slug; locked once a tracked link exists or the campaign has left draft and planned.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub slug: Option<String>,
    /// Why the campaign cannot be tracked, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub not_trackable_reason: Option<Option<String>>,
}

impl CampaignPatch {
    /// Whether the patch changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// `POST :pause`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PauseCampaign {
    /// Why it is paused.
    #[serde(default)]
    pub note: Option<String>,
}

/// `POST :stop`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StopCampaign {
    /// The reason.
    pub reason: StopReason,
    /// A note.
    #[serde(default)]
    pub note: Option<String>,
    /// What to do with open tasks.
    pub open_tasks: OpenTasks,
}

/// Waives the windows that are not taken when closing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WaiveWindows {
    /// Why.
    pub reason: String,
}

/// The verdict a closer sends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewVerdict {
    /// Whether the goal was met. Omit it to use the computed value; a different value needs
    /// `override.reason`, and a goal that cannot be measured needs it.
    #[serde(default)]
    pub met: Option<bool>,
    /// What to do next.
    pub decision: Decision,
    /// What was learned.
    pub learn: String,
    /// The cost per result.
    #[serde(default)]
    pub cost_per_result: Option<Money>,
    /// An override of the computed decision.
    #[serde(default, rename = "override")]
    #[schema(rename = "override")]
    pub override_: Option<crate::VerdictOverride>,
    /// Waives every window not yet taken; needed when any is open.
    #[serde(default)]
    pub waive: Option<WaiveWindows>,
}

/// `POST :close`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CloseCampaign {
    /// The verdict.
    pub verdict: NewVerdict,
}

/// `POST :reopen`, administrators only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReopenCampaign {
    /// Why.
    pub reason: String,
}

/// `POST :correct_verdict`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CorrectVerdict {
    /// The corrected learning.
    pub learn: String,
    /// Why.
    pub reason: String,
}

/// A lifecycle action with its input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleCommand {
    /// Draft to planned.
    Plan,
    /// Planned to live.
    Launch,
    /// Live to paused.
    Pause(PauseCampaign),
    /// Paused to live.
    Resume,
    /// Live or paused to stopped.
    Stop(StopCampaign),
    /// Live to completed.
    Complete,
    /// Stopped or completed to measuring.
    Measure,
    /// Measuring to closed.
    Close(CloseCampaign),
    /// Stopped to live.
    Reopen(ReopenCampaign),
    /// Correct the verdict's learning.
    CorrectVerdict(CorrectVerdict),
}

impl LifecycleCommand {
    /// The action this command performs.
    #[must_use]
    pub const fn action(&self) -> crate::LifecycleAction {
        use crate::LifecycleAction as A;
        match self {
            Self::Plan => A::Plan,
            Self::Launch => A::Launch,
            Self::Pause(_) => A::Pause,
            Self::Resume => A::Resume,
            Self::Stop(_) => A::Stop,
            Self::Complete => A::Complete,
            Self::Measure => A::Measure,
            Self::Close(_) => A::Close,
            Self::Reopen(_) => A::Reopen,
            Self::CorrectVerdict(_) => A::CorrectVerdict,
        }
    }
}

/// `POST /campaigns:utm`: the stateless UTM builder. `content` is for previews only; a tracked
/// link's `utm_content` is always its code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UtmRequest {
    /// The page the link leads to; http or https.
    pub destination_url: String,
    /// `utm_campaign`; the campaign slug.
    #[serde(default)]
    pub slug: Option<String>,
    /// `utm_source`.
    pub source: String,
    /// `utm_medium`.
    pub medium: String,
    /// `utm_content`.
    #[serde(default)]
    pub content: Option<String>,
    /// `utm_term`.
    #[serde(default)]
    pub term: Option<String>,
}

/// `POST /campaigns/{key}/spend`: a manual spend entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewSpend {
    /// The day of the spend.
    pub date: Date,
    /// The amount.
    pub amount: Money,
    /// The channel.
    #[serde(default)]
    pub channel: Option<String>,
    /// A note.
    #[serde(default)]
    pub note: Option<String>,
    /// The invoice, an http or https address.
    #[serde(default)]
    pub invoice_url: Option<String>,
}

/// `PATCH /campaigns/{key}/spend/{id}`: a merge patch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SpendPatch {
    /// A new day.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub date: Option<Date>,
    /// A new amount.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub amount: Option<Money>,
    /// A new channel.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub channel: Option<String>,
    /// A new note.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub note: Option<String>,
    /// The invoice, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub invoice_url: Option<Option<String>>,
}

impl SpendPatch {
    /// Whether the patch changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// `POST /campaigns/{key}/readouts/{window}:take`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TakeReadout {
    /// What was found, an editor document.
    #[serde(default)]
    pub text: Option<Value>,
    /// Adopts an agent draft's text and numbers' draft verdict.
    #[serde(default)]
    pub from_draft: Option<Uuid>,
}

/// `POST /campaigns/{key}/readouts/{window}:waive`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WaiveReadout {
    /// Why the window is waived.
    pub reason: String,
}

/// `POST /campaigns/{key}/tasks`: a task of the campaign, created through Tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewCampaignTask {
    /// The title.
    pub title: String,
    /// The task type; defaults to `mkt`.
    #[serde(default, rename = "type")]
    #[schema(rename = "type")]
    pub task_type: Option<String>,
    /// The assignee.
    #[serde(default)]
    pub assignee_id: Option<UserId>,
    /// The due date.
    #[serde(default)]
    pub due_date: Option<Date>,
    /// `create` by default, or `suggest`.
    #[serde(default)]
    pub mode: Option<TaskMode>,
    /// A plain-text description, at most 4000 characters; addresses are masked.
    #[serde(default)]
    pub description: Option<String>,
}

/// The read-only campaign list agents use: a few filters over the registry's query runner, the
/// same visibility as the REST list.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListCampaigns {
    /// Only these statuses; empty means every status.
    #[serde(default)]
    pub status: Vec<crate::CampaignStatus>,
    /// Only campaigns the caller owns or is in the team of.
    #[serde(default)]
    pub mine: bool,
    /// Free text over name, slug and audience.
    #[serde(default)]
    pub text: Option<String>,
    /// The page size, 1 to 200; the default is the platform's.
    #[serde(default)]
    pub limit: Option<u32>,
    /// The continuation token of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The project, a slug or id; `all` lists every project the caller can see (ADR-0112).
    #[serde(default)]
    pub project: Option<String>,
}
