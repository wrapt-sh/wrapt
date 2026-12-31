//! Tool errors on the wire: `{code, message, retryable, hint}` with `isError: true`.

use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use wrapt_core::ErrorCode;
use wrapt_mcp_api::ToolError;

use crate::budget::{self, MAX_RESULT_CHARS};

/// The longest tool error `message` or `hint`, in characters.
pub const MAX_ERROR_TEXT_CHARS: usize = 1_000;
/// The longest field path or field message, in characters.
pub const MAX_FIELD_TEXT_CHARS: usize = 200;

/// `text` cut to `max` characters, ending in `…` when it was cut.
#[must_use]
pub fn cap_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// One failing argument path and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldProblem {
    /// A JSON pointer into the arguments (`/limit`), empty for the object itself.
    pub path: String,
    /// What is wrong.
    pub message: String,
}

/// The error as JSON, optionally with the failing paths.
#[must_use]
pub fn error_json(error: &ToolError, fields: &[FieldProblem]) -> Value {
    let mut value = json!({
        "code": error.code.as_str(),
        "message": cap_chars(&error.message, MAX_ERROR_TEXT_CHARS),
        "retryable": error.retryable(),
        "hint": error.hint.as_deref().map(|h| cap_chars(h, MAX_ERROR_TEXT_CHARS)),
    });
    if !fields.is_empty() {
        let errors: Vec<Value> = fields
            .iter()
            .map(|f| {
                json!({
                    "path": cap_chars(&f.path, MAX_FIELD_TEXT_CHARS),
                    "message": cap_chars(&f.message, MAX_FIELD_TEXT_CHARS),
                })
            })
            .collect();
        value["errors"] = Value::Array(errors);
    }
    value
}

/// The tool result of a failed call. It passes the same budget as a success: no result text is
/// longer than [`MAX_RESULT_CHARS`].
#[must_use]
pub fn error_result(error: &ToolError, fields: &[FieldProblem]) -> CallToolResult {
    let value = budget::fit(error_json(error, fields), MAX_RESULT_CHARS).unwrap_or_else(|_| {
        json!({
            "code": error.code.as_str(),
            "message": "the error is too large to show",
            "retryable": error.retryable(),
            "hint": null,
        })
    });
    CallToolResult::structured_error(value)
}

/// The tool result of a call of a tool whose plugin is not installed: `not_found` with the
/// `module_code` the REST API uses for a plugin that is not there.
#[must_use]
pub fn not_installed_result(message: &str) -> CallToolResult {
    let mut value = error_json(&ToolError::new(ErrorCode::NotFound, message), &[]);
    value["module_code"] = json!(wrapt_mcp_api::PLUGIN_UNAVAILABLE);
    CallToolResult::structured_error(value)
}

/// Whether the failure is a refusal (audit outcome `denied`) rather than a fault.
#[must_use]
pub const fn is_denial(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::Forbidden | ErrorCode::RateLimited | ErrorCode::StepUpRequired
    )
}
