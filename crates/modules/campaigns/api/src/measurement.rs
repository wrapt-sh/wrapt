//! The measurement read contract of CM3a (plan section 5, ADR-0105): goal progress, pacing, the
//! lead list and its totals, the funnel and the self-report aliases. Schema names carry the
//! `Campaign` prefix so the OpenAPI components stay unique.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Date, Timestamp};

use crate::{
    Basis, CurveKind, Direction, FunnelStageKey, GoalModel, GoalState, LeadModel, Money,
    PacingLabel, UserRef,
};

/// How the goal stands now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignGoalProgress)]
pub struct GoalProgress {
    /// The catalog metric, `MET-n`.
    pub metric_key: String,
    /// Its catalog name.
    pub metric_name: String,
    /// The pinned version.
    pub metric_version: Option<i32>,
    /// How leads are credited.
    pub model: GoalModel,
    /// The target.
    pub target: f64,
    /// Which way the metric must move.
    pub direction: Direction,
    /// When the target is judged.
    pub due_date: Date,
    /// Thirty or ninety days.
    pub window_days: i32,
    /// How many days before a conversion a touch counts.
    pub lookback_days: i32,
    /// The measured value, `null` when unmeasured.
    pub current: Option<f64>,
    /// Measured or not.
    pub state: GoalState,
    /// Why it is unmeasured.
    pub unmeasured_reason: Option<String>,
    /// `not attributed` for an observational goal.
    pub label: Option<String>,
}

/// The pacing thresholds in effect, percent of expected.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignPacingThresholds)]
pub struct PacingThresholds {
    /// Above this the goal is ahead.
    pub ahead_pct: f64,
    /// Below this the goal is behind.
    pub behind_pct: f64,
}

/// Pacing against the curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignPacing)]
pub struct Pacing {
    /// Where the goal stands.
    pub label: PacingLabel,
    /// What the curve expects today.
    pub expected_today: f64,
    /// The measured value.
    pub current: f64,
    /// Current over expected, `null` when undefined.
    pub ratio: Option<f64>,
    /// The current rate extended to the due date.
    pub forecast: Option<f64>,
    /// Always `projection`.
    pub forecast_label: String,
    /// The thresholds used.
    pub thresholds: PacingThresholds,
    /// The curve.
    pub curve: CurveKind,
    /// Paused days left out of the curve.
    pub paused_days: i64,
}

/// The attribution figures, each from the lead list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignViews)]
pub struct Views {
    /// People whose first touch was this campaign.
    pub sourced: i64,
    /// People with any touch of this campaign in the window.
    pub influenced: i64,
    /// People whose last non-direct touch was this campaign.
    pub last_non_direct: i64,
    /// People linked by evidence, shown beside and never merged into the model figures.
    pub also_linked: i64,
    /// Converting visitors without a CRM person.
    pub no_crm_person: i64,
    /// Always `influenced counts are not additive across campaigns`.
    pub note: String,
}

/// Persons, each counted once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignCoveragePersons)]
pub struct CoveragePersons {
    /// Converting people attributed to this campaign.
    pub attributed_here: i64,
    /// Converting people attributed to another campaign.
    pub attributed_elsewhere: i64,
    /// Converting people with no tracked touch.
    pub converted_no_tracked_touch: i64,
}

/// Conversion events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignCoverageEvents)]
pub struct CoverageEvents {
    /// Every conversion event.
    pub all_conversions: i64,
    /// Conversion events by consented visitors.
    pub by_consented: i64,
}

/// How much of the goal's conversions the figures can see; each in its own unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignCoverage)]
pub struct Coverage {
    /// In people.
    pub persons: CoveragePersons,
    /// In events.
    pub events: CoverageEvents,
    /// Whether list and aggregate agree.
    pub reconcilable: bool,
    /// `coverage unknown` when the figures cannot be had.
    pub label: Option<String>,
}

/// The pre/post estimate of the launch annotation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignImpact)]
pub struct Impact {
    /// The launch annotation.
    pub annotation_id: Uuid,
    /// Always `pre/post (observational)`.
    pub method: String,
    /// Post minus pre.
    pub estimate: Option<f64>,
    /// The lower end of the interval.
    pub ci_low: Option<f64>,
    /// The upper end of the interval.
    pub ci_high: Option<f64>,
    /// `ok`, `version_mismatch` or the analytics status.
    pub status: String,
    /// Flags such as `confounded`.
    pub flags: Vec<String>,
    /// The metric version the estimate used.
    pub metric_version: Option<i32>,
}

/// A secondary metric.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignSecondaryMetric)]
pub struct SecondaryMetric {
    /// `MET-n`.
    pub metric_key: String,
    /// The name.
    pub name: String,
    /// The pinned version.
    pub version: i32,
    /// Per-day rate since launch.
    pub current: Option<f64>,
    /// Per-day rate over the 28 days before launch.
    pub baseline: Option<f64>,
}

/// A guardrail metric.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignGuardrailMetric)]
pub struct GuardrailMetric {
    /// `MET-n`.
    pub metric_key: String,
    /// The name.
    pub name: String,
    /// The pinned version.
    pub version: i32,
    /// Per-day rate since launch.
    pub current: Option<f64>,
    /// Per-day rate over the 28 days before launch.
    pub baseline: Option<f64>,
    /// How much worse than baseline is tolerated, percent.
    pub tolerance_pct: f64,
    /// Whether it is worse by more than the tolerance.
    pub breached: bool,
}

/// `GET /campaigns/{key}/measurement`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignMeasurement)]
pub struct Measurement {
    /// When these figures were read.
    pub as_of: Timestamp,
    /// How fresh the data is.
    pub data_through: Option<Timestamp>,
    /// The goal, when one is set.
    pub goal: Option<GoalProgress>,
    /// Pacing, when a goal is measured and launched.
    pub pacing: Option<Pacing>,
    /// The attribution figures.
    pub views: Views,
    /// Coverage.
    pub coverage: Coverage,
    /// Retractions that changed the goal value.
    pub corrections: i64,
    /// The launch annotation's estimate.
    pub impact: Option<Impact>,
    /// Secondary metrics.
    pub secondary: Vec<SecondaryMetric>,
    /// Guardrails.
    pub guardrails: Vec<GuardrailMetric>,
}

/// Evidence for a lead link.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignLeadEvidence)]
#[serde(deny_unknown_fields)]
pub struct LeadEvidence {
    /// What was seen.
    #[serde(default)]
    pub text: Option<String>,
    /// Where.
    #[serde(default)]
    pub url: Option<String>,
    /// A quote.
    #[serde(default)]
    pub quote: Option<String>,
}

/// The person's name; present only with `dc:crm.pii`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignLeadPerson)]
pub struct LeadPerson {
    /// The display name.
    pub name: String,
}

/// The person's company.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignLeadCompany)]
pub struct LeadCompany {
    /// `C-n`.
    pub key: String,
    /// The name.
    pub name: String,
}

/// One reason a person is on the lead list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignLeadBasis)]
pub struct LeadBasis {
    /// The basis.
    pub basis: Basis,
    /// The tracked link, when the basis is a code.
    pub link_id: Option<Uuid>,
    /// The evidence.
    pub evidence: Option<LeadEvidence>,
    /// Who linked, for a manual link.
    pub created_by: Option<UserRef>,
    /// When.
    pub at: Timestamp,
    /// When retracted.
    pub retracted_at: Option<Timestamp>,
    /// Why retracted.
    pub retract_reason: Option<String>,
}

/// A person on the campaign's lead list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignLead)]
pub struct Lead {
    /// `P-n`.
    pub person_key: String,
    /// The name, with `dc:crm.pii` only.
    pub person: Option<LeadPerson>,
    /// The company.
    pub company: Option<LeadCompany>,
    /// Why the person is here.
    pub bases: Vec<LeadBasis>,
    /// The models that credit the campaign.
    pub models: Vec<LeadModel>,
    /// The first touch.
    pub first_touch_at: Option<Timestamp>,
    /// The last touch.
    pub last_touch_at: Option<Timestamp>,
    /// Touches in the window.
    pub touch_count: i64,
    /// Every basis is retracted.
    pub retracted: bool,
}

/// `GET /campaigns/{key}/leads` filters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignLeadsQuery)]
pub struct LeadsQuery {
    /// Only this basis.
    #[serde(default)]
    pub basis: Option<Basis>,
    /// Only this model.
    #[serde(default)]
    pub model: Option<LeadModel>,
    /// Include retracted people.
    #[serde(default)]
    pub include_retracted: bool,
    /// Continuation token.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Page size.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// `POST /campaigns/{key}/leads`: a manual link with evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignNewLead)]
#[serde(deny_unknown_fields)]
pub struct NewLead {
    /// `P-n`.
    pub person_key: String,
    /// `C-n`.
    #[serde(default)]
    pub company_key: Option<String>,
    /// The evidence; at least one field is required.
    pub evidence: LeadEvidence,
    /// Only `manual` is accepted; defaults to it.
    #[serde(default)]
    pub basis: Option<Basis>,
}

/// `POST /campaigns/{key}/leads:retract`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignRetractLead)]
#[serde(deny_unknown_fields)]
pub struct RetractLead {
    /// `P-n`.
    pub person_key: String,
    /// Which link.
    pub basis: Basis,
    /// Why; required.
    pub reason: String,
}

/// A self-reported answer that names the campaign.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignAlias)]
pub struct Alias {
    /// The normalised answer.
    pub answer: String,
    /// Who added it.
    pub created_by: UserRef,
    /// When.
    pub created_at: Timestamp,
}

/// `POST /campaigns/{key}/aliases`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignNewAlias)]
#[serde(deny_unknown_fields)]
pub struct NewAlias {
    /// The answer; normalised on write.
    pub answer: String,
}

/// An answer that no alias or link code matched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignUnmappedAnswer)]
pub struct UnmappedAnswer {
    /// The normalised answer.
    pub answer: String,
    /// How many times it came in.
    pub count: i64,
    /// First seen.
    pub first_seen: Timestamp,
    /// Last seen.
    pub last_seen: Timestamp,
}

/// `POST /campaigns/unmapped-answers:map`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignMapAnswer)]
#[serde(deny_unknown_fields)]
pub struct MapAnswer {
    /// The answer.
    pub answer: String,
    /// The campaign key, `MC-n`.
    pub campaign: String,
}

/// `POST /campaigns/unmapped-answers:dismiss`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignDismissAnswer)]
#[serde(deny_unknown_fields)]
pub struct DismissAnswer {
    /// The answer.
    pub answer: String,
}

/// One funnel stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignFunnelStage)]
pub struct FunnelStage {
    /// The stage.
    pub key: FunnelStageKey,
    /// How many.
    pub count: Option<i64>,
    /// Money per currency (spend, pipeline, won, MRR).
    pub amount: Option<Vec<Money>>,
    /// Cost per result, one currency only.
    pub cost_per: Option<Money>,
    /// `no_spend` or `no_results` (`multiple_currencies` is no longer produced).
    pub cost_reason: Option<String>,
    /// Whether the stage can be shown.
    pub available: bool,
    /// Why not.
    pub unavailable_reason: Option<String>,
}

/// Pipeline value over spend in one currency, dimensionless.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignPipelinePerSpend)]
pub struct PipelinePerSpend {
    /// The ratio.
    pub ratio: Option<f64>,
    /// The currency compared.
    pub currency: Option<String>,
    /// `no_spend` or `currency_mismatch`.
    pub reason: Option<String>,
}

/// Sessions on one tracked link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignFunnelLink)]
pub struct FunnelLink {
    /// The link code.
    pub code: String,
    /// What to show.
    pub label: String,
    /// Sessions.
    pub sessions: i64,
}

/// `GET /campaigns/{key}/funnel`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignFunnel)]
pub struct Funnel {
    /// The stages in order.
    pub stages: Vec<FunnelStage>,
    /// Pipeline per spend.
    pub pipeline_per_spend: PipelinePerSpend,
    /// Sessions per tracked link.
    pub per_link: Vec<FunnelLink>,
    /// How fresh the data is.
    pub data_through: Option<Timestamp>,
}

/// The goal's curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignGoalCurve)]
#[serde(deny_unknown_fields)]
pub struct GoalCurve {
    /// One weight per week of the campaign.
    pub weekly_weights: Vec<f64>,
}

/// The computed part of a verdict.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignVerdictComputed)]
pub struct VerdictComputed {
    /// The measured value.
    pub value: f64,
    /// The target.
    pub target: f64,
    /// The direction.
    pub direction: Direction,
    /// Whether the value meets the target.
    pub met: bool,
    /// How fresh the data was.
    pub data_through: Option<Timestamp>,
    /// The metric version.
    pub metric_version: Option<i32>,
    /// The model.
    pub model: GoalModel,
}

/// `POST /campaigns/{key}/readouts:draft`: an agent's or person's draft readout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(as = CampaignDraftReadout)]
#[serde(deny_unknown_fields)]
pub struct DraftReadout {
    /// The window the draft is for.
    pub window: crate::WindowKey,
    /// The text, an editor document.
    pub text: Value,
}
