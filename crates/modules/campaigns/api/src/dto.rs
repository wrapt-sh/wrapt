//! Read DTOs of the Campaigns REST contract (plan `2026-11-01-campaigns-backend.md` section 4).
//! Names are never replaced by bare ids (working rule 6): people are [`UserRef`]s.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Date, Timestamp, Version, id::UserId};

use crate::{
    CampaignId, CampaignStatus, CampaignType, Decision, Direction, GoalModel, LinkKind,
    ReadoutKind, StopReason, Visibility, WindowBase, WindowKey, WindowState,
};

/// A person, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UserRef {
    /// The user id.
    pub id: UserId,
    /// The display name.
    pub name: String,
    /// The handle, such as `@maya`.
    pub handle: String,
}

/// An amount in minor units of an ISO 4217 currency.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Money {
    /// Minor units (cents), never negative.
    pub amount_minor: i64,
    /// Three capital letters, such as `USD`.
    pub currency: String,
}

/// One entry of the page's "links and assets" list (`campaign.links`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CampaignLink {
    /// The address.
    pub url: String,
    /// What to show.
    pub title: String,
    /// What it is.
    pub kind: LinkKind,
}

/// Why and by whom a campaign was stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StopInfo {
    /// The reason.
    pub reason: StopReason,
    /// A note, if one was given.
    pub note: Option<String>,
    /// Who stopped it.
    pub by: UserRef,
    /// When.
    pub at: Timestamp,
}

/// A verdict that overrides the computed one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VerdictOverride {
    /// The decision the closer chose.
    pub to: Decision,
    /// Why.
    pub reason: String,
}

/// Windows that were waived at closing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VerdictWaiver {
    /// Why.
    pub reason: String,
    /// The waived windows.
    pub windows: Vec<WindowKey>,
}

/// A correction of the verdict's learning after closing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VerdictCorrection {
    /// When.
    pub at: Timestamp,
    /// Who.
    pub by: UserRef,
    /// Why.
    pub reason: String,
    /// The learning before the correction.
    pub was: String,
}

/// The verdict of a closed campaign: what the closer sent and, from CM3a, the computed one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignVerdict)]
pub struct Verdict {
    /// Whether the goal was met.
    pub met: bool,
    /// What to do next.
    pub decision: Decision,
    /// The cost per result, when one currency has spend and results.
    pub cost_per_result: Option<Money>,
    /// What was learned.
    pub learn: String,
    /// The computed verdict (CM3a), as stored.
    pub computed: Option<crate::VerdictComputed>,
    /// An override of the computed decision.
    #[serde(rename = "override")]
    #[schema(rename = "override")]
    pub override_: Option<VerdictOverride>,
    /// Windows waived at closing.
    pub waiver: Option<VerdictWaiver>,
    /// Corrections of the learning, oldest first.
    pub corrections: Vec<VerdictCorrection>,
    /// Who closed the campaign.
    pub by: UserRef,
    /// When.
    pub at: Timestamp,
}

/// One version of a campaign's primary goal; the latest is current.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignGoal)]
pub struct Goal {
    /// The version, from 1.
    pub version: i32,
    /// The catalog metric, `MET-n`.
    pub metric_key: String,
    /// The metric's catalog name.
    pub metric_name: String,
    /// The pinned catalog version, once pinned.
    pub metric_version: Option<i32>,
    /// How leads are credited.
    pub model: GoalModel,
    /// The target value.
    pub target: f64,
    /// Which way the metric must move.
    pub direction: Direction,
    /// When the target is judged.
    pub due_date: Date,
    /// Thirty or ninety days.
    pub window_days: i32,
    /// How many days before a conversion a touch counts, 1 to 180.
    pub lookback_days: i32,
    /// The expected curve, `null` for linear.
    pub curve: Option<crate::GoalCurve>,
    /// Secondary metrics.
    pub secondary: Vec<Value>,
    /// Guardrail metrics.
    pub guardrails: Vec<Value>,
    /// Who set this version.
    pub set_by: UserRef,
    /// Why it was changed; required after launch.
    pub reason: Option<String>,
    /// When.
    pub set_at: Timestamp,
}

/// A tracked link with its UTM parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TrackedLink {
    /// The short code; it is also `utm_content`.
    pub code: String,
    /// Where it leads.
    pub destination_url: String,
    /// `utm_source`.
    pub utm_source: String,
    /// `utm_medium`.
    pub utm_medium: String,
    /// `utm_campaign`, the campaign slug.
    pub utm_campaign: String,
    /// `utm_content`, the code.
    pub utm_content: String,
    /// `utm_term`.
    pub utm_term: Option<String>,
    /// The channel.
    pub channel: String,
    /// The placement.
    pub placement: String,
    /// A partner reference, when the link belongs to a partner.
    pub partner_ref: Option<String>,
    /// Whether the link was retired.
    pub archived: bool,
    /// The destination with the UTM parameters.
    pub url: String,
    /// When it was created.
    pub created_at: Timestamp,
}

/// One change of a spend entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpendChange {
    /// When.
    pub at: Timestamp,
    /// Who.
    pub by: UserRef,
    /// The values before.
    pub from: Value,
    /// The values after.
    pub to: Value,
}

/// A manual spend entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpendEntry {
    /// The id.
    pub id: Uuid,
    /// The day of the spend.
    pub date: Date,
    /// The amount.
    pub amount: Money,
    /// The channel.
    pub channel: String,
    /// A note.
    pub note: String,
    /// The invoice, if linked.
    pub invoice_url: Option<String>,
    /// Always `manual` in CM1.
    pub source: String,
    /// Who entered it.
    pub created_by: UserRef,
    /// Earlier values, oldest first.
    pub history: Vec<SpendChange>,
    /// When.
    pub created_at: Timestamp,
    /// The entry's version.
    pub version: Version,
}

/// A task of the campaign, as indexed from `tasks.task.*` events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TaskIndexRow {
    /// The task key.
    pub task_key: String,
    /// The title.
    pub title: String,
    /// The status.
    pub status: String,
    /// The assignee.
    pub owner: Option<UserRef>,
    /// The due date.
    pub due_date: Option<Date>,
    /// Last change.
    pub updated_at: Timestamp,
}

/// A waiver of a readout window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WindowWaiver {
    /// Why.
    pub reason: String,
    /// Who.
    pub by: UserRef,
    /// When.
    pub at: Timestamp,
}

/// One of the four derived readout windows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReadoutWindow {
    /// Which window.
    pub key: WindowKey,
    /// What it counts from.
    pub base: WindowBase,
    /// Thirty or ninety.
    pub days: i32,
    /// When it is due; the due day is ready.
    pub due_date: Date,
    /// Where it stands.
    pub state: WindowState,
    /// When it was taken or waived.
    pub taken_at: Option<Timestamp>,
    /// The readout that took it.
    pub readout_id: Option<Uuid>,
    /// The waiver, when waived.
    pub waiver: Option<WindowWaiver>,
    /// The frozen numbers of the readout that took the window.
    pub numbers: Option<Value>,
    /// How fresh the data of those numbers was.
    pub data_through: Option<Timestamp>,
    /// The verdict drafted from those numbers.
    pub draft_verdict: Option<Value>,
}

/// A recorded readout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Readout {
    /// The id.
    pub id: Uuid,
    /// The window.
    pub window: WindowKey,
    /// When.
    pub taken_at: Timestamp,
    /// The text, an editor document.
    pub text: Option<Value>,
    /// Who wrote it.
    pub kind: ReadoutKind,
    /// Who.
    pub author: UserRef,
    /// The numbers frozen when it was taken: goal, pacing, funnel, views, coverage, spend and the
    /// metric versions. Never recomputed.
    pub numbers: Option<Value>,
    /// How fresh the data was.
    pub data_through: Option<Timestamp>,
    /// The verdict computed from the numbers.
    pub draft_verdict: Option<Value>,
}

/// The metric a template suggests as the goal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GoalSuggestion {
    /// The catalog metric, `MET-n`.
    pub metric_key: String,
    /// What to show.
    pub label: String,
    /// Whether the metric can be a goal now; the dialog pre-fills the goal only when `true`.
    #[serde(default)]
    pub measurable: bool,
}

/// A campaign.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Campaign {
    /// The key, `MC-n`.
    pub key: String,
    /// The id.
    pub id: CampaignId,
    /// The version, also the ETag.
    pub version: Version,
    /// The unique short name used in UTM.
    pub slug: String,
    /// The name.
    pub name: String,
    /// The kind.
    #[serde(rename = "type")]
    #[schema(rename = "type")]
    pub campaign_type: CampaignType,
    /// Where it is in its life.
    pub status: CampaignStatus,
    /// The owner.
    pub owner: UserRef,
    /// The team, without the owner.
    pub team: Vec<UserRef>,
    /// Who can read it.
    pub visibility: Visibility,
    /// The start date.
    pub start: Option<Date>,
    /// The end date.
    pub end: Option<Date>,
    /// The planned budget.
    pub budget_planned: Option<Money>,
    /// Spend in the company currency; `null` means no spend was entered. Rows in another
    /// currency are not counted (see `GET /campaigns/currency`).
    pub spend_total: Option<Money>,
    /// The audience.
    pub audience: String,
    /// The channels.
    pub channels: Vec<String>,
    /// The description, an editor document.
    pub description: Option<Value>,
    /// The links and assets.
    pub links: Vec<CampaignLink>,
    /// The template it started from.
    pub template_id: Option<Uuid>,
    /// When it went live.
    pub launched_at: Option<Timestamp>,
    /// When it was stopped.
    pub stopped_at: Option<Timestamp>,
    /// Why it was stopped.
    pub stop: Option<StopInfo>,
    /// The note of the current pause.
    pub paused_note: Option<String>,
    /// When it was closed.
    pub closed_at: Option<Timestamp>,
    /// The verdict, once closed.
    pub verdict: Option<Verdict>,
    /// The current goal.
    pub goal: Option<Goal>,
    /// Why the campaign cannot be tracked, instead of a tracked link.
    pub not_trackable_reason: Option<String>,
    /// The lifecycle actions the caller may take now, from the state and the caller's role;
    /// the guards are not evaluated.
    pub allowed_actions: Vec<String>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

/// Progress of the goal in a headline; `current` stays empty until the evaluator exists (CM3a).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct HeadlineGoal {
    /// The catalog metric.
    pub metric_key: String,
    /// The target.
    pub target: f64,
    /// The current value, when evaluated.
    pub current: Option<f64>,
    /// When the target is judged.
    pub due_date: Date,
}

/// The headline of a campaign (C18 and `GET :headline`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Headline {
    /// The key.
    pub key: String,
    /// The status.
    pub status: CampaignStatus,
    /// The goal and its progress.
    pub goal: Option<HeadlineGoal>,
    /// Spend in the company currency; `null` when no spend was entered.
    pub spend: Option<Money>,
    /// Linked leads.
    pub leads: i64,
    /// Cost per lead, whenever the campaign has spend and at least one lead.
    pub cost_per_lead: Option<Money>,
    /// How fresh the numbers are.
    pub data_through: Option<Timestamp>,
}

/// A created tracked link and what the caller should know about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewLinkResult {
    /// The link.
    #[serde(flatten)]
    pub link: TrackedLink,
    /// Warning codes: `campaigns.link_hosts_unset` when no host allow-list is configured.
    pub warnings: Vec<String>,
}

/// The built UTM address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UtmResult {
    /// The destination with the UTM parameters.
    pub url: String,
    /// The UTM parameters that were set.
    pub params: std::collections::BTreeMap<String, String>,
    /// Warning codes, as for a tracked link.
    pub warnings: Vec<String>,
}

/// Spend against the plan, in the company currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Burn {
    /// The currency.
    pub currency: String,
    /// Spent so far, minor units.
    pub spent_minor: i64,
    /// The plan in this currency, when a budget in it was planned.
    pub planned_minor: Option<i64>,
}

/// The spend entries of a campaign with their total; an empty list means no spend was entered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpendSummary {
    /// The entries, oldest day first.
    pub items: Vec<SpendEntry>,
    /// The total in the company currency; `null` when no spend was entered.
    pub total: Option<Money>,
    /// The planned budget.
    pub budget_planned: Option<Money>,
    /// Spent against planned; `null` when no spend was entered.
    pub burn: Option<Burn>,
    /// Entries in another currency than the company's, left out of the total and the burn.
    pub other_currency_rows: u32,
}

/// A task created for a campaign.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignTaskCreated {
    /// The task key, `T-n`.
    pub task_key: String,
}
