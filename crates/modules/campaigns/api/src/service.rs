//! The Campaigns service boundary. Every method takes the caller's context and authorizes itself;
//! the REST layer, MCP tools and jobs all call it. Methods for goals, tracked links, spend,
//! readouts and tasks (CM1 groups B2 and B4) are added to this trait later.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Version, page::Page};

use crate::{
    Alias, Campaign, CampaignAttendeeImport, CampaignCalendar, CampaignChangeCurrency,
    CampaignCurrency, CampaignExperiment, CampaignImportAttendees, CampaignPatch,
    CampaignPortfolio, CampaignRangeQuery, CampaignSetExperiment, CampaignTaskCreated,
    CampaignTemplateEditable, CampaignTemplateInput, CampaignTemplatePatch, CampaignsError,
    CreateCampaign, Goal, LifecycleCommand, ListCampaigns, NewCampaignTask, NewLinkResult,
    NewSpend, NewTrackedLink, Readout, ReadoutWindow, SetGoal, SpendEntry, SpendPatch,
    SpendSummary, TakeReadout, TaskIndexRow, TrackedLink, UtmRequest, UtmResult, WaiveReadout,
    WindowKey,
};
use crate::{
    DismissAnswer, DraftReadout, Funnel, Lead, LeadsQuery, MapAnswer, Measurement, NewAlias,
    NewLead, Pacing, RetractLead, UnmappedAnswer,
};

/// A write that an agent made held for review; answers `202`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProposalRef {
    /// The proposal key, `PC-n`.
    pub key: String,
}

/// What a write did: applied, or held as a proposal for a person to review.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteOutcome<T> {
    /// The change was written.
    Applied(T),
    /// An agent's commitment was submitted for review; nothing changed yet.
    Proposed(ProposalRef),
}

impl<T> WriteOutcome<T> {
    /// The applied value, if the write was applied.
    #[must_use]
    pub fn applied(self) -> Option<T> {
        match self {
            Self::Applied(v) => Some(v),
            Self::Proposed(_) => None,
        }
    }
}

/// The Campaigns service. In addition to the errors noted per method, every call can return
/// `Disabled` (kill switch) or `Unavailable` (dependency). Missing and unreadable campaigns have
/// the same `NotFound` result. Campaigns are addressed by key or id.
#[wrapt_core::contract]
#[async_trait]
pub trait CampaignsService: Send + Sync {
    /// Creates a draft; everyone may.
    ///
    /// # Errors
    /// `Invalid`, `SlugTaken`, `UnknownMetric`, `CommitmentInCreate` (agent), `Forbidden`.
    async fn create(&self, cx: &Ctx, input: CreateCampaign) -> Result<Campaign, CampaignsError>;

    /// The campaigns the caller can read, newest change first, as one page (read-only; the REST
    /// list with grouping stays in the HTTP layer).
    ///
    /// # Errors
    /// `Invalid` for a bad limit, cursor or text, `Disabled`, `Forbidden`, `Unavailable`.
    async fn list(
        &self,
        cx: &Ctx,
        request: ListCampaigns,
    ) -> Result<Page<Campaign>, CampaignsError>;

    /// One campaign by key or id.
    ///
    /// # Errors
    /// `NotFound`.
    async fn campaign(&self, cx: &Ctx, key: &str) -> Result<Campaign, CampaignsError>;

    /// Merge patch; `expected` is the `If-Match` version (required for agents).
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `VersionConflict`, `PreconditionRequired`,
    /// `SlugTaken`, `SlugLocked`, `Closed`.
    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: CampaignPatch,
        expected: Option<Version>,
    ) -> Result<WriteOutcome<Campaign>, CampaignsError>;

    /// Deletes a campaign (trash); administrators only, never agents.
    ///
    /// # Errors
    /// `NotFound`, `NotAdmin`, `AgentUnsupported`, `VersionConflict`.
    async fn delete(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), CampaignsError>;

    /// Performs a lifecycle action. Repeating an action whose result state is already reached is
    /// a no-op that emits nothing. An agent's action is a proposal.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `NotAdmin` (reopen), `InvalidTransition`, `GuardFailed`,
    /// `Closed`, `VersionConflict`, `Invalid`.
    async fn act(
        &self,
        cx: &Ctx,
        key: &str,
        command: LifecycleCommand,
        expected: Option<Version>,
    ) -> Result<WriteOutcome<Campaign>, CampaignsError>;

    /// Sets or changes the primary goal: every call appends a version. A reason is required once
    /// the campaign has left draft and planned. An agent's call is a proposal.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `UnknownMetric`, `GoalReasonRequired`, `Closed`,
    /// `VersionConflict`.
    async fn set_goal(
        &self,
        cx: &Ctx,
        key: &str,
        goal: SetGoal,
        expected: Option<Version>,
    ) -> Result<WriteOutcome<Goal>, CampaignsError>;

    /// The goal history, newest first.
    ///
    /// # Errors
    /// `NotFound`.
    async fn goals(&self, cx: &Ctx, key: &str) -> Result<Vec<Goal>, CampaignsError>;

    /// The tracked links of a campaign, oldest first.
    ///
    /// # Errors
    /// `NotFound`.
    async fn links(&self, cx: &Ctx, key: &str) -> Result<Vec<TrackedLink>, CampaignsError>;

    /// Creates a tracked link. `utm_content` is the generated or given code.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `LinkCodeTaken`, `Closed`.
    async fn add_link(
        &self,
        cx: &Ctx,
        key: &str,
        link: NewTrackedLink,
    ) -> Result<NewLinkResult, CampaignsError>;

    /// Archives a tracked link; archiving twice is a no-op.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Closed`.
    async fn archive_link(
        &self,
        cx: &Ctx,
        key: &str,
        code: &str,
    ) -> Result<TrackedLink, CampaignsError>;

    /// The stateless UTM builder; needs no campaign.
    ///
    /// # Errors
    /// `Invalid`.
    async fn utm(&self, cx: &Ctx, request: UtmRequest) -> Result<UtmResult, CampaignsError>;

    /// The company currency; an administrator also gets the rows still in another currency.
    ///
    /// `preview` is a currency to list the other rows against instead of the current one; the
    /// answer's `currency` is still the setting.
    ///
    /// # Errors
    /// `Invalid` for a malformed preview, `Unavailable`.
    async fn currency(
        &self,
        cx: &Ctx,
        preview: Option<String>,
    ) -> Result<CampaignCurrency, CampaignsError>;

    /// Changes the company currency; administrators only, refused while any budget or spend row
    /// (closed campaigns included) is in another currency than the new one.
    ///
    /// # Errors
    /// `NotAdmin`, `Invalid`, `CurrencyRowsDiffer`.
    async fn change_currency(
        &self,
        cx: &Ctx,
        input: CampaignChangeCurrency,
    ) -> Result<CampaignCurrency, CampaignsError>;

    /// The calendar of the campaigns the caller can read: bars, markers and partner pins in a
    /// date range. `from` and `to` are required.
    ///
    /// # Errors
    /// `Invalid` for a missing, reversed or longer than 800 days range, or more than 500 items.
    async fn calendar(
        &self,
        cx: &Ctx,
        query: CampaignRangeQuery,
    ) -> Result<CampaignCalendar, CampaignsError>;

    /// The portfolio summary of the campaigns the caller can read that overlap the range
    /// (every campaign when there is none).
    ///
    /// # Errors
    /// `Invalid` for a reversed or longer than 800 days range, or more than 200 campaigns.
    async fn portfolio(
        &self,
        cx: &Ctx,
        query: CampaignRangeQuery,
    ) -> Result<CampaignPortfolio, CampaignsError>;

    /// Links the people of an attendee CSV who are in the CRM (basis `event_import`); returns the
    /// rows that matched, the ones already linked or retracted, and the unmatched ones for the
    /// caller to review. Nothing about an unmatched attendee is stored.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden` (also without `dc:crm.pii`), `Invalid`, `AgentBatchTooLarge`,
    /// `Closed`.
    async fn import_attendees(
        &self,
        cx: &Ctx,
        key: &str,
        input: CampaignImportAttendees,
    ) -> Result<CampaignAttendeeImport, CampaignsError>;

    /// The campaign's holdout or linked A/B test with the test's lift.
    ///
    /// # Errors
    /// `NotFound`, `Unavailable`.
    async fn experiment(&self, cx: &Ctx, key: &str) -> Result<CampaignExperiment, CampaignsError>;

    /// Links an A/B test, sets a holdout, or clears both; edit rights as for a patch.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `UnknownExperiment`, `VersionConflict`, `Closed`.
    async fn set_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        input: CampaignSetExperiment,
        expected: Option<Version>,
    ) -> Result<(CampaignExperiment, Version), CampaignsError>;

    /// The spend entries with the total and burn against the plan.
    ///
    /// # Errors
    /// `NotFound`.
    async fn spend(&self, cx: &Ctx, key: &str) -> Result<SpendSummary, CampaignsError>;

    /// Adds a spend entry. Agents may not (`AgentUnsupported`).
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `AgentUnsupported`, `Closed`.
    async fn add_spend(
        &self,
        cx: &Ctx,
        key: &str,
        entry: NewSpend,
    ) -> Result<SpendEntry, CampaignsError>;

    /// Edits a spend entry and appends the change to its history.
    ///
    /// # Errors
    /// As [`CampaignsService::add_spend`], plus `NotFound` for the entry and `VersionConflict`.
    async fn edit_spend(
        &self,
        cx: &Ctx,
        key: &str,
        id: uuid::Uuid,
        patch: SpendPatch,
        expected: Option<Version>,
    ) -> Result<SpendEntry, CampaignsError>;

    /// Deletes a spend entry; humans only, recorded in the activity feed.
    ///
    /// # Errors
    /// As [`CampaignsService::add_spend`].
    async fn delete_spend(&self, cx: &Ctx, key: &str, id: uuid::Uuid)
    -> Result<(), CampaignsError>;

    /// The readout windows with their state.
    ///
    /// # Errors
    /// `NotFound`.
    async fn readouts(&self, cx: &Ctx, key: &str) -> Result<Vec<ReadoutWindow>, CampaignsError>;

    /// Takes a window that is ready.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `WindowNotReady`, `Closed`.
    async fn take_readout(
        &self,
        cx: &Ctx,
        key: &str,
        window: WindowKey,
        input: TakeReadout,
    ) -> Result<Readout, CampaignsError>;

    /// Waives a window with a reason.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `WindowNotReady`, `Closed`.
    async fn waive_readout(
        &self,
        cx: &Ctx,
        key: &str,
        window: WindowKey,
        input: WaiveReadout,
    ) -> Result<Readout, CampaignsError>;

    /// The templates, built-in ones first within a type; any signed-in user may read them.
    ///
    /// # Errors
    /// `Disabled`, `Unavailable`.
    async fn templates(&self, cx: &Ctx) -> Result<Vec<CampaignTemplateEditable>, CampaignsError>;

    /// Creates a custom template; administrators only.
    ///
    /// # Errors
    /// `NotAdmin`, `Invalid`, `UnknownMetric`, `Disabled`, `Unavailable`.
    async fn create_template(
        &self,
        cx: &Ctx,
        input: CampaignTemplateInput,
    ) -> Result<CampaignTemplateEditable, CampaignsError>;

    /// Edits a template; administrators only. The type cannot change; existing campaigns are
    /// never touched.
    ///
    /// # Errors
    /// `NotAdmin`, `NotFound`, `Invalid`, `UnknownMetric`, `VersionConflict`.
    async fn update_template(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: CampaignTemplatePatch,
        expected: Option<Version>,
    ) -> Result<CampaignTemplateEditable, CampaignsError>;

    /// Deletes a custom template no campaign uses; administrators only.
    ///
    /// # Errors
    /// `NotAdmin`, `NotFound`, `TemplateBuiltIn`, `TemplateInUse`, `VersionConflict`.
    async fn delete_template(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<Version>,
    ) -> Result<(), CampaignsError>;

    /// The campaign's tasks that the caller can read.
    ///
    /// # Errors
    /// `NotFound`.
    async fn tasks(&self, cx: &Ctx, key: &str) -> Result<Vec<TaskIndexRow>, CampaignsError>;

    /// Creates a task for the campaign through Tasks, with the campaign as its source.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `Closed`, `Unavailable`.
    async fn add_task(
        &self,
        cx: &Ctx,
        key: &str,
        task: NewCampaignTask,
    ) -> Result<CampaignTaskCreated, CampaignsError>;

    /// Goal progress, pacing, views, coverage, impact, secondary metrics and guardrails.
    ///
    /// # Errors
    /// `NotFound`.
    async fn measurement(&self, cx: &Ctx, key: &str) -> Result<Measurement, CampaignsError>;

    /// Pacing of the goal; `None` without a measurable launched goal.
    ///
    /// # Errors
    /// `NotFound`.
    async fn pacing(&self, cx: &Ctx, key: &str) -> Result<Option<Pacing>, CampaignsError>;

    /// The funnel with cost per stage.
    ///
    /// # Errors
    /// `NotFound`.
    async fn funnel(&self, cx: &Ctx, key: &str) -> Result<Funnel, CampaignsError>;

    /// The lead list. Names need `dc:crm.pii`.
    ///
    /// # Errors
    /// `NotFound`, `Invalid`.
    async fn leads(
        &self,
        cx: &Ctx,
        key: &str,
        query: LeadsQuery,
    ) -> Result<Page<Lead>, CampaignsError>;

    /// Links a person by evidence. Agents may, directly and logged.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `EvidenceRequired`, `LeadExists`, `PersonErased`, `UnknownPerson`,
    /// `Closed`.
    async fn add_lead(&self, cx: &Ctx, key: &str, input: NewLead) -> Result<Lead, CampaignsError>;

    /// Retracts a link with a reason; idempotent.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid` (no reason), `Closed`.
    async fn retract_lead(
        &self,
        cx: &Ctx,
        key: &str,
        input: RetractLead,
    ) -> Result<Lead, CampaignsError>;

    /// The self-report aliases of a campaign.
    ///
    /// # Errors
    /// `NotFound`.
    async fn aliases(&self, cx: &Ctx, key: &str) -> Result<Vec<Alias>, CampaignsError>;

    /// Adds an alias (normalised on write).
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `AliasConflict`, `Closed`.
    async fn add_alias(
        &self,
        cx: &Ctx,
        key: &str,
        input: NewAlias,
    ) -> Result<Alias, CampaignsError>;

    /// Removes an alias; absent is a no-op.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Closed`.
    async fn remove_alias(&self, cx: &Ctx, key: &str, answer: &str) -> Result<(), CampaignsError>;

    /// The queue of answers that matched nothing. Needs `campaigns:write`.
    ///
    /// # Errors
    /// `Forbidden`.
    async fn unmapped_answers(&self, cx: &Ctx) -> Result<Vec<UnmappedAnswer>, CampaignsError>;

    /// Maps a queued answer to a campaign as an alias and removes it from the queue.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `AliasConflict`, `Closed`.
    async fn map_unmapped(&self, cx: &Ctx, input: MapAnswer) -> Result<Alias, CampaignsError>;

    /// Dismisses a queued answer.
    ///
    /// # Errors
    /// `Forbidden`.
    async fn dismiss_unmapped(&self, cx: &Ctx, input: DismissAnswer) -> Result<(), CampaignsError>;

    /// Stores a draft readout (`agent_draft`); it never takes the window.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `Closed`.
    async fn draft_readout(
        &self,
        cx: &Ctx,
        key: &str,
        input: DraftReadout,
    ) -> Result<Readout, CampaignsError>;
}
