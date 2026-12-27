//! Fixture tools. They exist in the tests only; no module tool lives in this crate.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use schemars::{Schema, json_schema};
use serde_json::json;
use wrapt_core::ErrorCode;
use wrapt_core::principal::DataClass;
use wrapt_mcp_api::{
    Access, Outcome, ToolCall, ToolError, ToolHandler, ToolOutput, ToolSpec, Toolset,
};

pub fn read_input() -> Schema {
    json_schema!({
        "type": "object",
        "properties": {
            "query": {"type": "string", "maxLength": 100},
            "limit": {"type": "integer", "minimum": 1, "maximum": 100}
        },
        "additionalProperties": false
    })
}

pub fn write_input() -> Schema {
    json_schema!({
        "type": "object",
        "properties": {
            "idempotency_key": {"type": "string", "minLength": 1},
            "reason": {"type": ["string", "null"]},
            "confidence": {"type": ["number", "null"], "minimum": 0, "maximum": 1},
            "title": {"type": "string"}
        },
        "required": ["idempotency_key", "title"],
        "additionalProperties": false
    })
}

pub fn output() -> Schema {
    json_schema!({"type": "object", "properties": {"ok": {"type": "boolean"}}})
}

pub fn ok_handler() -> ToolHandler {
    Arc::new(|_call: ToolCall| Box::pin(async { Ok(ToolOutput::ok(json!({"ok": true}))) }))
}

pub fn handler(
    f: impl Fn(ToolCall) -> Result<ToolOutput, ToolError> + Send + Sync + 'static,
) -> ToolHandler {
    Arc::new(move |call: ToolCall| {
        let result = f(call);
        Box::pin(async move { result })
    })
}

/// A valid tool; tests change fields with struct update syntax.
pub fn base(
    name: &'static str,
    toolset: Toolset,
    access: Access,
    scopes: &'static [&'static str],
) -> ToolSpec {
    ToolSpec {
        name,
        title: "A fixture tool",
        description: "fixture keywords first. A fictional tool used by the tests.",
        toolset,
        access,
        scopes,
        data_classes: &[],
        external_channel: false,
        untrusted_output: false,
        input: if access == Access::Read {
            read_input
        } else {
            write_input
        },
        output,
        always_load: false,
        expensive: false,
        run_scoped: false,
        handler: ok_handler(),
    }
}

pub fn read(name: &'static str, toolset: Toolset, scopes: &'static [&'static str]) -> ToolSpec {
    base(name, toolset, Access::Read, scopes)
}

pub fn write(name: &'static str, toolset: Toolset, scopes: &'static [&'static str]) -> ToolSpec {
    base(name, toolset, Access::Write, scopes)
}

pub fn fixture_read() -> ToolSpec {
    ToolSpec {
        title: "Fixture read",
        always_load: true,
        expensive: false,
        run_scoped: false,
        ..read("tasks.fixture_read", Toolset::Tasks, &["tasks:read"])
    }
}

pub fn fixture_write() -> ToolSpec {
    ToolSpec {
        title: "Fixture write",
        handler: handler(|call| {
            let key = call.args["idempotency_key"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            Ok(ToolOutput::with_outcome(
                json!({"ok": true, "key": key}),
                Outcome::Applied,
            ))
        }),
        ..write("tasks.fixture_write", Toolset::TasksWrite, &["tasks:write"])
    }
}

pub fn comments_list() -> ToolSpec {
    ToolSpec {
        title: "Comments list",
        ..read("comments.list", Toolset::Comments, &["comments:read"])
    }
}

pub fn comments_create() -> ToolSpec {
    ToolSpec {
        title: "Comments create",
        ..write("comments.create", Toolset::Comments, &["comments:write"])
    }
}

pub fn fixture_pii() -> ToolSpec {
    ToolSpec {
        title: "Fixture PII",
        data_classes: &[DataClass::CrmPii],
        ..read("crm.fixture_pii", Toolset::Crm, &["crm:read", "dc:crm.pii"])
    }
}

pub fn fixture_boom() -> ToolSpec {
    ToolSpec {
        title: "Fixture boom",
        ..read("tasks.fixture_boom", Toolset::Tasks, &["tasks:read"])
    }
}

pub fn fixture_error(code: ErrorCode) -> ToolError {
    ToolError::new(code, "fixture failure")
}
