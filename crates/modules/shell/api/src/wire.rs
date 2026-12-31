//! Calls to a proposal handler and to a condition check that run in another program: what travels
//! to a plugin that is a program of its own.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::names::Operation;
use crate::proposals::{Attempt, ProposalId, ProposalView, SentApplyCall, SentRevertCall};

/// The input of the paths `review/<step>`. The answer is a [`ReviewAnswer`].
#[derive(Debug, Serialize, Deserialize)]
pub struct ReviewCall {
    /// The kind of proposal, which says whose handler it is.
    pub kind: String,
    /// What to do.
    pub step: ReviewStep,
}

/// One method of [`ApplyHandler`](crate::ApplyHandler) with its input.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[expect(
    clippy::large_enum_variant,
    reason = "made for one call and read once; a box would only be in the way"
)]
pub enum ReviewStep {
    /// See `ApplyHandler::validate_approval`.
    ValidateApproval(ProposalView),
    /// See `ApplyHandler::destination_project`.
    DestinationProject(ProposalView),
    /// See `ApplyHandler::validate`.
    Validate {
        /// The proposal.
        proposal: ProposalView,
        /// Reviewer edits, if any.
        edits: Option<Value>,
    },
    /// See `ApplyHandler::apply`.
    Apply(SentApplyCall),
    /// See `ApplyHandler::revert`.
    Revert(SentRevertCall),
    /// See `ApplyHandler::settle`. The caller is Wrapt itself.
    Settle {
        /// The proposal.
        proposal: ProposalId,
        /// Which of its two effects.
        operation: Operation,
        /// The last attempt that may still have had one.
        through: Attempt,
    },
    /// See `ApplyHandler::render_diff`.
    RenderDiff(ProposalView),
}

impl ReviewStep {
    /// The path of the step below the contract's base path.
    #[must_use]
    pub const fn path(&self) -> &'static str {
        match self {
            Self::ValidateApproval(_) => "review/validate-approval",
            Self::DestinationProject(_) => "review/destination-project",
            Self::Validate { .. } => "review/validate",
            Self::Apply(_) => "review/apply",
            Self::Revert(_) => "review/revert",
            Self::Settle { .. } => "review/settle",
            Self::RenderDiff(_) => "review/render-diff",
        }
    }

    /// Whether the step may change something in the plugin.
    #[must_use]
    pub const fn writes(&self) -> bool {
        matches!(self, Self::Apply(_) | Self::Revert(_) | Self::Settle { .. })
    }
}

/// The result of the same method of [`ApplyHandler`](crate::ApplyHandler).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAnswer<T, E> {
    /// What it returned.
    Ok(T),
    /// Its error.
    Error(E),
}

impl<T, E> From<Result<T, E>> for ReviewAnswer<T, E> {
    fn from(result: Result<T, E>) -> Self {
        match result {
            Ok(value) => Self::Ok(value),
            Err(error) => Self::Error(error),
        }
    }
}

impl<T, E> From<ReviewAnswer<T, E>> for Result<T, E> {
    fn from(answer: ReviewAnswer<T, E>) -> Self {
        match answer {
            ReviewAnswer::Ok(value) => Ok(value),
            ReviewAnswer::Error(error) => Err(error),
        }
    }
}

/// The answer of `inbox/check`, whose input is a [`ConditionItem`](crate::ConditionItem).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionAnswer {
    /// Whether the condition still holds; `None`: nobody can say now.
    pub holds: Option<bool>,
}
