//! Compact Boards output, the 24,000-character budget and the mapping of Boards' errors to tool
//! errors (ADR-0103).

use serde_json::Value;
use wrapt_boards_api::BoardsError;
use wrapt_core::ErrorCode;
use wrapt_mcp_api::ToolError;

pub(super) const BUDGET: usize = 24_000;
/// The most characters of the conflict list a refused batch carries in its hint.
const CONFLICT_HINT_CHARS: usize = 8_000;

pub(super) fn unavailable() -> ToolError {
    ToolError::new(ErrorCode::ServiceUnavailable, "Boards is not available yet")
}

pub(super) fn internal() -> ToolError {
    ToolError::new(ErrorCode::Internal, "internal error")
}

pub(super) fn invalid(message: &str) -> ToolError {
    ToolError::new(ErrorCode::ValidationFailed, message)
}

pub(super) fn too_large() -> ToolError {
    ToolError::new(
        ErrorCode::PayloadTooLarge,
        "the result exceeds the 24,000-character budget; narrow the selection",
    )
}

pub(super) fn chars(value: &Value) -> Result<usize, ToolError> {
    Ok(serde_json::to_string(value)
        .map_err(|_| internal())?
        .chars()
        .count())
}

/// A [`BoardsError`] as the tool error the agent reads. A refused batch carries the conflicting
/// items (with their current state and hash) in the hint, cut to a budget.
pub(super) fn error(error: BoardsError) -> ToolError {
    match error {
        BoardsError::EditConflict(conflicts) => {
            let message = BoardsError::EditConflict(conflicts.clone()).to_string();
            let mut shown = conflicts.len();
            let list = loop {
                let text = serde_json::to_string(&conflicts[..shown]).unwrap_or_default();
                if text.chars().count() <= CONFLICT_HINT_CHARS || shown <= 1 {
                    break text;
                }
                shown -= 1;
            };
            let omitted = conflicts.len() - shown;
            let more = if omitted > 0 {
                format!(" ({omitted} more omitted)")
            } else {
                String::new()
            };
            ToolError::new(ErrorCode::Conflict, message).with_hint(format!(
                "Re-read the items with boards.read_items and retry with the new hashes. \
                 Conflicts{more}: {list}"
            ))
        }
        BoardsError::RateLimited { retry_after_secs } => ToolError::new(
            ErrorCode::RateLimited,
            "at most 30 write batches per minute per agent source",
        )
        .with_hint(format!("retry in {retry_after_secs} seconds")),
        BoardsError::PreconditionRequired => ToolError::new(
            ErrorCode::PreconditionRequired,
            "every patch must carry expect, the hash boards.read_items returned for the item",
        ),
        other => other.into(),
    }
}
