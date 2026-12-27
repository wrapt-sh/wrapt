//! Output shaping and error mapping of the product tools: names and keys, never raw ids.

use serde::Serialize;
use serde_json::Value;
use wrapt_analytics_api::AnalyticsError;
use wrapt_core::ErrorCode;
use wrapt_mcp_api::ToolError;

pub(super) fn unavailable() -> ToolError {
    ToolError::new(
        ErrorCode::ServiceUnavailable,
        "Product analytics is not available yet",
    )
}

pub(super) fn internal() -> ToolError {
    ToolError::new(ErrorCode::Internal, "internal error")
}

/// A forbidden answer with the ADR-0012 hint when a data class is what is missing.
pub(super) fn forbidden(hint: Option<String>) -> ToolError {
    let error = ToolError::new(ErrorCode::Forbidden, "the caller may not read this");
    match hint {
        Some(hint) => error.with_hint(hint),
        None => {
            error.with_hint("requires the `product:read` scope (or `web:read` for web metrics)")
        }
    }
}

/// An analytics failure as a tool error: field problems list their pointers; server-side
/// problems carry fixed text.
pub(super) fn failure(error: &AnalyticsError) -> ToolError {
    match error {
        AnalyticsError::Forbidden => forbidden(None),
        AnalyticsError::Invalid(fields) => ToolError::new(
            ErrorCode::ValidationFailed,
            fields
                .iter()
                .map(|f| {
                    if f.pointer.is_empty() {
                        f.message.clone()
                    } else {
                        format!("{}: {}", f.pointer, f.message)
                    }
                })
                .collect::<Vec<_>>()
                .join("; "),
        ),
        AnalyticsError::QueryTooLarge => {
            ToolError::new(ErrorCode::ValidationFailed, "the query is too large")
                .with_hint("narrow the range, add filters or break down by fewer fields")
        }
        other => ToolError::from(other.clone()),
    }
}

/// Removes the members a tool never shows: query ids.
pub(super) fn strip(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("query_id");
            map.values_mut().for_each(strip);
        }
        Value::Array(items) => items.iter_mut().for_each(strip),
        _ => {}
    }
}

/// A service result as the tool's JSON.
pub(super) fn result(value: &impl Serialize) -> Result<Value, ToolError> {
    let mut json = serde_json::to_value(value).map_err(|_| internal())?;
    strip(&mut json);
    Ok(json)
}
