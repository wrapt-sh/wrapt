//! Notes write schemas: no lifecycle, visibility or bulk mutations.
use schemars::{Schema, json_schema};
use serde_json::{Value, json};
fn common(properties: Value, required: Value) -> Schema {
    let mut p = match properties {
        Value::Object(p) => p,
        _ => serde_json::Map::new(),
    };
    p.insert(
        "idempotency_key".into(),
        json!({"type":"string","minLength":1,"maxLength":200}),
    );
    p.insert(
        "reason".into(),
        json!({"type":["string","null"],"maxLength":2000}),
    );
    p.insert(
        "confidence".into(),
        json!({"type":["number","null"],"minimum":0,"maximum":1}),
    );
    let mut schema = json_schema!({"type":"object","additionalProperties":false});
    schema.insert("properties".into(), Value::Object(p));
    schema.insert("required".into(), required);
    schema
}
pub(super) fn create() -> Schema {
    let mut schema = common(
        json!({"space_id":{"type":"string","format":"uuid"},"parent":{"type":"string","pattern":"^N-[1-9][0-9]*$"},"title":{"type":"string","minLength":1,"maxLength":255},"icon":{"type":["string","null"],"minLength":1,"maxLength":64},"markdown":{"type":["string","null"],"maxLength":1048576},"attach_to":{"type":"array","maxItems":20,"items":{"type":"string","minLength":1}},"after":{"type":["string","null"]},"before":{"type":["string","null"]},"project":{"type":["string","null"],"minLength":1,"description":"Workspace project, slug or id. A page belongs to the project of its space; an agent bound to a project always works in that project."}}),
        json!(["title", "idempotency_key"]),
    );
    schema.insert(
        "oneOf".into(),
        json!([{"required":["space_id"]},{"required":["parent"]}]),
    );
    schema
}
pub(super) fn edit() -> Schema {
    common(
        json!({"key":{"type":"string","pattern":"^N-[1-9][0-9]*$"},"mode":{"enum":["auto","propose"]},"base_version":{"type":["integer","null"],"minimum":0},"ops":{"type":"array","minItems":1,"maxItems":20,"items":{"oneOf":[
            {"type":"object","properties":{"op":{"const":"str_replace"},"old":{"type":"string"},"new":{"type":"string"}},"required":["op","old","new"],"additionalProperties":false},
            {"type":"object","properties":{"op":{"const":"insert"},"after_block":{"type":["string","null"]},"section":{"type":["string","null"]},"markdown":{"type":"string"}},"required":["op","markdown"],"additionalProperties":false},
            {"type":"object","properties":{"op":{"const":"replace_section"},"heading":{"type":"string"},"markdown":{"type":"string"}},"required":["op","heading","markdown"],"additionalProperties":false},
            {"type":"object","properties":{"op":{"const":"append"},"markdown":{"type":"string"}},"required":["op","markdown"],"additionalProperties":false},
            {"type":"object","properties":{"op":{"const":"replace_all"},"markdown":{"type":"string"}},"required":["op","markdown"],"additionalProperties":false}
        ]}}}),
        json!(["key", "ops", "idempotency_key"]),
    )
}
pub(super) fn attach() -> Schema {
    common(
        json!({"key":{"type":"string","pattern":"^N-[1-9][0-9]*$"},"op":{"enum":["attach","detach"]},"target":{"type":"string","minLength":1}}),
        json!(["key", "op", "target", "idempotency_key"]),
    )
}
pub(super) fn revert() -> Schema {
    common(
        json!({"agent_edit_id":{"type":"string","format":"uuid"}}),
        json!(["agent_edit_id", "idempotency_key"]),
    )
}
pub(super) fn output() -> Schema {
    json_schema!({"type":"object","properties":{"status":{"enum":["applied","proposed","recorded"]},"ref":{"type":"string"},"version":{"type":["integer","null"]},"title":{"type":"string"},"summary":{"type":["object","null"]},"changed_markdown":{"anyOf":[wrapt_mcp_api::untrusted::schema(),{"type":"null"}]},"agent_edit_id":{"type":["string","null"]},"proposal":{"type":"string"},"review_url":{"type":"string"},"settling":{"type":"boolean"},"already_reverted":{"type":"boolean"}},"required":["status"]})
}
