//! Compact output, the character budget and the output schemas of the Meetings tools.

use schemars::{Schema, json_schema};
use serde_json::Value;
use wrapt_core::ErrorCode;
use wrapt_mcp_api::{ToolError, untrusted};

/// The most characters of compact JSON a result may hold (the gateway's `MAX_RESULT_CHARS`).
pub(super) const BUDGET: usize = 24_000;

pub(super) fn unavailable() -> ToolError {
    ToolError::new(
        ErrorCode::ServiceUnavailable,
        "Meetings is not available yet",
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
        "meeting fields exceed the 24,000-character result budget",
    )
}

/// The length of the compact JSON of `value`, counted as the gateway counts it.
pub(super) fn chars(value: &Value) -> Result<usize, ToolError> {
    Ok(serde_json::to_string(value)
        .map_err(|_| internal())?
        .chars()
        .count())
}

pub(super) fn search_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "items":{"type":"array","items":{"type":"object","properties":{
            "ref":{"type":"string"},"title":{"type":"string"},"occurred_at":{"type":["string","null"]},
            "snippet":{"anyOf":[untrusted::schema(),{"type":"null"}]},
            "anchor":{"type":["string","null"]},"score":{"type":"number"}
        },"required":["ref","title","occurred_at","snippet","anchor","score"],"additionalProperties":false}},
        "next_cursor":{"type":["string","null"]},"truncated":{"type":"boolean"}
    },"required":["items","next_cursor","truncated"],"additionalProperties":false})
}

pub(super) fn list_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "items":{"type":"array","items":{"type":"object"}},
        "next_cursor":{"type":["string","null"]},"truncated":{"type":"boolean"}
    },"required":["items","next_cursor","truncated"],"additionalProperties":false})
}

pub(super) fn get_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string"},"title":{"type":"string"},
        "summary":{"anyOf":[{"type":"object","properties":{"source":{"type":"string"},"edited_at":{"type":["string","null"]},"body":untrusted::schema()}},{"type":"null"}]},
        "chapters":{"type":"array","items":{"type":"object"}},
        "decisions":{"type":"array","items":{"type":"object"}},
        "action_items":{"type":"array","items":{"type":"object"}},
        "participants":{"type":"array","items":{"type":"object"}},
        "topics":{"type":"array","items":{"type":"object"}},
        "discussed_in":{"type":"array","items":{"type":"object"}},
        "truncated":{"type":"boolean"}
    },"required":["key","title","summary","chapters","decisions","action_items","participants","topics","truncated"]})
}

pub(super) fn transcript_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string"},"capture_id":{"type":"string"},"version":{"type":"integer"},
        "from_ms":{"type":"integer"},"to_ms":{"type":"integer"},
        "speakers":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"name":{"type":"string"}},"required":["id","name"]}},
        "lines":{"type":"integer"},
        "transcript":untrusted::schema(),
        "next_from_ms":{"type":["integer","null"]},"truncated":{"type":"boolean"}
    },"required":["key","from_ms","to_ms","speakers","transcript","next_from_ms","truncated"],"additionalProperties":false})
}

pub(super) fn decisions_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "items":{"type":"array","items":{"type":"object","properties":{
            "id":{"type":"string"},"text":untrusted::schema(),"meeting":{"type":"string"},
            "meeting_title":{"type":"string"},"meeting_at":{"type":["string","null"]},
            "edited":{"type":"boolean"},"at_ms":{"type":["integer","null"]}
        }}},
        "next_cursor":{"type":["string","null"]},"truncated":{"type":"boolean"}
    },"required":["items","next_cursor","truncated"],"additionalProperties":false})
}

pub(super) fn actions_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "items":{"type":"array","items":{"type":"object","properties":{
            "id":{"type":"string"},"text":untrusted::schema(),"owner":{"type":["string","null"]},
            "due_date":{"type":["string","null"]},"state":{"type":"string"},"task_ref":{"type":["string","null"]},
            "meeting":{"type":"string"},"meeting_title":{"type":"string"},"meeting_at":{"type":["string","null"]},
            "at_ms":{"type":["integer","null"]}
        }}},
        "next_cursor":{"type":["string","null"]},"truncated":{"type":"boolean"}
    },"required":["items","next_cursor","truncated"],"additionalProperties":false})
}

pub(super) fn write_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "status":{"enum":["applied","proposed","recorded","unchanged"]},
        "proposal":{"type":"string"},"review_url":{"type":"string"},"settling":{"type":"boolean"},
        "target":{"type":"string"},"action":{"type":"string"},
        "before":{"type":"string"},"after":{"type":"string"}
    },"required":["status"],"additionalProperties":false})
}
