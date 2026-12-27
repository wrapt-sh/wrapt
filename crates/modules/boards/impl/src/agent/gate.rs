//! The proposal gate as the agent path sees it (copied from Notes' `edit.rs`): a small seam
//! filled late by the composition root with the shell's `ProposalService`, and the translation
//! of the shell's answers into Boards' own.
//!
//! The C8 kinds are `boards.edit` (the operations with their `expect` hashes, the `base_version`
//! the agent read and the reason) and `boards.create` (a new board, with its first items); the
//! apply handlers are in [`crate::apply`].

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde_json::Value;
use wrapt_boards_api::{AddedItem, AgentEditOutcome, AgentEditStatus, BoardsError, ExpectConflict};
use wrapt_core::{Ctx, FieldError};
use wrapt_shell_api::{GateOutcome, ProposalDraft, ProposalService, ShellError};

/// The proposal kind of a held-back edit.
pub const EDIT_KIND: &str = "boards.edit";
/// The proposal kind of a held-back board creation.
pub const CREATE_KIND: &str = "boards.create";

/// The largest gated payload: the shell's cap on a proposal.
pub(crate) const MAX_GATED_BYTES: usize = 64 * 1024;

/// The proposal gate as the agent path sees it.
#[async_trait]
pub trait EditGate: Send + Sync {
    /// Submits `draft` through the shell's gate on behalf of `cx`.
    async fn gate(&self, cx: &Ctx, draft: ProposalDraft) -> Result<GateOutcome, ShellError>;
}

/// The shell's [`ProposalService`] as an [`EditGate`].
#[derive(Clone)]
pub struct ProposalGate(pub Arc<dyn ProposalService>);

#[async_trait]
impl EditGate for ProposalGate {
    async fn gate(&self, cx: &Ctx, draft: ProposalDraft) -> Result<GateOutcome, ShellError> {
        self.0.gate(cx, draft).await
    }
}

/// The gate, bound after the platform handles exist (the shell is built after Boards' deps).
#[derive(Clone, Default)]
pub struct LateGate(Arc<OnceLock<Arc<dyn EditGate>>>);

impl LateGate {
    /// An unbound gate.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the gate; the first binding wins.
    pub fn set(&self, gate: Arc<dyn EditGate>) {
        let _ = self.0.set(gate);
    }

    pub(crate) fn get(&self) -> Option<&Arc<dyn EditGate>> {
        self.0.get()
    }
}

impl std::fmt::Debug for LateGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateGate")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

fn invalid(pointer: &str, code: &str, message: &str) -> BoardsError {
    BoardsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

/// A gate failure as the service's.
pub(crate) fn gate_failure(error: ShellError) -> BoardsError {
    match error {
        ShellError::Forbidden => BoardsError::Forbidden,
        ShellError::PolicyRefused(message) => BoardsError::Denied(message),
        ShellError::NotFound => BoardsError::NotFound,
        ShellError::IdempotencyKeyReused => BoardsError::IdempotencyKeyReused,
        ShellError::TooLarge => invalid(
            "/",
            "too_large",
            "The change is too large to be held for review (64 KB).",
        ),
        ShellError::Stale { current } => {
            match serde_json::from_value::<Vec<ExpectConflict>>(current["conflicts"].clone()) {
                Ok(conflicts) if !conflicts.is_empty() => BoardsError::EditConflict(conflicts),
                _ => BoardsError::Conflict(
                    "The board changed since it was read; nothing was proposed.".to_owned(),
                ),
            }
        }
        ShellError::Invalid(message) if message.contains("unregistered proposal kind") => {
            tracing::error!("a boards review handler is not registered");
            BoardsError::Unavailable
        }
        ShellError::Invalid(message) => invalid("/", "invalid", &message),
        ShellError::Conflict(message) => BoardsError::Conflict(message),
        other => {
            tracing::warn!(error = %other, "the proposal gate failed");
            BoardsError::Unavailable
        }
    }
}

/// The gate's answer to an edit.
pub(crate) fn edit_outcome(outcome: GateOutcome) -> Result<AgentEditOutcome, BoardsError> {
    let empty = |status, proposal: String| AgentEditOutcome {
        status,
        added: Vec::new(),
        changed: Vec::new(),
        revert_token: None,
        proposal: Some(proposal),
        doc_seq: None,
        skipped: Vec::new(),
    };
    Ok(match outcome {
        GateOutcome::Applied { key, applied } => {
            // The handler's record: the result the actor produced, as the direct path returns it.
            let mut result = applied.inverse["result"]
                .as_object()
                .and_then(|_| {
                    serde_json::from_value::<AgentEditOutcome>(applied.inverse["result"].clone())
                        .ok()
                })
                .unwrap_or_else(|| empty(AgentEditStatus::Applied, key.to_string()));
            result.status = AgentEditStatus::Applied;
            result.proposal = Some(key.to_string());
            result.doc_seq = result
                .doc_seq
                .or_else(|| applied.version.map(wrapt_core::Version::get));
            result.revert_token = result
                .revert_token
                .or_else(|| applied.inverse["agent_edit_id"].as_str().map(str::to_owned));
            result
        }
        GateOutcome::Proposed(key) | GateOutcome::Pending(key) => {
            empty(AgentEditStatus::Proposed, key.to_string())
        }
        GateOutcome::Recorded(key) => empty(AgentEditStatus::Recorded, key.to_string()),
        GateOutcome::Denied => {
            return Err(BoardsError::Denied(
                "The agent's write policy for boards is deny.".to_owned(),
            ));
        }
    })
}

/// What a gated creation answers: the proposal, or the board a policy applied at once.
pub(crate) struct Gated {
    pub(crate) status: AgentEditStatus,
    pub(crate) proposal: String,
    pub(crate) created_ref: Option<String>,
    pub(crate) added: Vec<AddedItem>,
}

/// The gate's answer to a creation.
pub(crate) fn create_outcome(outcome: GateOutcome) -> Result<Gated, BoardsError> {
    Ok(match outcome {
        GateOutcome::Applied { key, applied } => Gated {
            status: AgentEditStatus::Applied,
            proposal: key.to_string(),
            created_ref: applied.created_ref.map(|r| r.to_string()),
            added: serde_json::from_value(applied.inverse["added"].clone()).unwrap_or_default(),
        },
        GateOutcome::Proposed(key) | GateOutcome::Pending(key) => Gated {
            status: AgentEditStatus::Proposed,
            proposal: key.to_string(),
            created_ref: None,
            added: Vec::new(),
        },
        GateOutcome::Recorded(key) => Gated {
            status: AgentEditStatus::Recorded,
            proposal: key.to_string(),
            created_ref: None,
            added: Vec::new(),
        },
        GateOutcome::Denied => {
            return Err(BoardsError::Denied(
                "The agent's write policy for boards is deny.".to_owned(),
            ));
        }
    })
}

/// The size of `payload` as the gate counts it.
pub(crate) fn check_size(payload: &Value) -> Result<(), BoardsError> {
    let size = serde_json::to_vec(payload)
        .map_err(|e| {
            tracing::warn!(%e, "a proposal payload cannot be serialized");
            BoardsError::Unavailable
        })?
        .len();
    if size > MAX_GATED_BYTES {
        return Err(invalid(
            "/",
            "too_large",
            "The change is too large to be held for review (64 KB).",
        ));
    }
    Ok(())
}
