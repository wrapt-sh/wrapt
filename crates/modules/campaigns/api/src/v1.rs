//! DTOs of the CM7a V1 backend (plan `2026-11-02-campaigns-v1-backend.md` section 2): the company
//! currency here, with calendar, portfolio, import and template calls added beside it. Every
//! schema name carries the `Campaign` prefix.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Date, Timestamp, id::UserId};

use crate::{CampaignStatus, CampaignType, GoalSuggestion, Money, UserRef};

/// The company currency of Campaigns and, for an administrator, the rows still in another one
/// (`GET /campaigns/currency`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignCurrency {
    /// Three capital letters, such as `USD`.
    pub currency: String,
    /// Budget and spend rows in another currency; `null` unless the caller is an administrator.
    pub other_currency_rows: Option<CampaignOtherCurrencyRows>,
}

/// Rows in a currency other than the company's, at most 200 of each kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignOtherCurrencyRows {
    /// Campaigns whose planned budget is in another currency.
    pub campaigns: Vec<CampaignOtherCurrencyBudget>,
    /// Spend entries in another currency.
    pub spend: Vec<CampaignOtherCurrencySpend>,
    /// Whether more rows exist than the lists hold.
    pub truncated: bool,
}

/// A campaign budget in another currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignOtherCurrencyBudget {
    /// The campaign key, `MC-n`.
    pub key: String,
    /// The campaign name.
    pub name: String,
    /// The planned budget.
    pub budget: Money,
}

/// A spend entry in another currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignOtherCurrencySpend {
    /// The campaign key, `MC-n`.
    pub campaign_key: String,
    /// The entry id.
    pub spend_id: Uuid,
    /// The day the money was spent.
    pub date: Date,
    /// The amount.
    pub amount: Money,
}

/// The body of `POST /campaigns/currency:change`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CampaignChangeCurrency {
    /// The new company currency: three capital letters.
    pub currency: String,
}

/// The filters of the calendar and the portfolio reads (`GET /campaigns/calendar` and
/// `GET /campaigns/portfolio`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignRangeQuery {
    /// First day of the range.
    pub from: Option<Date>,
    /// Last day of the range.
    pub to: Option<Date>,
    /// Only these types; empty means all.
    #[serde(default)]
    pub types: Vec<CampaignType>,
    /// Only these statuses; empty means all.
    #[serde(default)]
    pub statuses: Vec<CampaignStatus>,
    /// Only these owners; empty means all.
    #[serde(default)]
    pub owners: Vec<UserId>,
    /// The project, a slug or id; `all` reads every project the caller can see (ADR-0112).
    #[serde(default)]
    pub project: Option<String>,
}

/// The campaign calendar: the campaigns of a date range with their markers and pins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignCalendar {
    /// The first day of the range.
    pub from: Date,
    /// The last day of the range.
    pub to: Date,
    /// Today (UTC).
    pub today: Date,
    /// The campaigns, ordered by start then key; at most 500.
    pub items: Vec<CampaignCalendarItem>,
    /// Visible campaigns with no start date; they are not in `items`.
    pub undated: u32,
}

/// One campaign on the calendar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignCalendarItem {
    /// The campaign key, `MC-n`.
    pub key: String,
    /// The name.
    pub name: String,
    /// The type.
    #[serde(rename = "type")]
    pub kind: CampaignType,
    /// The status.
    pub status: CampaignStatus,
    /// The owner.
    pub owner: UserRef,
    /// The first day of the bar.
    pub start: Option<Date>,
    /// The last day of the bar; `null` means always-on.
    pub end: Option<Date>,
    /// Dated moments of the campaign inside the range.
    pub markers: Vec<CampaignCalendarMarker>,
    /// Dated moments of the campaign's partners inside the range.
    pub pins: Vec<CampaignCalendarPin>,
}

/// What a marker marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CampaignMarkerKind {
    /// The launch.
    Launch,
    /// The stop or the planned end.
    Stop,
    /// A readout window falls due.
    Readout,
    /// The current goal is due.
    GoalDue,
}

/// A dated moment of a campaign.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignCalendarMarker {
    /// What it marks.
    pub kind: CampaignMarkerKind,
    /// The day.
    pub date: Date,
    /// A short label.
    pub label: String,
    /// The readout window of a `readout` marker (`launch_30`, `launch_90`, `stop_30`,
    /// `stop_90`); `null` otherwise.
    pub window: Option<String>,
}

/// What a pin pins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CampaignPinKind {
    /// A partner's access starts.
    AccessStart,
    /// A partner's access expires.
    AccessExpiry,
    /// A partner's deliverable was published.
    Published,
}

/// A dated moment of a partner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignCalendarPin {
    /// What it pins.
    pub kind: CampaignPinKind,
    /// The day.
    pub date: Date,
    /// A short label.
    pub label: String,
    /// The partner's id.
    pub partner_key: String,
}

/// The portfolio summary of campaigns overlapping a range.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CampaignPortfolio {
    /// The first day of the range, when one was given.
    pub from: Option<Date>,
    /// The last day of the range, when one was given.
    pub to: Option<Date>,
    /// The currency of the totals; `null` when the campaigns span projects in different
    /// currencies, where no amount is added across currencies (each row keeps its own).
    pub currency: Option<String>,
    /// All campaigns together; persons are counted once. The money figures are `null` when the
    /// campaigns are in different currencies.
    pub totals: CampaignPortfolioFigures,
    /// The figures per type.
    pub by_type: Vec<CampaignPortfolioGroup>,
    /// The figures per campaign.
    pub rows: Vec<CampaignPortfolioRow>,
    /// Why influenced numbers do not add up.
    pub caveat: String,
}

/// The figures of one type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CampaignPortfolioGroup {
    /// The type.
    #[serde(rename = "type")]
    pub kind: CampaignType,
    /// Its figures.
    pub figures: CampaignPortfolioFigures,
}

/// The figures of one campaign.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CampaignPortfolioRow {
    /// The campaign key, `MC-n`.
    pub key: String,
    /// The name.
    pub name: String,
    /// The type.
    #[serde(rename = "type")]
    pub kind: CampaignType,
    /// The status.
    pub status: CampaignStatus,
    /// The owner.
    pub owner: UserRef,
    /// The decision of the recorded verdict (`scale`, `iterate` or `stop`), once closed.
    pub verdict: Option<String>,
    /// Its figures.
    pub figures: CampaignPortfolioFigures,
}

/// Figures of a set of campaigns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CampaignPortfolioFigures {
    /// How many campaigns.
    pub campaigns: u32,
    /// How many of them are live.
    pub live: u32,
    /// Spend inside the range in the company currency; `null` when there is none.
    pub spend: Option<Money>,
    /// Planned budgets in the company currency; `null` when there are none.
    pub budget_planned: Option<Money>,
    /// Distinct leads.
    pub leads: u32,
    /// Spend per lead; `null` without spend or leads.
    pub cost_per_lead: Option<Money>,
    /// Pipeline in the company currency; `null` when unavailable.
    pub pipeline: Option<Money>,
    /// Won deals.
    pub won: u32,
    /// Mean goal attainment over the campaigns with a measurable goal, 0 to 1.5.
    pub goal_attainment: Option<f64>,
}

// ---- attendee import (plan 2.4) --------------------------------------------------------------

/// The body of `POST /campaigns/{key}/attendees:import`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CampaignImportAttendees {
    /// The attendee list as CSV text (UTF-8, at most 1 MiB and 2000 data rows; an agent may send
    /// 20): a header row with `email` and optional `name`, in any order and case.
    pub csv: String,
    /// What the list is, for the evidence: "Attendee of <source_label>"; 1 to 200 characters.
    pub source_label: String,
    /// Where the list came from, an http or https address.
    #[serde(default)]
    pub url: Option<String>,
    /// Report what would be linked and write nothing.
    #[serde(default)]
    pub dry_run: bool,
}

/// A person row of an import result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignAttendeePerson {
    /// The row in the file, the header being row 1.
    pub row: u32,
    /// The CRM person key, `P-n`.
    pub person_key: String,
    /// The person's name as the CRM shows it.
    pub name: String,
}

/// An attendee with no CRM person: returned to the caller, never stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignAttendeeSuggestion {
    /// The row in the file.
    pub row: u32,
    /// The address as given.
    pub email: String,
    /// The name as given.
    pub name: Option<String>,
}

/// Why a row was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CampaignAttendeeInvalidReason {
    /// The row has no address.
    MissingEmail,
    /// The address is not an email address.
    BadEmail,
    /// The address appeared in an earlier row.
    DuplicateInFile,
}

/// A row that was not read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignAttendeeInvalid {
    /// The row in the file.
    pub row: u32,
    /// Why.
    pub reason: CampaignAttendeeInvalidReason,
}

/// The result of an attendee import (a dry run reports what a real run would do).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignAttendeeImport {
    /// Whether nothing was written.
    pub dry_run: bool,
    /// Data rows read, valid or not.
    pub rows: u32,
    /// New `event_import` links.
    pub linked: Vec<CampaignAttendeePerson>,
    /// An active `event_import` link existed.
    pub already_linked: Vec<CampaignAttendeePerson>,
    /// An `event_import` link was retracted earlier; it stays retracted.
    pub retracted: Vec<CampaignAttendeePerson>,
    /// No CRM person has the address; for the caller to review, never stored or created.
    pub suggested: Vec<CampaignAttendeeSuggestion>,
    /// Rows that were not read.
    pub invalid: Vec<CampaignAttendeeInvalid>,
    /// Rows whose person was erased; nothing was linked.
    pub erased: u32,
}

// ---- holdout and A/B link (plan 2.5) -----------------------------------------------------------

/// A holdout definition: a group deliberately left out of the campaign, to measure its effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CampaignHoldout {
    /// Who is held out, in words, 1 to 500 characters. It must not hold personal data.
    pub audience: String,
    /// The share of the audience held out, 1 to 50.
    pub size_pct: u8,
    /// How long the holdout lasts, in days, 1 to 365.
    pub duration_days: u16,
    /// A note, at most 2000 characters.
    #[serde(default)]
    pub note: Option<String>,
}

/// The A/B test a campaign is linked to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CampaignExperimentRef {
    /// The test key, `AB-n`.
    pub key: String,
    /// The title.
    pub title: String,
    /// The test's status.
    pub status: String,
    /// Where the test is.
    pub url: String,
}

/// The lift of the linked test's primary metric.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CampaignLift {
    /// The primary metric's name.
    pub metric: String,
    /// The treatment variant, against control.
    pub variant: String,
    /// The relative lift.
    pub relative_lift: f64,
    /// The lower end of the interval.
    pub ci_low: f64,
    /// The upper end of the interval.
    pub ci_high: f64,
    /// The interval's confidence level: `1 - alpha` of the experiment (0.95 by default).
    pub level: f64,
    /// Taken from an interim snapshot, not a decision-grade one.
    pub interim: bool,
    /// `causal`.
    pub label: String,
}

/// Why no lift is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CampaignLiftUnavailable {
    /// The test has no results yet.
    NoResults,
    /// A sample ratio mismatch: the figure cannot be trusted.
    Srm,
    /// The test has several treatments; one lift would mislead.
    MultipleTreatments,
    /// The test has no primary metric.
    NoPrimaryMetric,
}

/// A campaign's holdout or linked A/B test (`GET /campaigns/{key}/experiment`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CampaignExperiment {
    /// The linked test; `null` when none is linked or the caller cannot read it.
    pub ab: Option<CampaignExperimentRef>,
    /// The holdout definition; a definition alone has no lift figure.
    pub holdout: Option<CampaignHoldout>,
    /// The lift from the linked test's results.
    pub lift: Option<CampaignLift>,
    /// Why `lift` is empty although a test is linked.
    pub lift_unavailable: Option<CampaignLiftUnavailable>,
}

/// The body of `POST /campaigns/{key}:setExperiment`: links, replaces or clears. At most one of
/// the two fields is set; both `null` clears.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CampaignSetExperiment {
    /// The A/B test to link, `AB-n`.
    #[serde(default)]
    pub ab_key: Option<String>,
    /// The holdout definition.
    #[serde(default)]
    pub holdout: Option<CampaignHoldout>,
}

/// A campaign type template as the editor shows it (`GET /campaigns/templates`): the preset a new
/// campaign of the type starts from. Built-in templates can be edited, never deleted; custom ones
/// (several per type) can be deleted while no campaign uses them. An edit changes only campaigns
/// made afterwards. Template text is admin-authored configuration: it holds no personal data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CampaignTemplateEditable {
    /// The id.
    pub id: Uuid,
    /// The campaign type it serves; never changes.
    #[serde(rename = "type")]
    #[schema(rename = "type")]
    pub campaign_type: CampaignType,
    /// The label, 1 to 100 characters.
    pub label: String,
    /// Suggested channels, at most 20.
    pub channels: Vec<String>,
    /// The funnel stage to stress (a funnel stage key such as `leads`), or `null` for none.
    pub funnel_emphasis: Option<String>,
    /// A suggested goal metric.
    pub goal_suggestion: Option<GoalSuggestion>,
    /// Suggested task titles, at most 30.
    pub milestone_tasks: Vec<String>,
    /// Suggested page sections.
    pub sections: Vec<String>,
    /// `true` for the eleven shipped templates.
    pub built_in: bool,
    /// The version, also the ETag.
    pub version: i32,
    /// When it last changed.
    pub updated_at: Timestamp,
}

/// The metric a template suggests as the goal, as an editor sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CampaignTemplateGoal {
    /// The catalog metric, `MET-n`.
    pub metric_key: String,
}

/// The body of `POST /campaigns/templates`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CampaignTemplateInput {
    /// The campaign type it serves.
    #[serde(rename = "type")]
    #[schema(rename = "type")]
    pub campaign_type: CampaignType,
    /// The label, 1 to 100 characters.
    pub label: String,
    /// Suggested channels, at most 20.
    #[serde(default)]
    pub channels: Vec<String>,
    /// A funnel stage key, or `null` for no emphasis.
    #[serde(default)]
    pub funnel_emphasis: Option<String>,
    /// A suggested goal metric.
    #[serde(default)]
    pub goal_suggestion: Option<CampaignTemplateGoal>,
    /// Suggested task titles, at most 30.
    #[serde(default)]
    pub milestone_tasks: Vec<String>,
    /// Suggested page sections.
    #[serde(default)]
    pub sections: Vec<String>,
}

/// The body of `PATCH /campaigns/templates/{id}`: a merge patch of the same fields, each optional.
/// The type cannot change.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CampaignTemplatePatch {
    /// The type; only the current value is accepted.
    #[serde(
        default,
        rename = "type",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    #[schema(rename = "type")]
    pub campaign_type: Option<CampaignType>,
    /// A new label.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub label: Option<String>,
    /// The whole channel list.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub channels: Option<Vec<String>>,
    /// A funnel stage key; `null` clears it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub funnel_emphasis: Option<Option<String>>,
    /// A suggested goal metric; `null` clears it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub goal_suggestion: Option<Option<CampaignTemplateGoal>>,
    /// The whole task title list.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub milestone_tasks: Option<Vec<String>>,
    /// The whole section list.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub sections: Option<Vec<String>>,
}
