//! Compact Campaigns output, the 24,000-character budget, opaque cursors for lists the service
//! does not page itself, and the mapping of errors to tool errors.

use serde_json::Value;
use wrapt_core::ErrorCode;
use wrapt_mcp_api::ToolError;

pub(super) const BUDGET: usize = 24_000;
pub(super) const DEFAULT_LIMIT: u32 = 20;
pub(super) const MAX_LIMIT: u32 = 100;

pub(super) fn unavailable() -> ToolError {
    ToolError::new(
        ErrorCode::ServiceUnavailable,
        "Campaigns is not available yet",
    )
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

/// The page size: 1 to 100, 20 by default.
pub(super) fn limit(requested: Option<u32>) -> Result<u32, ToolError> {
    let limit = requested.unwrap_or(DEFAULT_LIMIT);
    if (1..=MAX_LIMIT).contains(&limit) {
        Ok(limit)
    } else {
        Err(invalid("limit must be 1 to 100"))
    }
}

const CURSOR_PREFIX: &str = "o1.";

/// An opaque cursor for a position in a list the module slices itself.
pub(super) fn cursor_at(offset: usize) -> String {
    format!("{CURSOR_PREFIX}{offset:x}")
}

/// The position a cursor names; anything else is a validation error.
pub(super) fn offset_of(cursor: Option<&str>) -> Result<usize, ToolError> {
    match cursor {
        None => Ok(0),
        Some(c) => c
            .strip_prefix(CURSOR_PREFIX)
            .and_then(|n| usize::from_str_radix(n, 16).ok())
            .ok_or_else(|| invalid("cursor is not one this tool returned")),
    }
}
