//! The write policy of an agent call, in the order of ADR-0103 and Notes (ADR-0034):
//!
//! 1. the token's `agent_write_policy(boards:write)`: `deny` is refused (403) before anything is
//!    looked at;
//! 2. the board's `agent_policy`: `read_only` refuses (`agent_read_only`), `review` proposes;
//! 3. the token's other modes: `record_only` records, `review` and `direct_above` go to the gate
//!    (the gate itself decides whether `direct_above` applies at once).
//!
//! `direct` applies only when both the token and the board allow it. A person (not an agent)
//! always applies.

use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_boards_api::{AgentPolicy, BoardsError};
use wrapt_core::Ctx;
use wrapt_core::principal::PolicyMode;

use crate::service::is_agent;

/// What the policy says to do with a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    /// Apply now, through the board's actor.
    Direct,
    /// Submit through the gate; `review_required` when the board (not the token) asks for review.
    Gate {
        /// Never apply directly.
        review_required: bool,
    },
}

fn scope() -> Result<wrapt_core::principal::Scope, BoardsError> {
    "boards:write".parse().map_err(|e| {
        tracing::error!(error = ?e, "the boards:write scope does not parse");
        BoardsError::Unavailable
    })
}

/// The token's decision for `boards:write`; [`WriteDecision::Apply`] for a person.
pub(crate) fn token_decision(cx: &Ctx) -> Result<WriteDecision, BoardsError> {
    if !is_agent(cx) {
        return Ok(WriteDecision::Apply);
    }
    Ok(agent_write_policy(cx.principal(), scope()?))
}

/// Step 1, before anything else: a `deny` token never reaches a board.
pub(crate) fn check_token(cx: &Ctx) -> Result<WriteDecision, BoardsError> {
    let decision = token_decision(cx)?;
    if decision == WriteDecision::Deny {
        return Err(BoardsError::Denied(
            "The agent's write policy for boards is deny.".to_owned(),
        ));
    }
    Ok(decision)
}

/// The refusal of an agent write on a read-only board.
pub(crate) fn read_only() -> BoardsError {
    BoardsError::Denied("agent_read_only: this board is read-only for agents.".to_owned())
}

/// Steps 2 and 3 for an edit of an existing board.
pub(crate) fn route(
    cx: &Ctx,
    token: WriteDecision,
    board: AgentPolicy,
) -> Result<Route, BoardsError> {
    if !is_agent(cx) {
        return Ok(Route::Direct);
    }
    match board {
        AgentPolicy::ReadOnly => return Err(read_only()),
        AgentPolicy::Review => {
            return Ok(Route::Gate {
                review_required: true,
            });
        }
        AgentPolicy::Direct => {}
    }
    Ok(match token {
        WriteDecision::Apply => Route::Direct,
        WriteDecision::Deny => {
            return Err(BoardsError::Denied(
                "The agent's write policy for boards is deny.".to_owned(),
            ));
        }
        WriteDecision::Gate(_) => Route::Gate {
            review_required: false,
        },
    })
}

/// A creation has no board policy yet: the token alone decides.
pub(crate) fn create_route(token: WriteDecision) -> Route {
    match token {
        WriteDecision::Apply => Route::Direct,
        _ => Route::Gate {
            review_required: false,
        },
    }
}

/// What a revert does: the token's `record_only` only records; the other modes revert directly
/// (a revert is the agent undoing its own write, not a new change to review). A read-only board
/// refuses an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RevertRoute {
    /// Undo it now.
    Direct,
    /// Record the intent; change nothing.
    Record,
}

pub(crate) fn revert_route(
    cx: &Ctx,
    token: WriteDecision,
    board: AgentPolicy,
) -> Result<RevertRoute, BoardsError> {
    if !is_agent(cx) {
        return Ok(RevertRoute::Direct);
    }
    if board == AgentPolicy::ReadOnly {
        return Err(read_only());
    }
    Ok(match token {
        WriteDecision::Gate(PolicyMode::RecordOnly) => RevertRoute::Record,
        WriteDecision::Deny => {
            return Err(BoardsError::Denied(
                "The agent's write policy for boards is deny.".to_owned(),
            ));
        }
        _ => RevertRoute::Direct,
    })
}
