//! Stable service errors and their ADR-0004 codes. Each campaign-specific failure also has a
//! stable module code (`campaigns.<reason>`), which the HTTP layer adds to the problem.

use serde::{Deserialize, Serialize};
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Version};

use crate::{CampaignStatus, GuardKind, LifecycleAction};

/// Failures of the Campaigns service. Messages name rules and keys, never content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CampaignsError {
    /// Missing or unreadable campaign.
    #[error("not found")]
    NotFound,
    /// The caller can read the campaign but may not perform the operation.
    #[error("not allowed")]
    Forbidden,
    /// Field validation errors with JSON pointers.
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// The expected version is stale.
    #[error("version conflict (current version is {current})")]
    VersionConflict {
        /// The current version, disclosed only for a readable campaign.
        current: Version,
    },
    /// An agent omitted its expected version.
    #[error("an If-Match version is required")]
    PreconditionRequired,
    /// The action is not legal in the campaign's state (`campaigns.invalid_transition`).
    #[error("{action} is not possible while the campaign is {from}")]
    InvalidTransition {
        /// The state the campaign is in.
        from: CampaignStatus,
        /// The refused action.
        action: LifecycleAction,
    },
    /// A guard of the action failed (`campaigns.guard_failed`, body `guard`).
    #[error("the {guard} guard of the action failed")]
    GuardFailed {
        /// Which guard.
        guard: GuardKind,
    },
    /// The slug belongs to another campaign (`campaigns.slug_taken`).
    #[error("the slug is taken")]
    SlugTaken,
    /// The slug can no longer change (`campaigns.slug_locked`).
    #[error("the slug is locked")]
    SlugLocked,
    /// A goal change after launch needs a reason (`campaigns.goal_reason_required`).
    #[error("a reason is required to change the goal")]
    GoalReasonRequired,
    /// The goal metric is not in the catalog (`campaigns.unknown_metric`).
    #[error("the metric is not in the catalog")]
    UnknownMetric,
    /// A person key does not exist (`campaigns.unknown_person`).
    #[error("the person does not exist")]
    UnknownPerson,
    /// The tracked link code is taken (`campaigns.link_code_taken`).
    #[error("the link code is taken")]
    LinkCodeTaken,
    /// Only an administrator may do this (`campaigns.not_admin`).
    #[error("only an administrator may do this")]
    NotAdmin,
    /// The campaign is closed; only the verdict can be corrected (`campaigns.closed`).
    #[error("the campaign is closed")]
    Closed,
    /// The readout window is not due or already taken (`campaigns.window_not_ready`).
    #[error("the readout window is not ready")]
    WindowNotReady,
    /// An agent's create carried a goal, budget or seed tasks (`campaigns.commitment_in_create`).
    #[error("an agent creates the draft first and proposes commitments after")]
    CommitmentInCreate,
    /// The person is already a partner of this campaign (`campaigns.partner_exists`).
    #[error("the person is already a partner of this campaign")]
    PartnerExists,
    /// A partner cannot be in `access_granted` without a recorded access
    /// (`campaigns.partner_stage_needs_access`).
    #[error("recording access is what moves a partner to access granted")]
    PartnerStageNeedsAccess,
    /// The partner already has a tracked link (`campaigns.partner_link_exists`).
    #[error("the partner already has a tracked link")]
    PartnerLinkExists,
    /// No space for product feedback exists (`campaigns.feedback_space_missing`).
    #[error("no product feedback space exists")]
    FeedbackSpaceMissing,
    /// The partner already has an access proposal waiting for review
    /// (`campaigns.access_proposal_pending`).
    #[error("the partner already has an access proposal waiting for review")]
    AccessProposalPending,
    /// Agents may not do this at all (`campaigns.agent_unsupported`).
    #[error("agents cannot do this")]
    AgentUnsupported,
    /// An agent source wrote more than 30 times in a minute (`campaigns.rate_limited`).
    #[error("at most 30 agent writes per minute per source; retry in {retry_after_secs} seconds")]
    RateLimited {
        /// Seconds until the oldest counted write leaves the window.
        retry_after_secs: u64,
    },
    /// An idempotency key was reused with another request (`campaigns.idempotency_conflict`).
    #[error("the idempotency key was used for a different request")]
    IdempotencyKeyReused,
    /// The goal metric cannot be attributed to a campaign under this model
    /// (`campaigns.unmeasured_metric`).
    #[error("the metric cannot be measured for a campaign")]
    UnmeasuredMetric,
    /// The lookback is outside 1 to 180 days (`campaigns.lookback_out_of_range`).
    #[error("the lookback must be 1 to 180 days")]
    LookbackOutOfRange,
    /// A verdict that differs from the computed one needs a reason
    /// (`campaigns.override_reason_required`).
    #[error("a reason is required to override the computed verdict")]
    OverrideReasonRequired,
    /// An active manual link exists (`campaigns.lead_exists`).
    #[error("the person is already linked")]
    LeadExists,
    /// A manual link needs evidence (`campaigns.evidence_required`).
    #[error("evidence is required")]
    EvidenceRequired,
    /// The person was erased (`campaigns.person_erased`).
    #[error("the person was erased")]
    PersonErased,
    /// The answer already maps to another campaign (`campaigns.alias_conflict`).
    #[error("the answer already names another campaign")]
    AliasConflict,
    /// A money amount is not in the company currency (`campaigns.currency_mismatch`, field
    /// pointer such as `/budget_planned/currency`).
    #[error("amounts must be in the company currency")]
    CurrencyMismatch {
        /// The JSON pointer of the offending currency.
        pointer: String,
    },
    /// The company currency cannot change while a budget or spend row is in another currency
    /// (`campaigns.currency_rows_differ`).
    #[error("budget or spend rows in another currency exist")]
    CurrencyRowsDiffer,
    /// An agent sent more attendee rows than its ceiling of 20 (`campaigns.agent_batch_too_large`).
    #[error("an agent may import at most 20 rows")]
    AgentBatchTooLarge,
    /// The A/B test does not exist or the caller cannot read it (`campaigns.unknown_experiment`).
    #[error("the experiment does not exist")]
    UnknownExperiment,
    /// A built-in template cannot be deleted (`campaigns.template_built_in`).
    #[error("a built-in template cannot be deleted")]
    TemplateBuiltIn,
    /// A campaign still uses the template (`campaigns.template_in_use`).
    #[error("a campaign uses the template")]
    TemplateInUse,
    /// The entry was imported from an ad platform; it changes only through the import
    /// (`campaigns.spend_imported`, `409`).
    #[error("the spend entry was imported from an ad platform and changes only through the import")]
    SpendImported,
    /// The account already has an unfinished request of this kind (`campaigns.import_run_open`).
    #[error("the ad account already has an open import request of this kind")]
    ImportRunOpen,
    /// The ad account is not switched on (`campaigns.import_account_inactive`).
    #[error("the ad account is not active")]
    ImportAccountInactive,
    /// A state conflict not covered by a more specific variant.
    #[error("the operation conflicts with current state")]
    Conflict,
    /// A project rule refused the request: `project.required`, `project.module_disabled` or
    /// `project.archived` (ADR-0112 "Creating and listing"); carries the platform code.
    #[error("the project does not allow this: {0:?}")]
    Project(ErrorCode),
    /// The module kill switch is off.
    #[error("The Campaigns module is turned off.")]
    Disabled,
    /// The write needs a CRM person or company and the CRM plugin is not enabled (`503`,
    /// `reason: crm_unavailable`); nothing was changed.
    #[error("the CRM is not enabled")]
    CrmUnavailable,
    /// A store or platform dependency failed.
    #[error("the Campaigns store is unavailable")]
    Unavailable,
    /// A test link was requested while the A/B Tests plugin is not enabled (ADR-0115, PL7): 503
    /// with the reason `ab_unavailable`; nothing changed.
    #[error("the A/B Tests module is not enabled")]
    AbUnavailable,
}

impl CampaignsError {
    /// The stable module code of a campaign-specific failure, `None` for the platform's own.
    #[must_use]
    pub const fn module_code(&self) -> Option<&'static str> {
        match self {
            Self::InvalidTransition { .. } => Some("campaigns.invalid_transition"),
            Self::GuardFailed { .. } => Some("campaigns.guard_failed"),
            Self::SlugTaken => Some("campaigns.slug_taken"),
            Self::SlugLocked => Some("campaigns.slug_locked"),
            Self::GoalReasonRequired => Some("campaigns.goal_reason_required"),
            Self::UnknownMetric => Some("campaigns.unknown_metric"),
            Self::UnknownPerson => Some("campaigns.unknown_person"),
            Self::LinkCodeTaken => Some("campaigns.link_code_taken"),
            Self::NotAdmin => Some("campaigns.not_admin"),
            Self::Closed => Some("campaigns.closed"),
            Self::WindowNotReady => Some("campaigns.window_not_ready"),
            Self::CommitmentInCreate => Some("campaigns.commitment_in_create"),
            Self::AgentUnsupported => Some("campaigns.agent_unsupported"),
            Self::RateLimited { .. } => Some("campaigns.rate_limited"),
            Self::IdempotencyKeyReused => Some("campaigns.idempotency_conflict"),
            Self::UnmeasuredMetric => Some("campaigns.unmeasured_metric"),
            Self::LookbackOutOfRange => Some("campaigns.lookback_out_of_range"),
            Self::OverrideReasonRequired => Some("campaigns.override_reason_required"),
            Self::LeadExists => Some("campaigns.lead_exists"),
            Self::EvidenceRequired => Some("campaigns.evidence_required"),
            Self::PersonErased => Some("campaigns.person_erased"),
            Self::AliasConflict => Some("campaigns.alias_conflict"),
            Self::PartnerExists => Some("campaigns.partner_exists"),
            Self::PartnerStageNeedsAccess => Some("campaigns.partner_stage_needs_access"),
            Self::PartnerLinkExists => Some("campaigns.partner_link_exists"),
            Self::FeedbackSpaceMissing => Some("campaigns.feedback_space_missing"),
            Self::AccessProposalPending => Some("campaigns.access_proposal_pending"),
            Self::CurrencyMismatch { .. } => Some("campaigns.currency_mismatch"),
            Self::CurrencyRowsDiffer => Some("campaigns.currency_rows_differ"),
            Self::AgentBatchTooLarge => Some("campaigns.agent_batch_too_large"),
            Self::UnknownExperiment => Some("campaigns.unknown_experiment"),
            Self::TemplateBuiltIn => Some("campaigns.template_built_in"),
            Self::TemplateInUse => Some("campaigns.template_in_use"),
            Self::SpendImported => Some("campaigns.spend_imported"),
            Self::ImportRunOpen => Some("campaigns.import_run_open"),
            Self::ImportAccountInactive => Some("campaigns.import_account_inactive"),
            _ => None,
        }
    }
}

impl HasErrorCode for CampaignsError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden | Self::NotAdmin | Self::AgentUnsupported => ErrorCode::Forbidden,
            Self::Invalid(_)
            | Self::GoalReasonRequired
            | Self::UnknownMetric
            | Self::UnknownPerson
            | Self::CommitmentInCreate
            | Self::UnmeasuredMetric
            | Self::LookbackOutOfRange
            | Self::OverrideReasonRequired
            | Self::EvidenceRequired
            | Self::PartnerStageNeedsAccess
            | Self::CurrencyMismatch { .. }
            | Self::AgentBatchTooLarge
            | Self::UnknownExperiment
            | Self::FeedbackSpaceMissing => ErrorCode::ValidationFailed,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            Self::RateLimited { .. } => ErrorCode::RateLimited,
            Self::IdempotencyKeyReused => ErrorCode::IdempotencyKeyReused,
            Self::PreconditionRequired => ErrorCode::PreconditionRequired,
            Self::InvalidTransition { .. }
            | Self::GuardFailed { .. }
            | Self::SlugTaken
            | Self::SlugLocked
            | Self::PartnerExists
            | Self::PartnerLinkExists
            | Self::AccessProposalPending
            | Self::LinkCodeTaken
            | Self::Closed
            | Self::WindowNotReady
            | Self::LeadExists
            | Self::PersonErased
            | Self::AliasConflict
            | Self::CurrencyRowsDiffer
            | Self::TemplateBuiltIn
            | Self::TemplateInUse
            | Self::SpendImported
            | Self::ImportRunOpen
            | Self::ImportAccountInactive
            | Self::Conflict => ErrorCode::Conflict,
            Self::Project(code) => *code,
            Self::Disabled | Self::Unavailable | Self::CrmUnavailable | Self::AbUnavailable => {
                ErrorCode::ServiceUnavailable
            }
        }
    }
}
